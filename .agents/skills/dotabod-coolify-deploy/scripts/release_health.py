#!/usr/bin/env python3
"""Check the production services without SSH, from New Relic through the `executor` CLI.

Changes nothing. Prints no user IDs, names or log details.
Exit codes: 0 healthy, 1 a problem or logged errors, 2 no usable answer.
"""

import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import log_errors  # noqa: E402

NEW_RELIC_ACCOUNT = 3741385  # also in the connectivity skill's observability notes
TOOL = 'tools["new-relic"].query_actor'
SERVICES = ('dota', 'steam', 'twitch-chat', 'twitch-events')
MAX_SAMPLE_AGE = 180
MAX_ROWS = 1000
# Dota logs these when a match starts and ends.
MATCH_STARTED = '[BETS] Begin opening bets'
MATCH_ENDED = 'Map win team'


class NoAnswer(Exception):
    pass


def queries(minutes):
    names = '(' + ','.join(f"'{service}'" for service in SERVICES) + ')'
    since = f'SINCE {minutes} minutes ago'
    image = ('latest(status) AS status, latest(restartCount) AS restarts, '
             'latest(imageName) AS image, latest(timestamp) AS seen')
    return {
        'services': f'FROM ContainerSample SELECT {image}, latest(cpuPercent) AS cpu, '
                    'latest(memoryUsageBytes) AS memory, '
                    'latest(`label.com.dotabod.runtime`) AS runtime, '
                    'latest(`label.org.opencontainers.image.revision`) AS revision '
                    f'WHERE label.coolify.resourceName IN {names} AND name NOT LIKE '
                    "'dotabod-guard%' FACET label.coolify.resourceName SINCE 5 minutes ago",
        'vision': f"FROM ContainerSample SELECT {image} WHERE name LIKE 'clip-processor-api-%' "
                  'FACET name SINCE 5 minutes ago',
        'lines': f'FROM Log SELECT count(*) AS lines WHERE container_name IN {names} '
                 f'FACET container_name {since}',
        # Crashes print lines without a level, so look for them too.
        'logs': f'FROM Log SELECT container_name, message WHERE container_name IN {names} AND '
                "(message LIKE '%] error: %' OR message LIKE '%] warn: %' OR "
                "((message LIKE 'Traceback%' OR message LIKE '%Error%' OR "
                "message LIKE '%Exception%') AND message NOT LIKE '%] info: %')) "
                f'{since} LIMIT {MAX_ROWS}',
        'matches': "FROM Log SELECT filter(count(*), WHERE message LIKE "
                   f"'%{MATCH_STARTED}%') AS started, filter(count(*), WHERE message LIKE "
                   f"'%{MATCH_ENDED}%') AS ended WHERE container_name = 'dota' {since}",
    }


def executor(*arguments, program=None):
    command = shutil.which('executor')
    if command is None:
        raise NoAnswer('The executor CLI is not installed')
    try:
        done = subprocess.run([command, *arguments], input=program, capture_output=True,
                              encoding='utf-8', errors='replace', timeout=60)
        return json.loads(done.stdout)
    except subprocess.TimeoutExpired as error:
        raise NoAnswer('The executor CLI did not answer within a minute') from error
    except json.JSONDecodeError as error:
        raise NoAnswer('The executor CLI gave no JSON. Check `executor whoami`') from error


def find_connection(described):
    accounts = ' '.join(space.get('accounts') or '' for space in described.get('namespaces', []))
    found = re.search(r'\bacc_[\w-]+', accounts)
    if found is None:
        raise NoAnswer('Executor has no New Relic account')
    return found[0]


def read_rows(answer, wanted):
    execution = answer.get('execution') or {}
    if answer.get('status') != 'completed' or execution.get('ok') is not True:
        message = (execution.get('error') or {}).get('message') or answer.get('status')
        raise NoAnswer('New Relic gave no answer: ' + log_errors.scrub(str(message)))
    account = (execution.get('value') or {}).get('account') or {}
    rows = {name: (account.get(name) or {}).get('results') for name in wanted}
    missing = [name for name, result in rows.items() if result is None]
    if missing:
        raise NoAnswer('New Relic left out: ' + ', '.join(missing))
    return rows


