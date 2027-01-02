"""Check the release health summary against synthetic New Relic answers."""

import importlib.util
import json
from pathlib import Path
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / '.agents/skills/dotabod-coolify-deploy/scripts/release_health.py'
spec = importlib.util.spec_from_file_location('release_health', SCRIPT)
health = importlib.util.module_from_spec(spec)
spec.loader.exec_module(health)

NOW = 1_800_000_000
REVISION = 'a' * 40
USER_ID = '1b4e28ba-2fa1-11d2-883f-0016d3cca427'


def container(facet, **changes):
    return {'facet': facet, 'status': 'Up 3 hours (healthy)', 'restarts': 0, 'cpu': 1.25,
            'memory': 90e6, 'seen': (NOW - 10) * 1000, 'revision': REVISION, 'runtime': None,
            'image': 'ghcr.io/dotabod/x@sha256:' + 'b' * 64, **changes}


def vision(name='clip-processor-api-new', **changes):
    return container(name, **{'image': 'app_clip-processor-api:' + REVISION, **changes})


def rows(**changes):
    return {'services': [container(name) for name in health.SERVICES], 'vision': [vision()],
            'lines': [{'facet': name, 'lines': 5} for name in health.SERVICES], 'logs': [],
            'matches': [{'started': 4, 'ended': 3}], **changes}


def log(service, text):
    return {'container_name': service, 'message': text}


def summarize(answer, revision=None):
    return health.summarize(answer, 60, revision, NOW)


class ReleaseHealthTests(unittest.TestCase):
    def test_match_messages_still_exist_in_both_versions(self):
        for package, suffix in (('dota', '.ts'), ('dota-rs', '.rs')):
            source = ''.join(path.read_text(encoding='utf-8')
                             for path in (ROOT / 'packages' / package / 'src').rglob('*' + suffix))
            for text in (health.MATCH_STARTED, health.MATCH_ENDED):
                with self.subTest(package=package, text=text):
                    self.assertIn(text, source)

    def test_healthy_release(self):
        summary, code = summarize(rows(), REVISION)
        self.assertEqual((code, summary['problems']), (0, []))
        self.assertEqual(summary['services']['dota']['runtime'], 'node')
        self.assertEqual(summary['services']['vision']['revision'], REVISION)
        self.assertEqual(summary['matches'], {'started': 4, 'ended': 3})

    def test_reports_each_unhealthy_service(self):
        services = [container('dota', status='Up 1 minute (health: starting)'),
                    container('steam', restarts=2, runtime='rust'),
                    container('twitch-chat', seen=(NOW - 400) * 1000)]
        summary, code = summarize(rows(services=services, vision=[]))
        self.assertEqual(code, 1)
        self.assertEqual(summary['problems'], [
            'dota: Up 1 minute (health: starting)', 'steam: 2 restarts',
            'twitch-chat: last seen 400 s ago', 'twitch-events: no running container seen',
            'vision: no running container seen'])
        self.assertEqual(summary['services']['steam']['runtime'], 'rust')

    def test_missed_release_is_a_problem(self):
        services = [container(name, revision='c' * 40 if name == 'steam' else REVISION)
                    for name in health.SERVICES]
        summary, code = summarize(rows(services=services), REVISION[:8])
        self.assertEqual((code, summary['problems']), (1, ['steam: runs ' + 'c' * 12]))

    def test_uses_the_newest_vision_container(self):
        old = vision('clip-processor-api-old', seen=(NOW - 100) * 1000, status='Exited (0)')
        summary, code = summarize(rows(vision=[old, vision()]))
        self.assertEqual((code, summary['problems']), (0, []))

    def test_groups_errors_and_hides_ids_and_details(self):
        summary, code = summarize(rows(logs=[
            log('dota', 'TypeError: broken'),
            log('dota', '[2026-01-01T00:00:02.000Z] error: Failed for 987654321'),
            log('dota', f'[2026-01-01T00:00:01.000Z] error: Failed for {USER_ID} {{"token":"x"}}'),
            log('steam', '[2026-01-01T00:00:01.000Z] warn: Reconnecting'),
        ]))
        self.assertEqual((code, summary['problems']), (1, ['dota: 3 error lines']))
        self.assertEqual(summary['services']['dota']['errors'], [{
            'count': 2, 'first': '2026-01-01T00:00:01.000Z', 'last': '2026-01-01T00:00:02.000Z',
            'message': 'Failed for <id>'}])
        self.assertEqual(len(summary['services']['steam']['warnings']), 1)
        self.assertNotIn(USER_ID, json.dumps(summary))

    def test_missing_logs_are_not_a_clean_result(self):
        self.assertEqual(summarize(rows(lines=[]))[1], 2)

    def test_failed_or_paused_answers_are_not_a_clean_result(self):
        for answer in ({'status': 'paused'}, {'status': 'completed', 'execution': {'ok': False}},
                       {'status': 'completed', 'execution': {'ok': True, 'value': {'account': {
                           'services': {'results': []}}}}}):
            with self.subTest(answer), self.assertRaises(health.NoAnswer):
                health.read_rows(answer, ['services', 'logs'])

    def test_asks_with_the_connected_account(self):
        described = {'namespaces': [{'accounts': 'newrelic: acc_12-ab (Default)'}]}
        value = {'account': {name: {'results': result} for name, result in rows().items()}}
        answer = {'status': 'completed', 'execution': {'ok': True, 'value': value}}
        with mock.patch.object(health, 'executor', side_effect=[described, answer]) as executor:
            self.assertEqual(health.ask(30), rows())
        program = executor.call_args.kwargs['program']
        self.assertIn('"accountId": "acc_12-ab"', program)
        self.assertIn('SINCE 30 minutes ago', program)
        with self.assertRaises(health.NoAnswer):
            health.find_connection({'namespaces': []})


if __name__ == '__main__':
    unittest.main()
