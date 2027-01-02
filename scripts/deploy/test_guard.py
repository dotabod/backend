"""Plays outages through the guard with a made-up host and clock."""

import json
import unittest

import guard
from guard import APPS, Guard, GuardError, tag_of, with_image

NODE = {service: f'ghcr.io/dotabod/{service}@sha256:' + 'a' * 64 for service in APPS}
RUST = {service: f'ghcr.io/dotabod/{service}@sha256:' + 'b' * 64 for service in APPS}
START = 1_800_000_000


class FakeHost:
    def __init__(self):
        self.time = START
        self.running = {}
        self.answers = {service: '' for service in APPS}
        self.answers['twitch-events'] = '{"eventsConnected":true,"status":"ok"}'
        self.rates = {service: {'bytes': 900_000, 'cpu': 0.1, 'memory': 80} for service in APPS}
        self.totals = {service: [0, 0.0] for service in APPS}
        self.logs = {service: [] for service in APPS}
        self.found = {'matches': 60, 'usualMatches': 60, 'predictions': 40, 'usualPredictions': 40,
                      'old': 200, 'oldWithResult': 195}
        self.outside_fine = True
        self.down = {}
        self.held, self.pinned, self.told, self.recorded, self.started = {}, {}, [], [], []
        self.broken_images = set()
        self.start_error = self.pin_error = None
        self.next_id = 0
        for service in APPS:
            self.release(service, NODE[service], START - guard.HOUR)

    def release(self, service, image, at=None):
        self.next_id += 1
        at = self.time if at is None else at
        self.running[service] = {
            'id': str(self.next_id), 'image': image, 'isRust': image == RUST[service], 'created': at,
            'started': at, 'restarts': 0, 'health': 'healthy', 'address': '10.0.0.1', 'pid': self.next_id}
        self.totals[service] = [0, 0.0]

    def containers(self):
        return {service: dict(container) for service, container in self.running.items()}

    def ask(self, service, container):
        return None if container['image'] in self.broken_images else self.answers[service]

    def usage(self, container):
        service = next(name for name, other in self.running.items() if other['id'] == container['id'])
        return (*self.totals[service], self.rates[service]['memory'])

    def log(self, service, since, until):
        lines, self.logs[service] = self.logs[service], []
        return lines

    def matches(self, age):
        return self.found

    def down_monitors(self):
        return self.down

    def is_outside_fine(self):
        return self.outside_fine

    def hold(self, service, image):
        self.held[service] = image

    def save_log(self, service, now):
        pass

    def start(self, service, image):
        if self.start_error:
            raise self.start_error
        self.started.append((service, image))
        self.release(service, image)
        self.time += 8

    def pin(self, service, image):
        if self.pin_error:
            raise self.pin_error
        self.pinned[service] = image

    def record(self, entry):
        self.recorded.append(entry)

    def tell(self, text):
        self.told.append(text)

    def wait(self, seconds):
        self.time += seconds

    def now(self):
        return self.time


