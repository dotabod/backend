"""Check the service log summary against synthetic logs and the formats the services use."""

import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import unittest


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / '.agents/skills/dotabod-coolify-deploy/scripts/log_errors.py'
spec = importlib.util.spec_from_file_location('log_errors', SCRIPT)
log_errors = importlib.util.module_from_spec(spec)
spec.loader.exec_module(log_errors)

USER_ID = '1b4e28ba-2fa1-11d2-883f-0016d3cca427'


def line(level, message, second=0, details=None):
    suffix = '' if details is None else ' ' + json.dumps(details, separators=(',', ':'))
    return f'[2026-01-01T00:00:{second:02}.000Z] {level}: {message}{suffix}\n'


class LogErrorsTests(unittest.TestCase):
    def test_formats_still_exist_in_the_services(self):
        for path, text in {
            'packages/shared-utils/src/logger-impl.ts':
                '`[${String(timestamp)}] ${level}: ${String(message)}${',
            'packages/clip-processor-py/src/api_server.py':
                "format='%(asctime)s - %(name)s - %(levelname)s - %(message)s'",
            'packages/clip-processor-py/src/clip_utils.py':
                'format="%(asctime)s - %(levelname)s - %(message)s"',
        }.items():
            with self.subTest(path):
                self.assertIn(text, (ROOT / path).read_text(encoding='utf-8'))

    def test_groups_messages_that_differ_only_by_id(self):
        summary, code = log_errors.summarize([
            line('info', 'Started'),
            line('error', f'Failed to send to user {USER_ID}', 1),
            line('error', 'Failed to send to user 987654321', 2),
            line('warn', 'Reconnecting', 3),
        ])
        self.assertEqual(code, 1)
        self.assertEqual(summary['errors'], [{
            'count': 2, 'first': '2026-01-01T00:00:01.000Z', 'last': '2026-01-01T00:00:02.000Z',
            'message': 'Failed to send to user <id>'}])
        self.assertEqual([group['message'] for group in summary['warnings']], ['Reconnecting'])
        self.assertEqual(summary['lines'], 4)

    def test_warnings_alone_are_not_errors(self):
        self.assertEqual(log_errors.summarize([line('warn', 'Slow')])[1], 0)

    def test_reads_vision_and_gunicorn_lines(self):
        summary, code = log_errors.summarize([
            '2026-01-01 00:00:00,123 - src.api_server - ERROR - Queue failed\n',
            '2026-01-01 00:00:01,123 - ERROR - Download failed\n',
            '[2026-01-01 00:00:02 +0000] [7] [CRITICAL] WORKER TIMEOUT (pid:12)\n',
            '[h264 @ 0xfae0] Error splitting the input into NAL units.\n',
        ])
        self.assertEqual(code, 1)
        self.assertEqual({group['message'] for group in summary['errors']},
                         {'Queue failed', 'Download failed', 'WORKER TIMEOUT (pid:12)'})
        self.assertEqual(summary['unformattedErrorLines'], 0)

    def test_crashes_outside_the_logger_count_as_errors(self):
        for crash in ('Traceback (most recent call last):\n', 'TypeError: x is not a function\n'):
            with self.subTest(crash):
                summary, code = log_errors.summarize([line('info', 'Started'), crash])
                self.assertEqual((summary['unformattedErrorLines'], code), (1, 1))

    def test_unrecognized_logs_are_not_reported_as_clean(self):
        for lines in ([], ['{"level":"error","message":"new format"}\n']):
            with self.subTest(lines):
                self.assertEqual(log_errors.summarize(lines)[1], 2)

    def test_reports_how_many_groups_were_left_out(self):
        lines = [line('error', f'Failure {number}') for number in range(23)]
        summary, _ = log_errors.summarize(lines)
        self.assertEqual((len(summary['errors']), summary['errorsNotShown']), (20, 3))

    def test_command_never_prints_ids_or_details(self):
        logs = ''.join([
            line('error', 'Lookup failed', details={'token': USER_ID, 'name': 'somebody'}),
            line('error', f'Request to https://example.com/a?key=short failed for {USER_ID}'),
            line('warn', 'Rejected Bearer abc from person@example.com'),
        ])
        result = subprocess.run([sys.executable, '-I', str(SCRIPT)], input=logs,
                                capture_output=True, encoding='utf-8')
        self.assertEqual(result.returncode, 1, result.stderr)
        for private in (USER_ID, 'somebody', 'short', 'abc', 'person@'):
            self.assertNotIn(private, result.stdout)


if __name__ == '__main__':
    unittest.main()
