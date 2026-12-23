"""Sends every error the service logs to Sentry. Does nothing unless SENTRY_DSN is set."""

import logging
import os
import re
import sys
import threading
import time

REPEAT_WINDOW_SECONDS = 60
MAX_TRACKED_OPERATIONS = 500
MAX_INPUT_LENGTH = 4000
MAX_TEXT_LENGTH = 500

_SCRUBBERS = (
    (re.compile(r'\b(Bearer|OAuth)\s+\S+', re.IGNORECASE), r'\1 <redacted>'),
    (re.compile(r'(\w+://)[^\s/@]+@'), r'\1<redacted>@'),
    (re.compile(r'(https?://[^\s?#]+)[?#]\S*'), r'\1'),
    (re.compile(r'[^\s@"\'<>]+@[^\s@"\'<>]+\.[a-z]{2,}', re.IGNORECASE), '<email>'),
    (re.compile(r'(?=[\w-]*\d)[\w-]{20,}'), '<id>'),
    (re.compile(r'\d{6,}'), '<id>'),
)


def scrub_text(text):
    """Remove tokens, account IDs, emails and query strings from free text."""
    if len(text) > MAX_INPUT_LENGTH:
        # Cut at a space, so half a token never slips past the length check above.
        text = re.sub(r'\S*$', '', text[:MAX_INPUT_LENGTH])
    for pattern, replacement in _SCRUBBERS:
        text = pattern.sub(replacement, text)
    return text[:MAX_TEXT_LENGTH]


def _scrub_event(event, _hint):
    for exception in event.get('exception', {}).get('values', []):
        if exception.get('value'):
            exception['value'] = scrub_text(exception['value'])
    return event


class ErrorReportingHandler(logging.Handler):
    """Reports each kind of error at most once a minute, with a count of the rest."""

    def __init__(self, sentry):
        super().__init__(level=logging.ERROR)
        self._sentry = sentry
        self._recent = {}
        self._recent_lock = threading.Lock()

    def emit(self, record):
        try:
            self._report(record)
        except Exception:
            self.handleError(record)

    def _report(self, record):
        message = record.getMessage()
        # Callers log the traceback on its own line. The exception below already carries it.
        if message.startswith('Traceback (most recent call last)'):
            return
        operation = scrub_text(message)
        # Worker names and attempt counts would split one problem into many issues.
        group = re.sub(r'\d+', 'N', operation)
        skipped = self._count_skipped(group)
        if skipped is None:
            return

        error = (record.exc_info or sys.exc_info())[1]
        with self._sentry.new_scope() as scope:
            scope.fingerprint = ['clip-processor', record.name, group]
            scope.set_tag('operation', group[:200])
            scope.set_tag('service', 'clip-processor')
            scope.set_extra('message', operation)
            scope.set_extra('skipped', skipped)
            if error is None:
                scope.capture_message(operation, level='error')
            else:
                scope.capture_exception(error)

    def _count_skipped(self, group):
        now = time.monotonic()
        with self._recent_lock:
            until, skipped = self._recent.get(group, (0, 0))
            if now < until:
                self._recent[group] = (until, skipped + 1)
                return None
            if len(self._recent) >= MAX_TRACKED_OPERATIONS:
                self._recent.clear()
            self._recent[group] = (now + REPEAT_WINDOW_SECONDS, 0)
            return skipped


def init_error_reporting():
    """Start reporting. Call it after logging is configured."""
    dsn = os.environ.get('SENTRY_DSN')
    if not dsn:
        return None

    import sentry_sdk
    from sentry_sdk.integrations.excepthook import ExcepthookIntegration
    from sentry_sdk.integrations.threading import ThreadingIntegration

    sentry_sdk.init(
        dsn=dsn,
        auto_enabling_integrations=False,
        auto_session_tracking=False,
        before_send=_scrub_event,
        data_collection={
            'http_bodies': [],
            'stack_frame_variables': False,
            'user_info': False,
        },
        default_integrations=False,
        environment=os.environ.get('DOTABOD_ENV', 'production'),
        integrations=[ExcepthookIntegration(), ThreadingIntegration(propagate_scope=False)],
        max_breadcrumbs=0,
        release=os.environ.get('COMMIT_HASH') or os.environ.get('SOURCE_COMMIT'),
        server_name='clip-processor',
    )
    handler = ErrorReportingHandler(sentry_sdk)
    logging.getLogger().addHandler(handler)
    return handler
