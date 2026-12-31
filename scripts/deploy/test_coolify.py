import json
import unittest
from pathlib import Path
from unittest.mock import patch

from coolify import (APPS, ReleaseError, deploy, inspect_app, prepare, previous_runtimes, read_runtimes,
                     select_services, validate_manifest)

REVISION = 'a' * 40
DIGEST = 'sha256:' + 'b' * 64
TAG = 'sha256-' + 'b' * 64


def manifest(**overrides):
    return {'service': 'dota', 'revision': REVISION, 'image': 'ghcr.io/dotabod/dota',
            'digest': DIGEST, **overrides}


class CoolifyFake:
    def __init__(self, statuses=None, **overrides):
        self.app = {'uuid': APPS['dota'], 'build_pack': 'dockerimage',
                    'docker_registry_image_name': 'ghcr.io/dotabod/dota',
                    'docker_registry_image_tag': 'old-image', 'status': 'running:healthy',
                    'settings': {'is_consistent_container_name_enabled': True}, **overrides}
        self.statuses = list(statuses or ['queued', 'in_progress', 'finished'])
        self.calls = []
        self.confirm_pin = True
        self.resource_uuid = APPS['dota']
        self.deployment_finished = False
        self.health_states = []
        self.built_commit = 'HEAD'

    def __call__(self, path, method='GET', data=None):
        self.calls.append((method, path, data))
        if method == 'PATCH':
            if self.confirm_pin:
                self.app.update(data)
            return {'uuid': self.app['uuid']}
        if method == 'POST':
            return {'deployments': [{'resource_uuid': self.resource_uuid, 'deployment_uuid': 'deploy-1'}]}
        if path.startswith('/deployments/'):
            status = self.statuses[0]
            if len(self.statuses) > 1:
                self.statuses.pop(0)
            self.deployment_finished = status == 'finished'
            return {'status': status, 'commit': self.built_commit}
        if self.deployment_finished and self.health_states:
            return {**self.app, 'status': self.health_states.pop(0)}
        return self.app.copy()

    def mutations(self):
        return [call for call in self.calls if call[0] != 'GET']


class VisionFake(CoolifyFake):
    """A Compose app that Coolify builds from the commit it is pinned to."""

    def __init__(self, **overrides):
        super().__init__(**{'uuid': APPS['vision'], 'build_pack': 'dockercompose',
                            'git_repository': 'dotabod/backend', 'git_branch': 'master',
                            'base_directory': '/packages/clip-processor-py', 'git_commit_sha': 'HEAD',
                            'docker_registry_image_name': None, 'docker_registry_image_tag': None,
                            'settings': {'is_consistent_container_name_enabled': False}, **overrides})
        self.resource_uuid = APPS['vision']
        self.built_commit = REVISION


