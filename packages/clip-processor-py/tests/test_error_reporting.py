"""Errors logged by the service reach a local stand-in for Sentry, without secrets."""

import gzip
import logging
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

import pytest
import sentry_sdk

from src.error_reporting import init_error_reporting, scrub_text

USER_ID = 'cm3x9k2p10000abcd1234efgh'


@pytest.fixture
def reports(monkeypatch):
    received = []

    class Sentry(BaseHTTPRequestHandler):
        def do_POST(self):
            body = self.rfile.read(int(self.headers['Content-Length']))
            if self.headers.get('Content-Encoding') == 'gzip':
                body = gzip.decompress(body)
            received.append(body.decode())
            self.send_response(200)
            self.end_headers()

        def log_message(self, *args):
            pass

    server = HTTPServer(('127.0.0.1', 0), Sentry)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    monkeypatch.setenv('SENTRY_DSN', f'http://public@127.0.0.1:{server.server_port}/1')
    monkeypatch.setenv('COMMIT_HASH', 'abc123')
    handler = init_error_reporting()

    def flush():
        sentry_sdk.flush(timeout=5)
        return received

    yield flush
    logging.getLogger().removeHandler(handler)
    sentry_sdk.get_client().close()
    sentry_sdk.get_global_scope().set_client(None)
    server.shutdown()
    server.server_close()


def test_stays_off_without_a_dsn(monkeypatch):
    monkeypatch.delenv('SENTRY_DSN', raising=False)

    assert init_error_reporting() is None


def test_reports_the_exception_being_handled(reports):
    try:
        raise ValueError('decoder crashed')
    except ValueError as error:
        logging.getLogger('worker').error(f'[Worker-1] Failed request 42: {error}')

    [event] = reports()
    assert 'ValueError' in event
    assert 'decoder crashed' in event
    assert 'abc123' in event


def test_groups_repeats_and_skips_the_separate_traceback_line(reports):
    log = logging.getLogger('worker')
    for worker in range(5):
        log.error(f'[Worker-{worker}] Queue worker thread error: timed out')
    log.error('Traceback (most recent call last):\n  File "x.py"')

    assert len(reports()) == 1


def test_keeps_secrets_and_local_variables_on_the_host(reports):
    # Built here because Sentry shows the source lines around an error.
    password = '-'.join(['hunter2', 'local', 'variable'])
    credentials = ':'.join(['app', 'pw'])
    try:
        raise RuntimeError(f'user {USER_ID} via postgresql://{credentials}@db/x failed {len(password)}')
    except RuntimeError as error:
        logging.getLogger('worker').error(f'Lookup failed for {USER_ID}: {error}')

    sent = '\n'.join(reports())
    assert 'Lookup failed' in sent
    for secret in (USER_ID, credentials, password):
        assert secret not in sent


def test_scrub_text_keeps_the_readable_part():
    assert scrub_text('GET https://clips.twitch.tv/a?sig=1 returned 404') == (
        'GET https://clips.twitch.tv/a returned 404'
    )
