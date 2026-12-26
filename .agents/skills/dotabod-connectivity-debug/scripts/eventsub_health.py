#!/usr/bin/env python3
"""Summarize twitch-events logs from stdin as aggregates, without printing user IDs.

Exit codes: 0 healthy, 1 needs attention, 2 not enough evidence yet.
"""

import json
import re
import sys

SCAN_STARTED = '[TWITCHEVENTS] Fetching existing subscriptions'
SCAN_FINISHED = '[TWITCHEVENTS] Finished loading subscriptions'
PAGE_RETRIED = '[TWITCHEVENTS] Subscription page failed, retrying'
PARTIAL_REPAIR = '[TWITCHEVENTS] Repairing from an incomplete subscription scan'
STARTUP_FAILED = '[TWITCHEVENTS] Background reconciliation failed'
CHECK_FAILED = '[HEALTHCHECK] subscription scan failed'
CHECK_COMPLETED = '[TWITCHEVENTS] Health check completed'
TOKEN_RETRIED = 'Retrying subscription with fresh token'
MESSAGES = (SCAN_STARTED, SCAN_FINISHED, PAGE_RETRIED, PARTIAL_REPAIR, STARTUP_FAILED,
            CHECK_FAILED, CHECK_COMPLETED, TOKEN_RETRIED)

LINE = re.compile(r'\[([^\]]+)\] (?:info|warn|error): (' + '|'.join(map(re.escape, MESSAGES))
                  + r')(?: (\{.*\}))?\s*$')


def parse(line):
    match = LINE.search(line)
    if match is None:
        return None
    try:
        details = json.loads(match[3] or '{}')
    except json.JSONDecodeError:
        details = {}
    return match[1], match[2], details


def summarize(lines):
    counts = dict.fromkeys(MESSAGES, 0)
    scan, failed, partial, checks = None, False, False, []
    for timestamp, message, details in filter(None, map(parse, lines)):
        counts[message] += 1
        if message == SCAN_STARTED:
            # A new scan follows a restart or a failure, so older results no longer apply.
            scan, failed, partial, checks = {'startedAt': timestamp}, False, False, []
        elif message == SCAN_FINISHED:
            scan = {**(scan or {}), 'finishedAt': timestamp,
                    'subscriptions': details.get('total', {}).get('subscriptions'),
                    'statuses': details.get('statusBreakdown', {})}
        elif message == PARTIAL_REPAIR:
            partial = True
        elif message in (STARTUP_FAILED, CHECK_FAILED):
            failed = True
        elif message == CHECK_COMPLETED:
            failed = False
            results = details.get('results', {})
            checks.append({'at': timestamp, **{key: results.get(key) for key in (
                'totalUsers', 'usersWithIssues', 'totalFixed', 'errorCount')}})
    status, code = verdict(scan, failed, partial, checks)
    return {'status': status, 'scan': scan, 'lastChecks': checks[-2:],
            'pageRetries': counts[PAGE_RETRIED], 'tokenRetries': counts[TOKEN_RETRIED],
            'failures': counts[STARTUP_FAILED] + counts[CHECK_FAILED]}, code


def verdict(scan, failed, partial, checks):
    if partial:
        return 'repairing_from_incomplete_scan', 1
    if failed:
        return 'scan_or_check_failed', 1
    if scan is not None and 'finishedAt' not in scan:
        return 'scan_unfinished', 2
    if not checks:
        return 'no_completed_check', 2
    if any(value is None for value in checks[-1].values()):
        return 'unreadable_check', 2
    if checks[-1]['errorCount'] > 0:
        return 'repair_errors', 1
    # Missing users with nothing fixed and no errors means Twitch answered 409 for all of them.
    if len(checks) > 1 and all(check['usersWithIssues'] and check['totalFixed'] == 0
                               and check['errorCount'] == 0 for check in checks[-2:]):
        return 'repeating_existing_subscriptions', 1
    return 'healthy', 0


def main():
    sys.stdin.reconfigure(encoding='utf-8', errors='replace')
    summary, code = summarize(sys.stdin)
    print(json.dumps(summary, indent=2))
    return code


if __name__ == '__main__':
    sys.exit(main())