class CoolifyReleaseTests(unittest.TestCase):
    def setUp(self):
        self.output = patch('coolify.emit').start()
        self.addCleanup(patch.stopall)

    def test_release_pins_digest_and_waits_for_healthy_completion(self):
        api = CoolifyFake()
        waits = []
        result = deploy(api, 'dota', manifest(), REVISION, wait=waits.append)
        self.assertEqual(api.mutations(), [
            ('PATCH', '/applications/i8gccg8', {'docker_registry_image_tag': TAG}),
            ('POST', '/deploy?uuid=i8gccg8&force=false', None),
        ])
        self.assertEqual(result['digest'], DIGEST)
        self.assertEqual(result['previous_tag'], 'old-image')
        self.assertEqual(result['status'], 'running:healthy')
        self.assertEqual(waits, [5, 5])

    def test_invalid_release_manifests_never_reach_the_application(self):
        for bad in [manifest(service='steam'), manifest(revision='c' * 40),
                    manifest(image='ghcr.io/other/dota'), manifest(digest=None),
                    manifest(digest='sha256:short'), []]:
            with self.subTest(manifest=bad):
                api = CoolifyFake()
                with self.assertRaises(ReleaseError):
                    deploy(api, 'dota', bad, REVISION)
                self.assertEqual(api.calls, [])

    def test_unsafe_application_configuration_never_mutates_production(self):
        for override in [
            {'settings': {'is_consistent_container_name_enabled': False}},
            {'settings': {}}, {'uuid': 'different-app'}, {'build_pack': 'dockercompose'},
            {'docker_registry_image_name': 'ghcr.io/dotabod/steam'},
        ]:
            with self.subTest(override=override):
                api = CoolifyFake(**override)
                with self.assertRaises(ReleaseError):
                    deploy(api, 'dota', manifest(), REVISION)
                self.assertEqual(api.mutations(), [])

    def test_inspection_is_read_only(self):
        api = CoolifyFake()
        self.assertEqual(inspect_app(api, 'dota')['status'], 'running:healthy')
        self.assertEqual(api.mutations(), [])

    def test_pin_must_be_confirmed_before_queuing_deployment(self):
        api = CoolifyFake()
        api.confirm_pin = False
        with self.assertRaisesRegex(ReleaseError, 'confirm'):
            deploy(api, 'dota', manifest(), REVISION)
        self.assertEqual([call[0] for call in api.mutations()], ['PATCH'])

    def test_failure_cancel_and_unknown_status_do_not_report_success(self):
        for status in ['failed', 'cancelled', 'canceled', 'unknown']:
            with self.subTest(status=status):
                api = CoolifyFake(statuses=[status])
                with self.assertRaises(ReleaseError):
                    deploy(api, 'dota', manifest(), REVISION, wait=lambda _: None)
                self.assertEqual(len([c for c in api.calls if c[0] == 'POST']), 1)

    def test_deployment_timeout_is_bounded_and_does_not_requeue(self):
        api = CoolifyFake(statuses=['in_progress'])
        waits = []
        with self.assertRaisesRegex(ReleaseError, 'Timed out'):
            deploy(api, 'dota', manifest(), REVISION, wait=waits.append)
        self.assertEqual(len(waits), 120)
        self.assertEqual(len([c for c in api.calls if c[0] == 'POST']), 1)

    def test_waits_through_docker_startup_grace_without_redeploying(self):
        api = CoolifyFake(statuses=['finished'])
        api.health_states = ['running:starting'] * 30 + ['running:healthy']
        waits = []

        result = deploy(api, 'dota', manifest(), REVISION, wait=waits.append)

        self.assertEqual(result['status'], 'running:healthy')
        self.assertEqual(waits, [5] * 30)
        self.assertEqual(len([call for call in api.calls if call[0] == 'POST']), 1)

    def test_health_timeout_remains_bounded_without_redeploying(self):
        api = CoolifyFake(statuses=['finished'], status='running:unhealthy')
        waits = []

        with self.assertRaisesRegex(ReleaseError, 'healthy.*running:unhealthy'):
            deploy(api, 'dota', manifest(), REVISION, wait=waits.append)

        self.assertEqual(waits, [5] * 84)
        self.assertEqual(len([call for call in api.calls if call[0] == 'POST']), 1)

    def test_different_returned_resource_is_a_release_failure(self):
        api = CoolifyFake()
        api.resource_uuid = 'another-app'
        with self.assertRaisesRegex(ReleaseError, 'exactly'):
            deploy(api, 'dota', manifest(), REVISION)

    def test_vision_release_pins_the_tested_commit_and_waits_for_healthy_completion(self):
        api = VisionFake()
        result = deploy(api, 'vision', None, REVISION, wait=lambda _: None)
        self.assertEqual(api.mutations(), [
            ('PATCH', '/applications/jw4o88gkk8ogkccowk4s84ck', {'git_commit_sha': REVISION}),
            ('POST', '/deploy?uuid=jw4o88gkk8ogkccowk4s84ck&force=false', None),
        ])
        self.assertEqual(result['previous_commit'], 'HEAD')
        self.assertEqual(result['status'], 'running:healthy')
        self.assertNotIn('digest', result)

    def test_vision_build_of_another_commit_is_a_release_failure(self):
        api = VisionFake()
        api.built_commit = 'c' * 40
        with self.assertRaisesRegex(ReleaseError, 'different commit'):
            deploy(api, 'vision', None, REVISION, wait=lambda _: None)

    def test_vision_must_build_master_from_its_own_directory(self):
        for override in [{'uuid': 'different-app'}, {'build_pack': 'dockerimage'},
                         {'git_repository': 'someone/fork'}, {'git_branch': 'feature'},
                         {'base_directory': '/packages/dota'}]:
            with self.subTest(override=override):
                api = VisionFake(**override)
                with self.assertRaises(ReleaseError):
                    deploy(api, 'vision', None, REVISION)
                self.assertEqual(api.mutations(), [])

    def test_vision_release_requires_a_full_commit(self):
        for revision in ['', 'HEAD', 'a' * 7]:
            with self.subTest(revision=revision):
                api = VisionFake()
                with self.assertRaises(ReleaseError):
                    deploy(api, 'vision', None, revision)
                self.assertEqual(api.calls, [])


