"""Exercise the support activity report without a live inbox or credentials."""

from datetime import datetime, timezone
import importlib.util
from pathlib import Path
import unittest
from unittest.mock import Mock, patch
from urllib.parse import parse_qs, urlsplit


SCRIPT = (Path(__file__).resolve().parents[2] / '.agents/skills/hubspot-discord-support'
          / 'scripts/activity.py')
spec = importlib.util.spec_from_file_location('support_activity', SCRIPT)
activity = importlib.util.module_from_spec(spec)
spec.loader.exec_module(activity)
SINCE = datetime(2026, 1, 1, tzinfo=timezone.utc)


class SupportActivityTests(unittest.TestCase):
    def test_counts_answered_and_closed_threads_across_pages(self):
        closed = {'id': '1', 'status': 'CLOSED',
                  'latestMessageReceivedTimestamp': '2026-01-01T00:00:00Z',
                  'latestMessageSentTimestamp': '2026-01-01T01:00:00Z'}
        outbound = {'id': '2', 'latestMessageReceivedTimestamp': '2025-12-31T23:59:59.999Z',
                    'latestMessageSentTimestamp': '2026-01-01T02:00:00Z'}
        api = Mock(side_effect=[
            {'total': 3},
            {'results': [closed, outbound], 'paging': {'next': {'after': 'a+b='}}},
            {'results': [closed, {'id': '3', 'latestMessageReceivedTimestamp': '2026-01-02T01:00:00Z'}]},
        ])
        self.assertEqual(activity.counts(api, SINCE), {'newTickets': 3, 'inboundThreads': 2})
        search, first, second = (call.args for call in api.call_args_list)
        self.assertEqual(search[:2], ('POST', '/crm/v3/objects/tickets/search'))
        self.assertEqual(search[2]['filterGroups'], [{'filters': [
            {'propertyName': 'createdate', 'operator': 'GTE', 'value': '1767225600000'}
        ]}])
        self.assertEqual(first[0], 'GET')
        query = parse_qs(urlsplit(first[1]).query)
        self.assertEqual(query['sort'], ['latestMessageTimestamp'])
        self.assertEqual(query['latestMessageTimestampAfter'], ['2025-12-31T23:59:59+00:00'])
        self.assertNotIn('threadStatus', query)
        self.assertEqual(parse_qs(urlsplit(second[1]).query), {**query, 'after': ['a+b=']})

    def test_empty_final_page_and_threads_without_inbound_mail(self):
        api = Mock(side_effect=[
            {'total': 0},
            {'results': [{'id': '4'}], 'paging': {'next': {'after': 'end'}}},
            {'results': [], 'paging': {'next': {'after': 'end'}}},
        ])
        self.assertEqual(activity.counts(api, SINCE), {'newTickets': 0, 'inboundThreads': 0})

    def test_partial_reads_do_not_produce_an_all_clear(self):
        page = {'results': [{'id': '4'}], 'paging': {'next': {'after': 'loop'}}}
        for failure in (page, {}, {'results': {}}, {'results': [{}]}, TimeoutError()):
            with self.subTest(failure=failure):
                api = Mock(side_effect=[{'total': 0}, page, failure])
                with self.assertRaises((ValueError, KeyError, TimeoutError)):
                    activity.counts(api, SINCE)

    def test_helper_error_stays_private_and_emits_no_counts(self):
        api = Mock(side_effect=SystemExit('private response'))
        with patch('sys.argv', ['activity.py', '2026-01-01T00:00:00Z']), \
                patch.object(Path, 'is_file', return_value=True), \
                patch.object(activity.runpy, 'run_path', return_value={'api': api}), \
                patch('builtins.print') as output:
            with self.assertRaises(SystemExit) as caught:
                activity.main()
        output.assert_not_called()
        self.assertEqual(str(caught.exception), 'Activity check incomplete (SystemExit)')

    def test_cutoff_requires_a_timezone(self):
        self.assertEqual(activity.instant('2026-01-01T01:00:00+01:00'), SINCE)
        with self.assertRaises(ValueError):
            activity.instant('2026-01-01T00:00:00')
