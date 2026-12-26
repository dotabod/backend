"""Check the EventSub log summary against synthetic logs and the messages the service writes."""

import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import unittest


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / '.agents/skills/dotabod-connectivity-debug/scripts/eventsub_health.py'
spec = importlib.util.spec_from_file_location('eventsub_health', SCRIPT)
health = importlib.util.module_from_spec(spec)
spec.loader.exec_module(health)


def line(message, details=None, level='info'):
    suffix = '' if details is None else ' ' + json.dumps(details, separators=(',', ':'))
    return f'[2026-01-01T00:00:00.000Z] {level}: {message}{suffix}\n'


def check(issues=0, fixed=0, errors=0):
    return line(health.CHECK_COMPLETED, {'errorSummary': 'No errors', 'results': {
        'criticalIssuesFixed': fixed, 'errorCount': errors, 'totalFixed': fixed,
        'totalUsers': 100, 'usersWithIssues': issues}})


START = line(health.SCAN_STARTED)
FINISH = line(health.SCAN_FINISHED, {'statusBreakdown': {'enabled': 1100},
                                     'total': {'subscriptions': 1100}})
RETRY = line(health.PAGE_RETRIED, {'attempt': 1}, 'warn')
PARTIAL = line(health.PARTIAL_REPAIR, {'consecutiveFailures': 3}, 'warn')
FAILED = line(health.STARTUP_FAILED, {'count': 0}, 'error')


class EventSubHealthTests(unittest.TestCase):
    def status(self, *lines):
        summary, code = health.summarize(lines)
        return summary['status'], code

    def test_messages_still_exist_in_the_service(self):
        source = ''.join(path.read_text(encoding='utf-8') for path in
                         (ROOT / 'packages/twitch-events/src').rglob('*.ts')
                         if '__tests__' not in path.parts)
        for message in health.MESSAGES:
            self.assertIn(f"'{message}'", source)

    def test_recovered_scan_is_healthy(self):
        summary, code = health.summarize([START, RETRY, FINISH, check(1, 1), check()])
        self.assertEqual((summary['status'], code), ('healthy', 0))
        self.assertEqual(summary['pageRetries'], 1)
        self.assertEqual(summary['scan']['statuses'], {'enabled': 1100})

    def test_long_running_process_needs_no_scan_in_the_window(self):
        self.assertEqual(self.status(check()), ('healthy', 0))

    def test_failures_need_attention(self):
        for expected, lines in {
            'scan_or_check_failed': [START, RETRY, FAILED],
            'repairing_from_incomplete_scan': [START, FAILED, PARTIAL, check()],
            'repair_errors': [START, FINISH, check(1, 0, 1)],
            'repeating_existing_subscriptions': [START, FINISH, check(5), check(5)],
        }.items():
            with self.subTest(expected):
                self.assertEqual(self.status(*lines), (expected, 1))

    def test_missing_evidence_is_not_healthy(self):
        for expected, lines in {
            'no_completed_check': ['unrelated\n', START, FINISH],
            'scan_unfinished': [START, FINISH, check(), START],
            'unreadable_check': [line(health.CHECK_COMPLETED)],
        }.items():
            with self.subTest(expected):
                self.assertEqual(self.status(*lines), (expected, 2))

    def test_a_later_complete_scan_clears_old_failures(self):
        self.assertEqual(self.status(START, FAILED, PARTIAL, START, FINISH, check()),
                         ('healthy', 0))

    def test_command_never_prints_user_ids(self):
        private = line(health.TOKEN_RETRIED, {'broadcaster_user_id': '987654321'})
        result = subprocess.run([sys.executable, '-I', str(SCRIPT)], input=private + check(),
                                capture_output=True, encoding='utf-8')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)['tokenRetries'], 1)
        self.assertNotIn('987654321', result.stdout)


if __name__ == '__main__':
    unittest.main()