def ask(minutes):
    wanted = queries(minutes)
    fields = ' '.join(f'{name}: nrql(query: {json.dumps(query)}, timeout: 30) {{ results }}'
                      for name, query in wanted.items())
    request = {'accountId': find_connection(executor('describe', TOOL)),
               'input': {'select': f'account(id: {NEW_RELIC_ACCOUNT}) {{ {fields} }}'}}
    program = f'return await {TOOL}({json.dumps(request)})'
    return read_rows(executor('execute', '--file', '-', program=program), wanted)


def check_container(name, row, revision, now, problems):
    age = round(now - (row.get('seen') or 0) / 1000)
    status, restarts = row.get('status') or 'unknown', row.get('restarts') or 0
    if age > MAX_SAMPLE_AGE:
        problems.append(f'{name}: last seen {age} s ago')
    if '(healthy)' not in status:
        problems.append(f'{name}: {status}')
    if restarts:
        problems.append(f'{name}: {restarts:.0f} restarts')
    if revision and not (row.get('revision') or '').startswith(revision):
        problems.append(f'{name}: runs {(row.get("revision") or "an unknown revision")[:12]}')
    return {'status': status, 'restarts': restarts, 'seenSecondsAgo': age,
            'revision': row.get('revision'), 'image': (row.get('image') or '')[-12:]}


def summarize(rows, minutes, revision=None, now=None):
    now = time.time() if now is None else now
    problems, services = [], {}
    found = {row['facet']: row for row in rows['services']}
    lines = {row['facet']: row['lines'] for row in rows['lines']}
    for name in SERVICES:
        row = found.get(name)
        if row is None:
            problems.append(f'{name}: no running container seen')
            continue
        services[name] = check_container(name, row, revision, now, problems)
        # The Node images have no runtime label.
        services[name]['runtime'] = row.get('runtime') or 'node'
        services[name]['cpuPercent'] = round(row.get('cpu') or 0, 1)
        services[name]['memoryMB'] = round((row.get('memory') or 0) / 1e6)
        services[name]['logLines'] = lines.get(name, 0)
        # New Relic returns the newest line first.
        logged = [entry.get('message') or '' for entry in reversed(rows['logs'])
                  if entry.get('container_name') == name]
        logs, _ = log_errors.summarize(logged)
        for key in ('errors', 'warnings', 'unformattedErrorLines'):
            services[name][key] = logs[key]
        errors = sum(group['count'] for group in logs['errors']) + logs['unformattedErrorLines']
        if errors:
            problems.append(f'{name}: {errors} error lines')

    # Each release gives the Vision container a new name, and the old one stays in the samples.
    if rows['vision']:
        newest = max(rows['vision'], key=lambda row: row.get('seen') or 0)
        newest = {**newest, 'revision': (newest.get('image') or '').rpartition(':')[2]}
        services['vision'] = check_container('vision', newest, revision, now, problems)
    else:
        problems.append('vision: no running container seen')

    matches = rows['matches'][0] if rows['matches'] else {}
    summary = {
        'minutes': minutes, 'problems': problems, 'services': services,
        'matches': {'started': matches.get('started', 0), 'ended': matches.get('ended', 0)},
        'logRowsCut': len(rows['logs']) >= MAX_ROWS,
        'notChecked': ['Vision logs: they are not in New Relic', 'public address and socket'],
    }
    if not services or not sum(lines.values()):
        return summary, 2
    return summary, 1 if problems else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--minutes', type=int, default=60, help='how far back to read logs')
    parser.add_argument('--revision', help='commit that every service must run')
    options = parser.parse_args()
    if not 1 <= options.minutes <= 1440:
        parser.error('--minutes must be 1 to 1440')
    if options.revision and re.fullmatch('[0-9a-f]{7,40}', options.revision) is None:
        parser.error('--revision must be a commit SHA')
    try:
        summary, code = summarize(ask(options.minutes), options.minutes, options.revision)
    except NoAnswer as error:
        print(json.dumps({'problems': [str(error)]}, indent=2))
        return 2
    print(json.dumps(summary, indent=2))
    return code


if __name__ == '__main__':
    sys.exit(main())