class RuntimeTests(unittest.TestCase):
    node = {'dota': 'node', 'steam': 'node', 'twitch-chat': 'node', 'twitch-events': 'node'}

    def test_repository_file_is_valid(self):
        read_runtimes((Path(__file__).parent / 'runtimes.json').read_text())

    def test_incomplete_or_unknown_runtimes_are_rejected(self):
        for bad in [{}, [], {**self.node, 'dota': 'blood'}, {**self.node, 'vision': 'rust'}]:
            with self.subTest(runtimes=bad), self.assertRaises(ReleaseError):
                read_runtimes(json.dumps(bad))

    def test_only_changes_of_the_released_version_select_a_service(self):
        rust = {**self.node, 'dota': 'rust'}
        for changed, runtimes, previous, expected in [
            (['dota-rust', 'steam-rust'], self.node, self.node, []),
            (['dota', 'vision'], self.node, self.node, ['dota', 'vision']),
            (['dota'], rust, rust, []),
            (['dota-rust'], rust, rust, ['dota']),
        ]:
            with self.subTest(changed=changed, runtimes=runtimes):
                self.assertEqual(select_services(changed, runtimes, previous), expected)

    def test_changing_the_version_releases_the_service_in_both_directions(self):
        rust = {**self.node, 'steam': 'rust'}
        self.assertEqual(select_services([], rust, {}), ['steam'])
        self.assertEqual(select_services([], rust, self.node), ['steam'])
        self.assertEqual(select_services([], self.node, rust), ['steam'])

    def test_first_push_of_a_branch_is_compared_with_master(self):
        with patch('coolify.subprocess.run') as run:
            run.return_value.returncode = 1
            for before in ['', '0' * 40, None]:
                self.assertEqual(previous_runtimes(before), {})
                self.assertIn('origin/master:', run.call_args.args[0][2])
            previous_runtimes(REVISION)
            self.assertIn(REVISION + ':', run.call_args.args[0][2])

    def test_release_records_the_version(self):
        with patch('coolify.emit'):
            old = deploy(CoolifyFake(), 'dota', manifest(), REVISION, wait=lambda _: None)
            new = deploy(CoolifyFake(), 'dota', manifest(runtime='rust'), REVISION, wait=lambda _: None)
        self.assertEqual((old['runtime'], new['runtime']), ('node', 'rust'))
        with self.assertRaises(ReleaseError):
            validate_manifest(manifest(runtime='blood'), 'dota', REVISION)


class ReleaseSelectionTests(unittest.TestCase):
    def setUp(self):
        self.run = {'path': '.github/workflows/ci.yml', 'event': 'push', 'head_branch': 'master',
                    'conclusion': 'success', 'head_sha': REVISION}
        self.comparison = 'ahead'
        self.artifacts = [
            {'name': 'coolify-image-dota', 'expired': False},
            {'name': 'coolify-image-steam', 'expired': True},
            {'name': 'unrelated-artifact', 'expired': False},
        ]

    def github(self, path):
        if path == '/git/ref/heads/master':
            return {'object': {'sha': REVISION}}
        if path.startswith('/compare/'):
            return {'status': self.comparison}
        if path.endswith('/artifacts?per_page=100'):
            return {'artifacts': self.artifacts}
        return self.run

    def select(self, **overrides):
        args = {'mode': 'deploy', 'services': [], 'revision': '', 'run_id': '',
                'selected_service': 'all', 'manual_run_id': '123', 'automatic': False, **overrides}
        return prepare(self.github, **args)

    def test_automatic_release_uses_only_changed_services(self):
        result = self.select(automatic=True, services=['dota'], revision=REVISION, run_id='123')
        self.assertEqual(result, {'services': ['dota'], 'revision': REVISION, 'run_id': '123'})

    def test_outdated_automatic_release_is_skipped(self):
        result = self.select(automatic=True, services=['dota'], revision='c' * 40, run_id='123')
        self.assertEqual(result['services'], [])

    def test_unknown_or_duplicate_services_are_rejected(self):
        for services in [['other'], ['dota', 'dota']]:
            with self.assertRaises(ReleaseError):
                self.select(automatic=True, services=services, revision=REVISION)

    def test_inspect_does_not_require_a_previous_release(self):
        self.assertEqual(self.select(mode='inspect', selected_service='steam', manual_run_id='')['services'], ['steam'])

    def test_manual_release_downloads_only_retained_known_manifests(self):
        self.assertEqual(self.select()['services'], ['dota'])

    def test_manual_release_requires_successful_master_push_ci(self):
        for field, value in [('path', '.github/workflows/builder.yml'), ('event', 'pull_request'),
                             ('head_branch', 'feature'), ('conclusion', 'failure')]:
            with self.subTest(field=field):
                saved = self.run[field]
                self.run[field] = value
                with self.assertRaises(ReleaseError):
                    self.select()
                self.run[field] = saved

    def test_manual_release_requires_master_ancestry(self):
        self.comparison = 'diverged'
        with self.assertRaises(ReleaseError):
            self.select()

    def test_expired_or_missing_selected_image_is_rejected(self):
        with self.assertRaises(ReleaseError):
            self.select(selected_service='steam')

    def test_manual_release_requires_explicit_run(self):
        with self.assertRaises(ReleaseError):
            self.select(manual_run_id='')

    def test_automatic_release_includes_changed_vision_source(self):
        result = self.select(automatic=True, services=['dota', 'vision'], revision=REVISION, run_id='123')
        self.assertEqual(result['services'], ['dota', 'vision'])

    def test_manual_vision_release_uses_the_run_commit_without_an_image_manifest(self):
        self.assertEqual(self.select(selected_service='vision'),
                         {'services': ['vision'], 'revision': REVISION, 'run_id': '123'})

    def test_manual_vision_release_still_requires_successful_master_ci(self):
        self.run['conclusion'] = 'failure'
        with self.assertRaises(ReleaseError):
            self.select(selected_service='vision')
