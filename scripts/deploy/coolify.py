"""Publish release metadata and deploy verified images using the Coolify API."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request

APPS = {
    'dota': 'i8gccg8',
    'steam': 'wsgwk8s',
    'twitch-chat': 'zwgkg48',
    'twitch-events': 'zwg4g4c',
    'vision': 'jw4o88gkk8ogkccowk4s84ck',
}
# Coolify builds these apps from this repository's directory instead of pulling a CI image.
SOURCE_APPS = {'vision': '/packages/clip-processor-py'}
# Which version of each service master releases.
RUNTIMES_FILE = 'scripts/deploy/runtimes.json'
RUNTIMES = ['node', 'rust']


class ReleaseError(Exception):
    pass


def emit(value):
    print(json.dumps(value), flush=True)


def request_json(url, token, method='GET', data=None):
    request = urllib.request.Request(
        url,
        method=method,
        data=json.dumps(data).encode() if data is not None else None,
        headers={
            'Authorization': 'Bearer ' + token,
            'Content-Type': 'application/json',
            'Accept': 'application/json',
            'User-Agent': 'dotabod-release/1.0',
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return json.load(response)
    except urllib.error.HTTPError as error:
        # Never emit response bodies, environment values, or application logs.
        raise ReleaseError('Deployment API returned HTTP ' + str(error.code)) from None
    except (urllib.error.URLError, TimeoutError, json.JSONDecodeError):
        raise ReleaseError('Deployment API was unreachable or returned invalid JSON') from None


def read_runtimes(text):
    runtimes = json.loads(text)
    if (not isinstance(runtimes, dict) or set(runtimes) != set(APPS) - set(SOURCE_APPS)
            or any(runtime not in RUNTIMES for runtime in runtimes.values())):
        raise ReleaseError(RUNTIMES_FILE + ' must set every image service to node or rust')
    return runtimes


def select_services(changed, runtimes, previous):
    """Services whose released version changed, or that change from one version to the other."""
    def is_selected(service):
        if service in SOURCE_APPS:
            return service in changed
        runtime = runtimes[service]
        paths = service if runtime == 'node' else service + '-' + runtime
        return paths in changed or runtime != previous.get(service, 'node')
    return [service for service in APPS if is_selected(service)]


def previous_runtimes(before):
    # The first push of a branch has no commit before it.
    revision = before if re.fullmatch('(?!0{40})[0-9a-f]{40}', before or '') else 'origin/master'
    shown = subprocess.run(['git', 'show', revision + ':' + RUNTIMES_FILE], capture_output=True, text=True)
    # Without the file, every service was still the Node version.
    return read_runtimes(shown.stdout) if shown.returncode == 0 else {}


def validate_manifest(manifest, service, revision):
    if service not in APPS or re.fullmatch('[0-9a-f]{40}', revision or '') is None:
        raise ReleaseError('A known service and full commit SHA are required')
    if not isinstance(manifest, dict) or manifest.get('service') != service or manifest.get('revision') != revision:
        raise ReleaseError('The release manifest does not match the requested service and revision')
    if manifest.get('image') != 'ghcr.io/dotabod/' + service:
        raise ReleaseError('Unexpected image repository in release manifest')
    # Manifests from before the Rust versions do not name one.
    if manifest.get('runtime', 'node') not in RUNTIMES:
        raise ReleaseError('Unknown runtime in release manifest')
    digest = manifest.get('digest', '')
    if not isinstance(digest, str) or re.fullmatch('sha256:[0-9a-f]{64}', digest) is None:
        raise ReleaseError('A published image digest is required')
    return 'sha256-' + digest.split(':', 1)[1]


def inspect_app(api, service):
    app = api('/applications/' + APPS[service])
    if service in SOURCE_APPS:
        # Compose deployments build first, then stop the old containers before starting new ones.
        if (app.get('uuid') != APPS[service] or app.get('build_pack') != 'dockercompose'
                or app.get('git_repository') != 'dotabod/backend' or app.get('git_branch') != 'master'
                or app.get('base_directory') != SOURCE_APPS[service]):
            raise ReleaseError('The application does not build the requested service from master')
        return app
    if app.get('uuid') != APPS[service] or app.get('build_pack') != 'dockerimage':
        raise ReleaseError('Unexpected Coolify application or build pack')
    if app.get('docker_registry_image_name') != 'ghcr.io/dotabod/' + service:
        raise ReleaseError('The application image does not match the requested service')
    if (app.get('settings') or {}).get('is_consistent_container_name_enabled') is not True:
        raise ReleaseError('Hard cutover is not configured; overlapping replicas are forbidden')
    return app


def deploy(api, service, manifest, revision, wait=time.sleep):
    if service in SOURCE_APPS:
        if re.fullmatch('[0-9a-f]{40}', revision or '') is None:
            raise ReleaseError('A full commit SHA is required')
        # Coolify builds this app itself, so pin the commit that passed CI rather than an image digest.
        field, pin, previous_key, release = 'git_commit_sha', revision, 'previous_commit', {}
    else:
        field, pin, previous_key = 'docker_registry_image_tag', validate_manifest(manifest, service, revision), 'previous_tag'
        release = {'digest': manifest['digest'], 'runtime': manifest.get('runtime', 'node')}
    app = inspect_app(api, service)
    release[previous_key] = app.get(field) or ''
    emit({'service': service, 'revision': revision, **release})
    path = '/applications/' + APPS[service]
    api(path, 'PATCH', {field: pin})
    if inspect_app(api, service).get(field) != pin:
        raise ReleaseError('Coolify did not confirm the pinned release')
    # Do not retry this mutation: a lost response might already have queued a deployment.
    response = api('/deploy?uuid=' + APPS[service] + '&force=false', 'POST')
    deployments = response.get('deployments') or []
    if len(deployments) != 1 or deployments[0].get('resource_uuid') != APPS[service]:
        raise ReleaseError('Coolify did not return exactly the requested deployment')
    deployment_id = deployments[0].get('deployment_uuid')
    if not isinstance(deployment_id, str) or re.fullmatch('[A-Za-z0-9-]+', deployment_id) is None:
        raise ReleaseError('Coolify returned an invalid deployment identifier')
    previous_status = None
    for _ in range(120):
        deployment = api('/deployments/' + deployment_id)
        status = deployment.get('status')
        if status != previous_status:
            emit({'service': service, 'deployment_uuid': deployment_id, 'status': status})
            previous_status = status
        if status == 'finished':
            break
        if status not in ['queued', 'in_progress', 'pending']:
            raise ReleaseError('Coolify deployment failed or returned an unknown status')
        wait(5)
    else:
        raise ReleaseError('Timed out waiting for the Coolify deployment')
    if service in SOURCE_APPS and deployment.get('commit') != revision:
        raise ReleaseError('Coolify built a different commit than the release')
    # Docker allows 120s of startup grace, and Coolify's sentinel force-refresh
    # interval defaults to 300s (plus up to 60s push interval), so allow 7m (84 * 5s)
    # before timing out rather than queueing another deployment.
    previous_health = None
    for _ in range(84):
        app = inspect_app(api, service)
        if app.get(field) != pin:
            raise ReleaseError('The configured release changed during deployment')
        if app.get('status') != previous_health:
            emit({'service': service, 'deployment_uuid': deployment_id, 'application_status': app.get('status')})
            previous_health = app.get('status')
        if app.get('status') == 'running:healthy':
            result = {'service': service, 'deployment_uuid': deployment_id, 'revision': revision, **release, 'status': app['status']}
            emit(result)
            return result
        wait(5)
    raise ReleaseError(
        'The deployed application did not become healthy (last status: ' + str(previous_health or 'unknown') + ')'
    )


def prepare(github, mode, services, revision, run_id, selected_service, manual_run_id, automatic):
    if selected_service not in ['all', *APPS]:
        raise ReleaseError('Unknown service')
    if mode == 'inspect':
        return {'services': list(APPS) if selected_service == 'all' else [selected_service], 'revision': '', 'run_id': ''}
    if mode != 'deploy':
        raise ReleaseError('Unknown release mode')
    if automatic:
        if (not isinstance(services, list) or any(service not in APPS for service in services)
                or len(services) != len(set(services))):
            raise ReleaseError('Unknown service in build output')
        if re.fullmatch('[0-9a-f]{40}', revision or '') is None:
            raise ReleaseError('Invalid release revision')
        if github('/git/ref/heads/master')['object']['sha'] != revision:
            return {'services': [], 'revision': revision, 'run_id': run_id}
    else:
        if re.fullmatch('[0-9]+', manual_run_id or '') is None:
            raise ReleaseError('Select a successful master CI run to redeploy or roll back')
        run = github('/actions/runs/' + manual_run_id)
        if (run.get('path') != '.github/workflows/ci.yml' or run.get('event') != 'push'
                or run.get('head_branch') != 'master' or run.get('conclusion') != 'success'):
            raise ReleaseError('Manual releases require a successful master CI run')
        revision, run_id = run['head_sha'], manual_run_id
        comparison = github('/compare/' + revision + '...master')
        if comparison.get('status') not in ['ahead', 'identical']:
            raise ReleaseError('The requested revision is not an ancestor of master')
        artifacts = github('/actions/runs/' + run_id + '/artifacts?per_page=100')['artifacts']
        services = [service for service in APPS if any(
            artifact['name'] == 'coolify-image-' + service and not artifact.get('expired')
            for artifact in artifacts
        ) and selected_service in ['all', service]]
        if selected_service in SOURCE_APPS:
            # Coolify rebuilds this app from the run's commit, so it has no image manifest to retain.
            services = [selected_service]
        if not services:
            raise ReleaseError('No retained release manifest exists for the selected service')
    if re.fullmatch('[0-9a-f]{40}', revision or '') is None:
        raise ReleaseError('Invalid release revision')
    return {'services': services, 'revision': revision, 'run_id': run_id}


def main():
    command = sys.argv[1]
    if command == 'select':
        runtimes = read_runtimes(Path(RUNTIMES_FILE).read_text())
        if os.environ['EVERY_SERVICE'] == 'true':
            services = list(runtimes)
        else:
            services = select_services(json.loads(os.environ['CHANGED']), runtimes,
                                       previous_runtimes(os.environ['BEFORE']))
        # Coolify builds Vision from the released commit, so it has no image to publish.
        images = [service for service in services if service not in SOURCE_APPS]
        with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
            for key, value in {'services': services, 'images': images, 'runtimes': runtimes}.items():
                output.write(key + '=' + json.dumps(value) + '\n')
        return
    if command == 'manifest':
        service = os.environ['RELEASE_SERVICE']
        metadata = json.loads(os.environ['BAKE_METADATA'])
        manifest = {'service': service, 'image': 'ghcr.io/dotabod/' + service,
                    'revision': os.environ['GITHUB_SHA'], 'digest': metadata[service]['containerimage.digest'],
                    'runtime': os.environ['RELEASE_RUNTIME']}
        validate_manifest(manifest, service, manifest['revision'])
        Path('release').mkdir(exist_ok=True)
        Path('release/' + service + '.json').write_text(json.dumps(manifest) + '\n')
        return
    repository = os.environ['GITHUB_REPOSITORY']
    github = lambda path: request_json('https://api.github.com/repos/' + repository + path, os.environ['GH_TOKEN'])
    if command == 'prepare':
        if os.environ['GITHUB_REF'] != 'refs/heads/master' and os.environ['DEPLOY_MODE'] != 'inspect':
            raise ReleaseError('Production releases must use the workflow on master')
        result = prepare(github, os.environ['DEPLOY_MODE'], json.loads(os.environ['RELEASE_SERVICES']),
                         os.environ['RELEASE_REVISION'], os.environ['RELEASE_RUN_ID'],
                         os.environ['SELECTED_SERVICE'], os.environ['MANUAL_RUN_ID'],
                         os.environ['RELEASE_RUN_ID'] != '')
        with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
            for key, value in result.items():
                output.write(key + '=' + (json.dumps(value) if isinstance(value, list) else str(value)) + '\n')
        return
    service = os.environ['RELEASE_SERVICE']
    host, key = os.environ.get('COOLIFY_HOST', '').rstrip('/'), os.environ.get('COOLIFY_API_KEY', '')
    if not host or not key:
        raise ReleaseError('COOLIFY_HOST and COOLIFY_API_KEY must be configured in the prod environment')
    if not host.startswith(('https://', 'http://')):
        host = 'https://' + host
    base = host.removesuffix('/api/v1') + '/api/v1'
    api = lambda path, method='GET', data=None: request_json(base + path, key, method, data)
    if os.environ['DEPLOY_MODE'] == 'inspect':
        app = inspect_app(api, service)
        pin = {'commit': app.get('git_commit_sha')} if service in SOURCE_APPS else {'image_tag': app.get('docker_registry_image_tag')}
        emit({'service': service, 'status': app.get('status'), **pin, 'hard_cutover': True})
        return
    revision = os.environ['RELEASE_REVISION']
    if os.environ['AUTOMATIC_RELEASE'] == 'true' and github('/git/ref/heads/master')['object']['sha'] != revision:
        emit({'service': service, 'skipped': 'Master advanced before deployment'})
        return
    manifest = None if service in SOURCE_APPS else json.loads(Path('release/' + service + '.json').read_text())
    result = deploy(api, service, manifest, revision)
    with open(os.environ['GITHUB_STEP_SUMMARY'], 'a') as summary:
        summary.write('### ' + service + '\n\n' + '\n'.join('- ' + key + ': `' + value + '`' for key, value in result.items()) + '\n')


if __name__ == '__main__':
    try:
        main()
    except (ReleaseError, KeyError, ValueError) as error:
        print('Release failed: ' + str(error), file=sys.stderr)
        sys.exit(1)
