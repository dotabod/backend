#!/usr/bin/env python3
"""Watches the Rust services on the production host and puts Node back when one misbehaves.

  guard.py watch               runs until it is stopped, as the systemd service does
  guard.py status              what runs, what would be put back, and what happened
  guard.py rollback <service>  puts the last Node version back now

Only the standard library of Python 3.10, because the host has nothing else. A false alarm costs
one restart, so the limits are strict. They come from weeks of production history.
"""

import fcntl
import json
import os
import re
import socket
import sqlite3
import subprocess
import sys
import time
import urllib.error
import urllib.request
from collections import deque
from datetime import datetime, timezone
from pathlib import Path

APPS = {'dota': 'i8gccg8', 'steam': 'wsgwk8s', 'twitch-chat': 'zwgkg48', 'twitch-events': 'zwg4g4c'}
PORTS = {'dota': 5120, 'steam': 5035, 'twitch-chat': 5005, 'twitch-events': 5011}
# These two answer HTTP. The others only have to accept a connection.
PATHS = {'dota': '/', 'twitch-events': '/webhook'}
APPS_DIR = Path(os.environ.get('GUARD_APPS_DIR', '/data/coolify/applications'))
STATE_DIR = Path(os.environ.get('GUARD_STATE_DIR', '/var/lib/dotabod-guard'))
PUBLIC_URL = os.environ.get('GUARD_PUBLIC_URL', 'https://gsi.dotabod.com/')
KUMA = os.environ.get('GUARD_KUMA', '/var/lib/docker/volumes/loook00_uptime-kuma/_data/kuma.db')

EVERY = 5
MINUTE = 60
HOUR = 60 * MINUTE
DOWN_FOR = 30
CRASHES, CRASHES_WITHIN = 2, 10 * MINUTE
# Steam's game coordinator is often away for some minutes, and longer on Tuesdays.
UNHEALTHY_FOR, UNHEALTHY_FOR_NEW, NEW_FOR = 15 * MINUTE, 5 * MINUTE, 15 * MINUTE
DISCONNECTED_FOR = 90
MEMORY_MIB, MEMORY_MIB_DOTA = 512, 1024
BUSY_CORES, BUSY_FOR = 0.9, 3 * MINUTE
TRAFFIC_RECENT, TRAFFIC_USUAL, TRAFFIC_SHARE = 90, 30 * MINUTE, 0.3
ENOUGH, FEW = 12, 0.2
NODE_IS_GOOD_AFTER = 10 * MINUTE
QUIET_AFTER = 24 * HOUR
RETRY_AFTER = MINUTE

LINE = re.compile(r'\[[^\]]+\] (\w+): (.*)')
HEARTBEAT = 'failed to send heartbeat'
# In the log of a service: more than this many lines within some seconds. The newest Rust version
# among the suspects is put back.
TOO_MANY = [
    *((service, re.compile(rf'error: (?!.*{HEARTBEAT})'), 10, 5 * MINUTE, [service], 'errors')
      for service in APPS),
    ('twitch-chat', re.compile('warn: Twitch chat delivery rejected'), 40, 5 * MINUTE,
     ['twitch-chat', 'dota'], 'refused chat messages'),
    ('twitch-events', re.compile('info: twitch-events Disabling user'), 8, 10 * MINUTE,
     ['twitch-events'], 'disabled streamers'),
]
# In the log of a service: a line that always comes back within this many seconds.
TOO_QUIET = [
    ('twitch-events', re.compile('info: .*Health check completed'), 12 * MINUTE,
     ['twitch-events'], 'finished subscription check'),
    ('twitch-chat', re.compile('info: updated (online|offline) event'), 20 * MINUTE,
     ['twitch-chat', 'twitch-events'], 'stream going online or offline'),
]
# Monitors of Uptime Kuma that the services report to. It calls one down after four bad minutes, and
# can still do so just after a change that ended the problem.
MONITOR_LAGS = 5 * MINUTE
MONITORS = {
    'Steam worker': ['steam'],
    'Twitch EventSub (bot to Twitch)': ['twitch-chat'],
    'Twitch chat bot': ['twitch-chat'],
    'dota Supabase': ['dota'],
    'dota to steam socket': ['dota', 'steam'],
    'twitch-chat Supabase': ['twitch-chat'],
    'twitch-events Supabase': ['twitch-events'],
}