class GuardTests(unittest.TestCase):
    def setUp(self):
        self.host = FakeHost()
        self.guard = Guard(self.host)
        self.play(guard.MINUTE)

    def play(self, seconds, each=None):
        """Lets time pass, and returns after how many seconds a version was put back."""
        began, before = self.host.time, len(self.host.started)
        while self.host.time < began + seconds:
            self.host.time += guard.EVERY
            for service, total in self.host.totals.items():
                total[0] += self.host.rates[service]['bytes'] * guard.EVERY
                total[1] += self.host.rates[service]['cpu'] * guard.EVERY
            # What always shows up in the logs of a healthy night.
            if self.host.time % 300 < guard.EVERY:
                self.host.logs['twitch-events'].append('[t] info: [TWITCHEVENTS] Health check completed {}')
                self.host.logs['twitch-chat'].append('[t] info: updated online event')
            if each:
                each()
            self.guard.tick()
            if len(self.host.started) > before:
                return self.host.time - began
        return None

    def release_rust(self, *services):
        for service in services or ['dota']:
            self.host.release(service, RUST[service])
            self.host.time += guard.EVERY

    def assert_back(self, service, reason):
        self.assertEqual(self.host.started, [(service, NODE[service])])
        self.assertEqual(self.host.pinned, {service: NODE[service]})
        self.assertIn(reason, self.host.recorded[0]['reason'])
        self.assertIn('Node is back after 8 seconds.', self.host.told[-1])

    def test_healthy_rust_stays_and_is_reported_after_a_day(self):
        self.release_rust(*APPS)
        self.assertIsNone(self.play(25 * guard.HOUR))
        self.assertEqual(self.host.held, NODE)
        self.assertEqual(sum('for a day without a problem' in text for text in self.host.told), 4)
        self.assertEqual(len(self.host.told), 8)

    def test_node_is_never_replaced(self):
        self.host.answers['dota'] = None
        self.host.running['steam']['health'] = 'unhealthy'
        self.assertIsNone(self.play(guard.HOUR))

    def test_silent_service_is_back_within_a_minute(self):
        for service in APPS:
            with self.subTest(service=service):
                self.setUp()
                self.release_rust(service)
                self.play(guard.MINUTE)
                self.host.broken_images.add(RUST[service])
                self.assertLess(self.play(guard.HOUR), 50)
                self.assert_back(service, 'not answered')

    def test_missing_container_counts_as_silent(self):
        self.release_rust()
        self.play(guard.MINUTE)
        del self.host.running['dota']
        self.assertLess(self.play(guard.HOUR), 50)
        self.assert_back('dota', 'not answered')

    def test_short_outage_of_a_release_changes_nothing(self):
        self.release_rust()
        self.play(guard.MINUTE)
        answers, self.host.answers['dota'] = self.host.answers['dota'], None
        self.play(20)
        self.host.answers['dota'] = answers
        self.assertIsNone(self.play(guard.HOUR))

    def test_second_crash_puts_node_back_and_a_single_one_does_not(self):
        self.release_rust('steam')
        self.play(guard.MINUTE)
        self.host.running['steam']['restarts'] = 1
        self.assertIsNone(self.play(guard.HOUR))
        self.host.running['steam']['restarts'] = 2
        self.assertIsNone(self.play(guard.MINUTE))
        self.host.running['steam']['restarts'] = 3
        self.assertLess(self.play(guard.HOUR), 20)
        self.assert_back('steam', 'crashed')

    def test_crash_loop_right_after_the_release(self):
        self.host.release('dota', RUST['dota'])
        self.host.running['dota']['restarts'] = 5
        self.assertLess(self.play(guard.HOUR), 20)
        self.assert_back('dota', 'crashed')

    def test_failing_health_check_gets_less_time_after_a_release(self):
        self.release_rust('steam')
        self.host.running['steam']['health'] = 'unhealthy'
        self.assertAlmostEqual(self.play(guard.HOUR), 5 * guard.MINUTE, delta=20)
        self.assert_back('steam', 'health check')
        self.setUp()
        self.release_rust('steam')
        self.play(guard.HOUR)
        self.host.running['steam']['health'] = 'unhealthy'
        self.assertAlmostEqual(self.play(guard.HOUR), 15 * guard.MINUTE, delta=20)

    def test_twitch_services_that_lost_each_other_put_the_newer_one_back(self):
        self.release_rust('twitch-chat')
        self.play(guard.HOUR)
        self.release_rust('twitch-events')
        self.play(guard.MINUTE)
        self.host.answers['twitch-events'] = '{"eventsConnected":false,"status":"ok"}'
        self.assertAlmostEqual(self.play(guard.HOUR), 98, delta=10)
        self.assert_back('twitch-events', 'not been connected')

    def test_memory_and_processor_limits(self):
        for name, value, reason in [('memory', 1200, 'memory'), ('cpu', 1.0, 'processor')]:
            with self.subTest(name=name):
                self.setUp()
                self.release_rust()
                self.play(guard.MINUTE)
                self.host.rates['dota'][name] = value
                self.assertLess(self.play(guard.HOUR), 4 * guard.MINUTE)
                self.assert_back('dota', reason)

    def test_lost_game_data_puts_node_back_unless_the_way_in_is_down(self):
        self.release_rust()
        self.play(guard.HOUR)
        self.host.rates['dota']['bytes'] = 90_000
        self.host.outside_fine = False
        self.assertIsNone(self.play(3 * guard.MINUTE))
        self.assertEqual(sum('leave the version' in text for text in self.host.told), 1)
        self.host.outside_fine = True
        self.assertLess(self.play(guard.MINUTE), 20)
        self.assert_back('dota', 'game data fell')

    def test_many_errors_put_node_back_but_failed_heartbeats_do_not(self):
        self.release_rust('twitch-chat')
        self.play(guard.MINUTE)
        failed = '[t] error: uptime heartbeat: failed to send heartbeat {"error":"x"}'
        self.assertIsNone(self.play(guard.HOUR, lambda: self.host.logs['twitch-chat'].append(failed)))
        error = '[t] error: [EVENTSUB] Could not read an event abc123 {"token":"secret"}'
        self.assertLess(self.play(guard.HOUR, lambda: self.host.logs['twitch-chat'].append(error)), 70)
        self.assert_back('twitch-chat', '10 errors')
        new = [text for text in self.host.told if 'new kind of error' in text]
        self.assertEqual(new, ['twitch-chat: new kind of error in the Rust version: '
                               '[EVENTSUB] Could not read an event #'])

    def test_errors_during_an_outage_outside_do_not_count_afterwards(self):
        self.release_rust('twitch-events')
        self.play(guard.MINUTE)
        self.host.outside_fine = False
        self.assertIsNone(self.play(10 * guard.MINUTE, lambda: self.host.logs['twitch-events'].append('[t] error: x')))
        self.host.outside_fine = True
        self.assertIsNone(self.play(guard.HOUR))

    def test_refused_messages_put_the_newer_of_both_services_back(self):
        self.release_rust('twitch-chat')
        self.play(guard.HOUR)
        self.release_rust('dota')
        self.play(guard.MINUTE)
        line = '[t] warn: Twitch chat delivery rejected {}'
        self.assertIsNotNone(self.play(guard.HOUR, lambda: self.host.logs['twitch-chat'].append(line)))
        self.assert_back('dota', 'refused chat messages')

    def test_one_cause_does_not_put_two_services_back(self):
        self.release_rust('twitch-chat')
        self.play(guard.HOUR)
        self.release_rust('dota')
        self.play(guard.MINUTE)
        self.host.logs['twitch-chat'] += ['[t] warn: Twitch chat delivery rejected {}'] * 200
        self.assertLess(self.play(guard.HOUR), 20)
        self.assert_back('dota', 'refused chat messages')
        self.assertIsNone(self.play(guard.HOUR))

    def test_monitor_that_is_down_puts_the_newer_service_back_once(self):
        self.release_rust('dota')
        self.play(guard.HOUR)
        self.release_rust('steam')
        self.play(guard.MINUTE)
        self.host.down = {'dota to steam socket': self.host.time - guard.HOUR, 'Match database': self.host.time}
        self.assertIsNone(self.play(guard.HOUR))
        report = lambda: self.host.down.update({'dota to steam socket': self.host.time})
        self.assertLess(self.play(guard.HOUR, report), 20)
        self.assert_back('steam', 'dota to steam socket')
        # Kuma needs a moment to see that it works again.
        self.assertIsNone(self.play(3 * guard.MINUTE, report))
        self.host.down = {}
        self.assertIsNone(self.play(guard.HOUR))

    def test_disabled_streamers_put_twitch_events_back(self):
        self.release_rust('twitch-events')
        self.play(guard.MINUTE)
        self.host.logs['twitch-events'] += ['[t] info: twitch-events Disabling user {}'] * 8
        self.assertLess(self.play(guard.HOUR), 20)
        self.assert_back('twitch-events', '8 disabled streamers')

    def test_missing_signs_of_life_put_node_back(self):
        self.release_rust('twitch-events')
        self.play(guard.MINUTE)
        silence = lambda: self.host.logs.update({'twitch-events': [], 'twitch-chat': []})
        self.assertAlmostEqual(self.play(guard.HOUR, silence), 11 * guard.MINUTE, delta=5 * guard.MINUTE)
        self.assert_back('twitch-events', 'subscription check')

    def test_missing_matches_predictions_and_results(self):
        for change, reason in [({'matches': 5}, 'only 5 new matches'),
                               ({'predictions': 0}, 'only 0 new predictions'),
                               ({'oldWithResult': 20}, 'only 20 of 200 matches')]:
            with self.subTest(reason=reason):
                self.setUp()
                self.release_rust()
                self.play(guard.HOUR)
                self.host.found.update(change)
                self.assertLess(self.play(guard.HOUR), 80)
                self.assert_back('dota', reason)

    def test_few_matches_at_night_prove_nothing(self):
        self.release_rust()
        self.host.found.update(matches=0, usualMatches=11, predictions=0, usualPredictions=3)
        self.assertIsNone(self.play(guard.HOUR))

    def test_database_that_does_not_answer_is_ignored(self):
        self.release_rust()
        self.host.found = None
        self.assertIsNone(self.play(guard.HOUR))

    def test_without_a_known_node_version_it_only_calls_for_help(self):
        host = FakeHost()
        host.release('dota', RUST['dota'])
        self.host, self.guard = host, Guard(host)
        self.play(guard.MINUTE)
        host.answers['dota'] = None
        self.assertIsNone(self.play(guard.HOUR))
        self.assertEqual(sum('please look now' in text for text in host.told), 1)

    def test_new_node_version_must_work_for_a_while_before_it_is_kept(self):
        newer = NODE['dota'].replace('a' * 64, 'c' * 64)
        self.host.release('dota', newer)
        self.play(5 * guard.MINUTE)
        self.assertEqual(self.host.held['dota'], NODE['dota'])
        self.play(10 * guard.MINUTE)
        self.assertEqual(self.host.held['dota'], newer)

    def test_failed_change_is_tried_again_and_reported(self):
        self.release_rust()
        self.play(guard.MINUTE)
        self.host.start_error = GuardError('Docker Compose ended with 1')
        self.host.answers['dota'] = None
        self.assertIsNone(self.play(3 * guard.MINUTE))
        self.assertEqual(sum('FAILED' in text for text in self.host.told), 1)
        self.host.start_error, self.host.answers['dota'] = None, None
        self.host.broken_images, self.host.answers['dota'] = {RUST['dota']}, ''
        self.assertLess(self.play(guard.HOUR), 75)
        self.assertEqual(self.host.running['dota']['image'], NODE['dota'])

    def test_coolify_that_does_not_confirm_is_reported(self):
        self.release_rust()
        self.play(guard.MINUTE)
        self.host.pin_error = GuardError('x')
        self.host.broken_images.add(RUST['dota'])
        self.play(guard.HOUR)
        self.assertIn('Coolify still has the Rust version set', self.host.told[-1])

    def test_restart_of_the_guard_is_not_taken_for_silence_of_the_services(self):
        self.release_rust(*APPS)
        self.play(2 * guard.HOUR)
        self.guard = Guard(self.host, json.loads(json.dumps(self.guard.services)))
        self.assertIsNone(self.play(guard.HOUR))
        silence = lambda: self.host.logs.update({'twitch-events': []})
        self.assertAlmostEqual(self.play(guard.HOUR, silence), 12 * guard.MINUTE, delta=5 * guard.MINUTE)

    def test_state_survives_a_restart_of_the_guard(self):
        self.release_rust()
        self.play(guard.MINUTE)
        self.guard = Guard(self.host, json.loads(json.dumps(self.guard.services)))
        self.host.broken_images.add(RUST['dota'])
        self.assertLess(self.play(guard.HOUR), 50)
        self.assert_back('dota', 'not answered')


class FileTests(unittest.TestCase):
    def test_only_the_image_changes_in_the_compose_file(self):
        compose = "services:\n    x:\n        image: 'old'\n        container_name: x\n"
        self.assertEqual(with_image(compose, 'new'), compose.replace('old', 'new'))
        for bad in ['services: {}\n', compose + compose]:
            with self.assertRaises(GuardError):
                with_image(bad, 'new')

    def test_only_own_images_become_a_coolify_tag(self):
        self.assertEqual(tag_of(NODE['dota']), 'sha256-' + 'a' * 64)
        for bad in ['ghcr.io/dotabod/dota:master', "x'; exit", 'ghcr.io/other/dota@sha256:' + 'a' * 64]:
            with self.assertRaises(GuardError):
                tag_of(bad)


if __name__ == '__main__':
    unittest.main()
