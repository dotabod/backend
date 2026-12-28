#!/usr/bin/env python3
"""Group a Dotabod service's logged errors and warnings from stdin, without IDs or details.

Exit codes: 0 no errors, 1 errors found, 2 no log lines recognized.
"""

import json
import re
import sys

MAX_GROUPS = 20
MAX_TEXT = 160

FORMATS = [re.compile(pattern) for pattern in (
    # packages/shared-utils/src/logger-impl.ts
    r'\[(?P<at>[^\]]+)\] (?P<level>error|warn|info|http|verbose|debug|silly): (?P<text>.*)',
    # Vision: with the logger name in api_server.py, without it elsewhere.
    r'(?P<at>\d{4}-\d\d-\d\d \d\d:\d\d:\d\d,\d+) - (?:[\w.]+ - )?'
    r'(?P<level>CRITICAL|ERROR|WARNING|INFO|DEBUG) - (?P<text>.*)',
    # gunicorn, which serves Vision
    r'\[(?P<at>[^\]]+)\] \[\d+\] \[(?P<level>CRITICAL|ERROR|WARNING|INFO|DEBUG)\] (?P<text>.*)',
)]
LEVELS = {'error': 'errors', 'critical': 'errors', 'warn': 'warnings', 'warning': 'warnings'}
# Crashes, tracebacks and console.error calls print lines without a level.
UNFORMATTED = re.compile(r'\s*(?:Traceback \(most recent|(?:Uncaught )?\w*(?:Error|Exception)\b)')

# The same rules as scrubText in packages/shared-utils/src/error-reporter.ts.
SCRUB = [(re.compile(pattern, re.IGNORECASE), replacement) for pattern, replacement in (
    (r'\b(Bearer|OAuth)\s+\S+', r'\1 <redacted>'),
    (r'(\w+://)[^\s/@]+@', r'\1<redacted>@'),
    (r'(https?://[^\s?#]+)[?#]\S*', r'\1'),
    (r'''[^\s@"'<>]+@[^\s@"'<>]+\.[a-z]{2,}''', '<email>'),
    (r'(?=[\w-]*\d)[\w-]{20,}', '<id>'),
    (r'\d{6,}', '<id>'),
)]


def scrub(text):
    # Details follow the message as JSON and can hold user IDs, which are also tokens.
    text = text.split(' {"', 1)[0]
    for pattern, replacement in SCRUB:
        text = pattern.sub(replacement, text)
    return text[:MAX_TEXT].strip()


def summarize(lines):
    groups = {'errors': {}, 'warnings': {}}
    recognized, unformatted, first, last = 0, 0, None, None
    for line in lines:
        match = next(filter(None, (pattern.match(line) for pattern in FORMATS)), None)
        if match is None:
            unformatted += UNFORMATTED.match(line) is not None
            continue
        recognized += 1
        at = match['at']
        first, last = first or at, at
        kind = LEVELS.get(match['level'].lower())
        if kind is not None:
            text = scrub(match['text'])
            group = groups[kind].setdefault(text, {'count': 0, 'first': at, 'message': text})
            group['count'] += 1
            group['last'] = at
    summary = {'lines': recognized, 'from': first, 'to': last,
               'unformattedErrorLines': unformatted}
    for kind, found in groups.items():
        ranked = sorted(found.values(), key=lambda group: -group['count'])
        summary[kind] = ranked[:MAX_GROUPS]
        summary[f'{kind}NotShown'] = len(ranked[MAX_GROUPS:])
    if groups['errors'] or unformatted:
        return summary, 1
    return summary, 0 if recognized else 2


def main():
    sys.stdin.reconfigure(encoding='utf-8', errors='replace')
    summary, code = summarize(sys.stdin)
    print(json.dumps(summary, indent=2))
    return code


if __name__ == '__main__':
    sys.exit(main())