MATCHES = """
SET default_transaction_read_only = on;
SET statement_timeout = '10s';
WITH m AS (
  SELECT extract(epoch FROM now() - created_at)::numeric AS age, won, "predictionId" AS prediction
  FROM public.matches WHERE created_at > now() - interval '7 days 6 hours'
), w AS (SELECT least({age}, 3600) AS short, least({age}, 21600) AS long)
SELECT json_build_object(
  'matches', count(*) FILTER (WHERE age < short),
  'usualMatches', count(*) FILTER (WHERE age >= 86400 AND mod(age, 86400) < short) / 7.0,
  'predictions', count(prediction) FILTER (WHERE age < long),
  'usualPredictions', count(prediction) FILTER (WHERE age >= 86400 AND mod(age, 86400) < long) / 7.0,
  'old', count(*) FILTER (WHERE age BETWEEN 5400 AND long),
  'oldWithResult', count(won) FILTER (WHERE age BETWEEN 5400 AND long)
) FROM m, w;
"""


class GuardError(Exception):
    pass


def tag_of(image):
    """An image as Coolify stores it, which also checks that it is one of ours."""
    found = re.fullmatch('ghcr.io/dotabod/[a-z-]+@sha256:([0-9a-f]{64})', image)
    if found is None:
        raise GuardError('Unexpected image')
    return 'sha256-' + found[1]


def with_image(compose, image):
    changed, count = re.subn(r'(?m)^(\s+image: ).*$', lambda line: f"{line[1]}'{image}'", compose)
    if count != 1:
        raise GuardError('The Compose file of Coolify does not name exactly one image')
    return changed


