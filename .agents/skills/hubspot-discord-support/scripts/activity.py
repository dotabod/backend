"""Count new tickets and threads with inbound activity since an inclusive cutoff."""

import argparse
from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import runpy
from urllib.parse import urlencode


def instant(value):
    parsed = datetime.fromisoformat(value.replace('Z', '+00:00'))
    if parsed.tzinfo is None:
        raise ValueError('Include a timezone in the timestamp')
    return parsed.astimezone(timezone.utc)


def counts(api, since):
    # Search all stages, including tickets already answered or closed.
    tickets = api('POST', '/crm/v3/objects/tickets/search', {
        'filterGroups': [{'filters': [{
            'propertyName': 'createdate', 'operator': 'GTE',
            'value': str(int(since.timestamp() * 1000)),
        }]}],
        'limit': 1,
    })['total']
    if type(tickets) is not int or tickets < 0:
        raise ValueError('Invalid ticket total')
    # Overlap the exclusive API boundary. Only received timestamps qualify,
    # even if an agent sent a later reply on the same thread.
    query = {
        'sort': 'latestMessageTimestamp',
        'latestMessageTimestampAfter': (since - timedelta(seconds=1)).isoformat(),
        'limit': 100,
    }
    inbound = set()
    cursors = set()
    while True:
        page = api('GET', '/conversations/v3/conversations/threads?' + urlencode(query))
        if not isinstance(page['results'], list):
            raise ValueError('Invalid thread page')
        for thread in page['results']:
            thread_id = thread['id']
            received = thread.get('latestMessageReceivedTimestamp')
            if received and instant(received) >= since:
                inbound.add(thread_id)
        after = page.get('paging', {}).get('next', {}).get('after')
        if not page['results'] or not after:
            break
        if after in cursors:
            raise ValueError('Repeated thread cursor')
        cursors.add(after)
        query['after'] = after
    return {'newTickets': tickets, 'inboundThreads': len(inbound)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('since', type=instant, help='ISO timestamp with timezone')
    since = parser.parse_args().since
    if since > datetime.now(timezone.utc) or since.microsecond:
        parser.error('Choose a past cutoff in whole seconds')
    helper = Path.home() / '.claude/skills/hubspot-support'
    if not (helper / 'local.md').is_file() or not (helper / 'hs.py').is_file():
        parser.error('The local HubSpot support helper and setup are required')
    try:
        api = runpy.run_path(str(helper / 'hs.py'))['api']
        result = counts(api, since)
    except (Exception, SystemExit) as error:
        # The helper can include a private response body in its exit message.
        raise SystemExit(f'Activity check incomplete ({type(error).__name__})') from None
    print(json.dumps({'since': since.isoformat(), **result}))


if __name__ == '__main__':
    main()