class Host:
    """Everything that touches the machine."""

    def run(self, *command, text=None, timeout=60):
        return subprocess.run(command, capture_output=True, text=True, errors='replace', input=text,
                              timeout=timeout)

    def containers(self):
        shown = self.run('docker', 'inspect', *APPS.values())
        if shown.returncode != 0 and 'no such object' not in shown.stderr.lower():
            raise GuardError('Docker does not answer')
        found = {}
        for container in json.loads(shown.stdout or '[]'):
            networks = container['NetworkSettings']['Networks'].values()
            state = container['State']
            found[container['Name'].lstrip('/')] = {
                'id': container['Id'],
                'image': container['Config']['Image'],
                'isRust': (container['Config']['Labels'] or {}).get('com.dotabod.runtime') == 'rust',
                'created': self.seconds(container['Created']),
                'started': self.seconds(state['StartedAt']),
                'restarts': container['RestartCount'],
                'health': (state.get('Health') or {}).get('Status', 'healthy'),
                'address': next((network['IPAddress'] for network in networks if network['IPAddress']), ''),
                'pid': state['Pid'],
            }
        return {service: found[app] for service, app in APPS.items() if app in found}

    @staticmethod
    def seconds(at):
        return datetime.strptime(at[:19], '%Y-%m-%dT%H:%M:%S').replace(tzinfo=timezone.utc).timestamp()

    def ask(self, service, container):
        """What the service answers, or None if it does not."""
        address, port = container['address'], PORTS[service]
        try:
            if service not in PATHS:
                socket.create_connection((address, port), timeout=5).close()
                return ''
            with urllib.request.urlopen(f'http://{address}:{port}{PATHS[service]}', timeout=5) as reply:
                return reply.read(1000).decode(errors='replace')
        except OSError:
            return None

    def usage(self, container):
        """Bytes received, processor seconds and MiB of memory, or None while it is not running."""
        process = Path('/proc', str(container['pid']))
        try:
            group = Path('/sys/fs/cgroup' + (process / 'cgroup').read_text().strip().split('::', 1)[1])
            received = re.search(r'eth0:\s*(\d+)', (process / 'net/dev').read_text())
            cpu = re.search(r'usage_usec (\d+)', (group / 'cpu.stat').read_text())
            memory = re.search(r'(?m)^anon (\d+)', (group / 'memory.stat').read_text())
            return int(received[1]), int(cpu[1]) / 1e6, int(memory[1]) / 2**20
        except (OSError, IndexError, TypeError):
            return None

    def log(self, service, since, until):
        shown = self.run('docker', 'logs', '--since', f'{since:.3f}', '--until', f'{until:.3f}', APPS[service])
        return (shown.stdout + shown.stderr).splitlines()

    def query(self, statement):
        names = self.run('docker', 'ps', '--filter', 'name=^supabase-db-', '--format', '{{.Names}}')
        names = names.stdout.split()
        if len(names) != 1:
            return None
        shown = self.run('docker', 'exec', '-i', names[0], 'psql', '-U', 'postgres', '-d', 'postgres',
                         '-XAtq', '-v', 'ON_ERROR_STOP=1', text=statement)
        return shown.stdout.strip() if shown.returncode == 0 else None

    def matches(self, age):
        found = self.query(MATCHES.format(age=int(age)))
        return json.loads(found) if found else None

    def down_monitors(self):
        """Names of the monitors that are down, and when Uptime Kuma saw it last."""
        latest = """SELECT m.name, h.status, strftime('%s', h.time) FROM monitor m JOIN heartbeat h
            ON h.id = (SELECT max(id) FROM heartbeat WHERE monitor_id = m.id) WHERE m.active"""
        try:
            kuma = sqlite3.connect(f'file:{KUMA}?mode=ro', uri=True, timeout=2)
            try:
                return {name: int(at) for name, status, at in kuma.execute(latest) if status == 0}
            finally:
                kuma.close()
        except sqlite3.Error:
            return {}

    def is_outside_fine(self):
        """Whether the database and the way in from the internet work. No version can help if not."""
        try:
            with urllib.request.urlopen(PUBLIC_URL, timeout=10) as reply:
                is_reachable = reply.status == 200
        except OSError:
            is_reachable = False
        return is_reachable and self.query('SELECT 1') == '1'

    def hold(self, service, image):
        """Keeps the image. Coolify deletes old ones, but never one that a container uses."""
        name = 'dotabod-guard-' + service
        shown = self.run('docker', 'inspect', '-f', '{{.Config.Image}}', name)
        if shown.stdout.strip() == image:
            return
        self.run('docker', 'rm', name)
        if self.run('docker', 'create', '--name', name, '--network', 'none', image).returncode != 0:
            raise GuardError('Could not keep the image to go back to')

    def save_log(self, service, now):
        """The container and its log are gone after the change. The log can hold user tokens."""
        folder = STATE_DIR / 'logs'
        folder.mkdir(mode=0o700, parents=True, exist_ok=True)
        path = folder / f'{service}-{datetime.fromtimestamp(now, timezone.utc):%Y%m%dT%H%M%SZ}.log'
        with open(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), 'w') as file:
            subprocess.run(['docker', 'logs', '--since', '6h', APPS[service]], stdout=file,
                           stderr=subprocess.STDOUT, timeout=30)
        for old in sorted(folder.glob('*.log'), key=lambda file: file.stat().st_mtime)[:-10]:
            old.unlink()

    def start(self, service, image):
        """Replaces the container, from the files that Coolify itself starts it with."""
        app = APPS[service]
        path = APPS_DIR / app / 'docker-compose.yaml'
        with open(STATE_DIR / 'lock', 'w') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            changed = with_image(path.read_text(), image)
            path.with_suffix('.guard').write_text(changed)
            path.with_suffix('.guard').replace(path)
            shown = self.run('docker', 'compose', '-p', app, '--project-directory', str(path.parent),
                             '-f', str(path), 'up', '-d', '--pull', 'missing', timeout=180)
        if shown.returncode != 0:
            # Its messages can quote settings of the service.
            raise GuardError(f'Docker Compose ended with {shown.returncode}')

    def pin(self, service, image):
        """Tells Coolify, or its next restart of the app would bring the Rust version back."""
        app, tag = f"App\\Models\\Application::where('uuid', '{APPS[service]}')", tag_of(image)
        code = (f"{app}->update(['docker_registry_image_tag' => '{tag}']); "
                f"echo {app}->value('docker_registry_image_tag');")
        shown = self.run('docker', 'exec', 'coolify', 'php', 'artisan', 'tinker', '--execute=' + code)
        if shown.stdout.strip() != tag:
            raise GuardError('Coolify did not confirm the image')

    def record(self, entry):
        with open(STATE_DIR / 'history.jsonl', 'a') as file:
            file.write(json.dumps(entry) + '\n')

    def tell(self, text):
        print(text, flush=True)
        url = os.environ.get('DISCORD_SERVER_WEBHOOK')
        if not url:
            return
        body = json.dumps({'content': text[:1900], 'allowed_mentions': {'parse': []}}).encode()
        headers = {'Content-Type': 'application/json', 'User-Agent': 'dotabod-guard/1.0'}
        try:
            urllib.request.urlopen(urllib.request.Request(url, body, headers), timeout=10).close()
        except OSError as error:
            # The address is a secret.
            print('Could not send the alert: ' + type(error).__name__, flush=True)

    def wait(self, seconds):
        time.sleep(seconds)

    def now(self):
        return time.time()


class Guard:
    def __init__(self, host, services=None):
        self.host = host
        # For each service: `image` and `isRust` of what runs, `since` when, and the `good` image.
        self.services = services or {}
        self.bad = {}
        self.crashes = {service: deque(maxlen=20) for service in APPS}
        self.seen = {}
        self.usage = {}
        self.traffic = deque()
        self.lines = [deque(maxlen=1000) for _ in TOO_MANY]
        # The guard has not read what the services logged before it started.
        self.heard = dict.fromkeys(range(len(TOO_QUIET)), host.now())
        self.told = set()
        self.not_before = 0
        self.log_read = None
        self.matches_read = 0
        self.retry_at = 0

    def lasts(self, key, is_bad, now):
        """For how many seconds something has been bad without a break."""
        if not is_bad:
            self.bad.pop(key, None)
            return 0
        return now - self.bad.setdefault(key, now)

    def newest(self, suspects):
        """The Rust version that came last, which is the likeliest cause."""
        rust = [service for service in suspects if self.services.get(service, {}).get('isRust')]
        return max(rust, key=lambda service: self.services[service]['since'], default=None)

    def tell_once(self, key, text):
        if key not in self.told:
            self.told.add(key)
            self.host.tell(text)

    def tick(self):
        now = self.host.now()
        containers = self.host.containers()
        self.notice(containers, now)
        for find in (self.find_down, self.find_usage, self.find_in_logs, self.find_in_matches,
                     self.find_in_monitors):
            # Each finds (suspects, reason, whether something outside could be the cause).
            for suspects, reason, could_be_outside in find(containers, now):
                service = self.newest(suspects)
                if service is None or now < self.retry_at:
                    continue
                if could_be_outside and not self.host.is_outside_fine():
                    self.not_before = now
                    self.tell_once(('outside', int(now // HOUR)),
                                   f'{service}: {reason}. The database or the way in from the internet '
                                   'has a problem too, so I leave the version as it is.')
                    continue
                self.roll_back(service, reason)
                return

    def notice(self, containers, now):
        """Follows which version runs, and remembers the last Node version that worked."""
        for service, container in containers.items():
            known = self.services.setdefault(service, {})
            if known.get('image') != container['image']:
                known.update(image=container['image'], isRust=container['isRust'], since=container['started'])
                self.bad = {key: at for key, at in self.bad.items() if key[0] != service}
                if known['isRust']:
                    back = 'I put Node back if it misbehaves.' if known.get('good') else 'I know no Node version to put back!'
                    self.host.tell(f'{service}: the Rust version runs now. {back}')
            if not known['isRust'] and known.get('good') != container['image']:
                if now - container['started'] >= NODE_IS_GOOD_AFTER and container['health'] == 'healthy':
                    self.host.hold(service, container['image'])
                    known['good'] = container['image']
            if known['isRust'] and now - known['since'] >= QUIET_AFTER:
                self.tell_once(('quiet', service, known['image']),
                               f'{service}: the Rust version has run for a day without a problem.')

    def find_down(self, containers, now):
        for service in self.services:
            container = containers.get(service)
            answer = self.host.ask(service, container) if container else None
            if self.lasts((service, 'down'), answer is None, now) >= DOWN_FOR:
                yield [service], f'it has not answered for {DOWN_FOR} seconds', False
            if service == 'twitch-events' and answer is not None:
                is_alone = '"eventsConnected":true' not in answer.replace(' ', '')
                if self.lasts((service, 'alone'), is_alone, now) >= DISCONNECTED_FOR:
                    yield (['twitch-events', 'twitch-chat'],
                           'twitch-chat and twitch-events have not been connected for 90 seconds', False)
            if container is None:
                continue
            last, restarts = self.seen.get(service, (None, 0))
            if last != container['id']:
                # Earlier restarts of a container that is not new say nothing about now.
                restarts = 0 if now - container['created'] < CRASHES_WITHIN else container['restarts']
            self.crashes[service].extend([now] * (container['restarts'] - restarts))
            self.seen[service] = container['id'], container['restarts']
            start = max(now - CRASHES_WITHIN, self.services[service]['since'])
            if sum(at >= start for at in self.crashes[service]) >= CRASHES:
                yield [service], 'it crashed more than once in ten minutes', False
            is_new = now - self.services[service]['since'] < NEW_FOR
            unhealthy = self.lasts((service, 'health'), container['health'] != 'healthy', now)
            if unhealthy >= (UNHEALTHY_FOR_NEW if is_new else UNHEALTHY_FOR):
                yield [service], f'its health check has failed for {int(unhealthy // MINUTE)} minutes', False

    def find_usage(self, containers, now):
        for service, container in containers.items():
            usage = self.host.usage(container)
            if usage is None:
                continue
            received, cpu, memory = usage
            last = self.usage.get(service)
            self.usage[service] = container['id'], container['pid'], now, received, cpu
            limit = MEMORY_MIB_DOTA if service == 'dota' else MEMORY_MIB
            if self.lasts((service, 'memory'), memory > limit, now) >= MINUTE:
                yield [service], f'it uses more than {limit} MiB of memory', False
            if last is None or last[:2] != (container['id'], container['pid']) or now <= last[2]:
                continue
            seconds = now - last[2]
            is_busy = (cpu - last[4]) / seconds >= BUSY_CORES
            if self.lasts((service, 'cpu'), is_busy, now) >= BUSY_FOR:
                yield [service], 'it has used a whole processor core for three minutes', False
            if service == 'dota':
                self.traffic.append((now, seconds, received - last[3]))
        while self.traffic and self.traffic[0][0] < now - TRAFFIC_USUAL:
            self.traffic.popleft()
        recent, usual = [0, 0], [0, 0]
        for at, seconds, received in self.traffic:
            total = recent if at > now - TRAFFIC_RECENT else usual
            total[0] += seconds
            total[1] += received
        if recent[0] >= MINUTE and usual[0] >= 5 * MINUTE:
            share = (recent[1] / recent[0]) / max(usual[1] / usual[0], 1)
            if share < TRAFFIC_SHARE and usual[1] / usual[0] > 20_000:
                yield ['dota'], f'game data fell to {share:.0%} of what is usual', True

    def find_in_logs(self, containers, now):
        # Docker may still be writing the last second.
        until = now - 1
        since, self.log_read = self.log_read or until - MINUTE, until
        for service in containers:
            for line in self.host.log(service, since, until):
                found = LINE.match(line)
                if found:
                    self.read_line(service, f'{found[1]}: {found[2]}', now)
        for (_, _, limit, seconds, suspects, what), times in zip(TOO_MANY, self.lines):
            newest = self.newest(suspects)
            if newest is None:
                continue
            start = max(now - seconds, self.services[newest]['since'], self.not_before)
            count = sum(at >= start for at in times)
            if count >= limit:
                yield suspects, f'{count} {what} within {seconds // MINUTE} minutes', True
        for index, (_, _, seconds, suspects, what) in enumerate(TOO_QUIET):
            newest = self.newest(suspects)
            if newest is None:
                continue
            last = max(self.heard[index], self.services[newest]['since'], self.not_before)
            if now - last >= seconds:
                yield suspects, f'no {what} for {seconds // MINUTE} minutes', True

    def read_line(self, service, text, now):
        for (name, pattern, *_), times in zip(TOO_MANY, self.lines):
            if name == service and pattern.match(text):
                times.append(now)
        for index, (name, pattern, *_) in enumerate(TOO_QUIET):
            if name == service and pattern.match(text):
                self.heard[index] = now
        if self.services[service]['isRust'] and text.startswith('error: ') and HEARTBEAT not in text:
            # Without the details, which can hold user tokens.
            kind = re.sub(r'\S*\d\S*', '#', text[7:].split(' {', 1)[0])[:120]
            self.tell_once(('error', service, self.services[service]['image'], kind),
                           f'{service}: new kind of error in the Rust version: {kind}')

    def find_in_matches(self, _, now):
        newest = self.newest(APPS)
        if newest is None or now - self.matches_read < MINUTE:
            return
        self.matches_read = now
        found = self.host.matches(now - max(self.services[newest]['since'], self.not_before))
        if found is None:
            return
        for what in ('matches', 'predictions'):
            count, usual = found[what], found['usual' + what.capitalize()]
            if usual >= ENOUGH and count <= FEW * usual:
                yield APPS, f'only {count} new {what}, where {usual:.0f} are usual', True
        if found['old'] >= ENOUGH and found['oldWithResult'] < found['old'] / 2:
            yield APPS, f"only {found['oldWithResult']} of {found['old']} matches got a result", True

    def find_in_monitors(self, _, now):
        for name, at in self.host.down_monitors().items():
            suspects = MONITORS.get(name, [])
            if self.newest(suspects) is None:
                continue
            changed = max(self.services[service]['since'] for service in suspects if service in self.services)
            if at > max(max(changed, self.not_before) + MONITOR_LAGS, now - 3 * MINUTE):
                yield suspects, f'Uptime Kuma says that "{name}" is down', True

    def roll_back(self, service, reason):
        """Puts the last Node version back. Returns whether it answers."""
        known, began = self.services[service], self.host.now()
        good = known.get('good')
        self.retry_at = began + RETRY_AFTER
        if not good:
            self.tell_once(('no way back', service, known['image']),
                           f'{service}: {reason}. I know no Node version to put back, please look now!')
            return False
        try:
            self.host.save_log(service, began)
        except (OSError, subprocess.SubprocessError) as error:
            self.host.tell(f'{service}: could not save the log: {type(error).__name__}')
        try:
            began = self.host.now()
            self.host.start(service, good)
            while not self.answers(service, good):
                if self.host.now() - began > MINUTE:
                    raise GuardError('Node does not answer either')
                self.host.wait(0.5)
        except (GuardError, OSError, subprocess.SubprocessError) as error:
            self.tell_once(('failed', service, int(began // (10 * MINUTE))),
                           f'{service}: {reason}. Putting Node back FAILED, please look now! {error}')
            return False
        seconds = self.host.now() - began
        # What happened until now must not count against another Rust service.
        self.not_before = self.host.now()
        note = (f' Now set {service} to node in scripts/deploy/runtimes.json, or a later release '
                'brings Rust back.')
        try:
            self.host.pin(service, good)
        except (GuardError, OSError, subprocess.SubprocessError):
            note += ' Coolify still has the Rust version set: change it there before you redeploy.'
        self.host.record({'at': int(began), 'service': service, 'reason': reason,
                          'from': known['image'], 'to': good, 'seconds': round(seconds, 1)})
        self.host.tell(f'{service}: {reason}. Node is back after {seconds:.0f} seconds.{note}')
        return True

    def answers(self, service, image):
        container = self.host.containers().get(service)
        return (container is not None and container['image'] == image
                and self.host.ask(service, container) is not None)


def load(host):
    try:
        saved = json.loads((STATE_DIR / 'state.json').read_text())
    except FileNotFoundError:
        saved = {}
    return Guard(host, saved)


def save(guard):
    path = STATE_DIR / 'state.json'
    text = json.dumps(guard.services, indent=2) + '\n'
    if not path.exists() or path.read_text() != text:
        path.with_suffix('.new').write_text(text)
        path.with_suffix('.new').replace(path)


def watch(guard):
    failures = 0
    while True:
        began = time.monotonic()
        try:
            guard.tick()
            save(guard)
            failures = 0
        except (GuardError, OSError, ValueError, subprocess.SubprocessError) as error:
            failures += 1
            print(f'Could not check: {type(error).__name__} {error}', flush=True)
            if failures == MINUTE // EVERY:
                guard.host.tell('The guard has not been able to check the services for a minute.')
        time.sleep(max(1, EVERY - (time.monotonic() - began)))


def main():
    command, *names = sys.argv[1:] or ['']
    STATE_DIR.mkdir(mode=0o700, parents=True, exist_ok=True)
    guard = load(Host())
    if command == 'watch':
        watch(guard)
    elif command == 'status':
        for service, known in guard.services.items():
            version = 'Rust' if known['isRust'] else 'Node'
            since = datetime.fromtimestamp(known['since'], timezone.utc)
            print(f"{service:14} {version} since {since:%Y-%m-%d %H:%M} UTC, "
                  f"back to {known.get('good', 'nothing')[-12:]}")
        path = STATE_DIR / 'history.jsonl'
        entries = path.read_text().splitlines() if path.exists() else []
        for entry in map(json.loads, entries[-10:]):
            at = datetime.fromtimestamp(entry['at'], timezone.utc)
            print(f"{at:%Y-%m-%d %H:%M} UTC {entry['service']}: {entry['reason']} "
                  f"(Node back after {entry['seconds']} s)")
    elif command == 'rollback' and len(names) == 1 and names[0] in APPS:
        service = names[0]
        guard.notice(guard.host.containers(), time.time())
        if not guard.services.get(service, {}).get('isRust'):
            raise GuardError(f'{service} does not run the Rust version')
        is_back = guard.roll_back(service, 'asked for by hand')
        return 0 if is_back else 1
    else:
        print(__doc__, file=sys.stderr)
        return 2
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except GuardError as error:
        sys.exit('Guard: ' + str(error))
