---
name: dotabod-coolify-deploy
description: Deploy, inspect, verify, retry, or roll back Dotabod backend services on Coolify through GitHub Actions. Use for backend releases and CI/CD deployment failures; frontend production uses Cloudflare and is outside this skill.
---

# Dotabod backend deployment

The executable source of truth is `.github/workflows/ci.yml`,
`.github/workflows/builder.yml`, `.github/workflows/deploy.yml`, and
`scripts/deploy/coolify.py`. Prefer those workflows over temporary CI replacements,
SSH, or local builds. Follow the user's existing authorization; do not ask again
for an already-authorized release.

## Automatic release

A push to master runs quality checks, tests, and all package builds first. CI then
calls the image builder for changed services. Each published image gets a
`coolify-image-<service>` artifact containing its full commit SHA, repository, and
image digest. Only those services are deployed, using the digest rather than a
mutable branch tag. Feature branch builds never deploy to production.

Vision (`packages/clip-processor-py`, Coolify app `vision-on-oracle`) is released
by the same pipeline when files under that directory change. Coolify builds it
from source as a Compose app with its own Postgres, so it has no GHCR image or
manifest artifact. The release pins the app's `git_commit_sha` to the CI-tested
master commit and requires the Coolify deployment to report that same commit.
Keep Coolify's own auto-deploy off for this app so that releases go through CI
only. A redeploy from the Coolify UI rebuilds the pinned commit, not master's
HEAD.

CI and release concurrency must never cancel a running master cutover. Old queued
automatic releases skip deployment if master has advanced. A manual rollback
deliberately permits an older successful master release.

## Verify the release trigger

Confirm `origin` points to `dotabod/backend`. With GitHub Actions access, dispatch
`ci.yml` on the pushed feature branch and verify the tested SHA, quality, tests and
full build. Use a PR to master and wait for its required checks on the current
head. A passing manual run has a different event context. A direct push after
one such run produced a branch protection bypass warning. Avoid direct pushes.

After merge, use the merge commit reported by the forge. If the merge response
still shows an open PR, refresh the PR and verify the remote branch before acting
again. For a squash merge, the release SHA differs from the feature head.

```sh
git fetch origin master
git merge-base --is-ancestor "$merge_sha" origin/master
gh run list --repo dotabod/backend --workflow ci.yml --branch master \
  --event push --commit "$merge_sha" --json databaseId,headSha,status,conclusion,url
gh run watch "$run_id" --repo dotabod/backend --exit-status
```

Set `merge_sha` to the full merge SHA and `run_id` to the matching `databaseId`.
Allow for indexing delay if the list is empty. If no push run appears, check
newer master runs and inspect the affected app below. A verified incident left
the previous digest running and healthy after a merge. The missing trigger's
cause was undetermined. Dispatching `ci.yml` on master cannot publish or deploy
because both jobs require a push. An empty commit can select zero services.

Recovery worked when a tested follow-up changed a file under the affected
service and triggered a new master push. For an authorized follow-up, use the
ordinary PR route with a real fix or regression test. Confirm the release
contains the original change and the service appears in the builder selection.
If there is no appropriate change or verified release artifact, report the
missing release. Do not promote a feature image or relax the provenance checks.

Do not report production deployed based only on GHCR publication or a successful
HTTP response from the deployment trigger. Require the returned deployment UUID
to reach `finished`, the app's configured digest to match, and Coolify to report
`running:healthy`. Job summaries record the revision, digest, deployment UUID,
previous image setting, and final status. Coolify's status is a platform signal;
when an app has no configured health check, it does not prove every user journey.

After deployment finishes, allow up to seven minutes (84 checks at five-second
intervals in `scripts/deploy/coolify.py`) for Docker/Coolify to report
healthy. The images have a 120-second Docker startup grace period, and the
platform's status refresh can lag. A release that finished but timed out during
health observation may already be healthy: run the read-only inspection before
queueing another deployment. Do not treat `finished` alone as proof of health.

With authorized Docker access, confirm a single running container per app, the
expected revision, startup time, restart count and application traffic. For
Dota, use the [production checks in AGENTS.md](../../../AGENTS.md#dota-cpu-and-memory-investigations).
An old container can return HTTP 200 throughout a missed deployment.

`gh api` can refuse a job's log because of terminal escape codes. Read it with
`gh run view <run-id> --repo dotabod/backend --job <job-id> --log`.

### Check health without SSH

Where the `executor` CLI is signed in with New Relic, this reads the state of all five
services, the logged errors of the four Node or Rust ones, and how many matches started
and ended. It changes nothing and needs no SSH. Run it before merging, and after the
release with the merge commit, so that a missed release shows:

```sh
python3 -I .agents/skills/dotabod-coolify-deploy/scripts/release_health.py \
  --minutes 60 --revision "$merge_sha"
```

Exit code 0 means healthy, 1 means `problems` lists something and 2 means no usable
answer, which is not a clean result. After a release, `--minutes` should reach back only
to the restart, or older errors count too. Only changed services get the new revision, so
leave `--revision` out when the release covered some of them. Vision's logs are not in New
Relic, and the script does not test the public address. It does not say who is in a match.

### Check for logged errors

A cutover removes the old container and its logs, so summarize the errors before
merging as well as after the release. The helper reads one service's logs from stdin,
changes nothing, and groups messages by count with first and last times. It drops log
details and masks IDs, because user IDs are also tokens.

```sh
for app in i8gccg8 wsgwk8s zwgkg48 zwg4g4c; do
  echo "== $app"
  sudo -n docker logs --since 24h "$app" 2>&1 |
    python3 -I .agents/skills/dotabod-coolify-deploy/scripts/log_errors.py
done
```

Exit code 0 means no errors, 1 means errors were found and 2 means no log lines were
recognized, which is not a clean result. For Vision, use the running container whose
name starts with `clip-processor-api-`. From another machine, pipe the output of
`ssh oracle 'sudo -n docker logs ...'` into the local script.

Compare `last` with the container's start time. Services restart one after another, so
a connection warning in the first minute can be the next service restarting. Look for
messages that are new since the release or still repeating. A count above 0 in
`unformattedErrorLines` means a crash, traceback or `console.error` output, so read
those lines on the host.
To find an error's Sentry issue, see the
[observability notes](../dotabod-connectivity-debug/references/observability.md#sentry).

## Inspect without redeploying

```sh
gh workflow run deploy.yml --repo dotabod/backend --ref master \
  -f mode=inspect -f service=all
```

The service choices are `all`, `dota`, `steam`, `twitch-chat`, `twitch-events`,
and `vision`.

| Service | Production app UUID |
| --- | --- |
| dota | i8gccg8 |
| steam | wsgwk8s |
| twitch-chat | zwgkg48 |
| twitch-events | zwg4g4c |
| vision | jw4o88gkk8ogkccowk4s84ck (`vision-on-oracle`) |

Each image app must use `build_pack=dockerimage`, the corresponding
`ghcr.io/dotabod/<service>` repository, and
`settings.is_consistent_container_name_enabled=true`. This forces a hard cutover.
These services are stateful singletons: never enable rolling overlap or a second
replica. The helper fails rather than silently changing these settings.

Vision must use `build_pack=dockercompose`, `git_repository=dotabod/backend`,
`git_branch=master`, and `base_directory=/packages/clip-processor-py`. Coolify's
Compose deployment builds first, then stops the old containers before starting the
new ones, so it is a hard cutover without the consistent-name setting.

## Retry or roll back

For a failed automatic deployment, inspect the failed job and its previous-image
record. Fix the cause, then rerun failed jobs if the release is still current:

```sh
gh run rerun <run-id> --repo dotabod/backend --failed
```

To redeploy or roll back one service, choose a **successful master CI run that
built that service** and still has its release artifact:

```sh
gh workflow run deploy.yml --repo dotabod/backend --ref master \
  -f mode=deploy -f service=dota -f ci_run_id=<successful-master-ci-run-id>
```

The workflow checks that the run was push-triggered master CI, succeeded, and
belongs to master's history. It rejects expired or missing manifests. Vision has
no manifest: select `service=vision` explicitly, and any successful master CI run
pins and rebuilds that run's commit. `service=all` never includes Vision. Old CI runs
from before release manifests were introduced cannot use this command. For an
older emergency rollback, use a previously recorded, trusted registry digest in
Coolify's image tag/hash field as `sha256-<64 hex characters>` and redeploy through
the authorized operator session. Never guess a digest or disable provenance checks
to make the workflow accept a different image.

Failures stop the release and keep diagnostic output bounded. They do not
automatically roll back. Matrix jobs are serialized; inspect which services
finished before retrying a partial release. If a trigger response is lost, inspect
Coolify before triggering another deployment; the helper never retries that POST.

## Rust versions and their guard

`scripts/deploy/runtimes.json` sets each image service to `node` or `rust`. Both versions use
the same app, image repository and tags, so the release works the same. Changing a value
releases that service, in both directions. A change to a `packages/*-rs` folder releases
nothing while its service is set to `node`. Vision is not covered: it is still Python only.

`scripts/deploy/guard.py` runs on the production host as `dotabod-guard.service`. It checks the
four services every five seconds. When a Rust version misbehaves it starts the last Node
version that worked, sets that image in Coolify and writes to the Discord webhook. It never
replaces a Node version. The limits are at the top of the file, and `test_guard.py` plays each case.

| It puts Node back when | After about |
| --- | --- |
| The service does not answer, or its container is missing | 30 s |
| It crashed twice in ten minutes | the second crash |
| twitch-chat and twitch-events are not connected | 90 s |
| It uses too much memory, or a whole core | 1 min, or 3 min |
| Game data falls below 30% of usual | 1 to 2 min |
| It logs 10 errors in 5 min, or Twitch refuses 40 messages | at once |
| The health check fails | 5 min after a release, later 15 min |
| Uptime Kuma calls one of its monitors down | 4 min |
| Matches, predictions or results are missing | 10 min to some hours |

If several Rust services could be the cause, the one released last goes back. For causes that can
lie outside, it first checks the database and the public address, and only writes if one fails.
It cannot see wrong content, such as a wrong chat reply or a wrong rank on the overlay. It writes
once for each new kind of error, so read those messages.

Install or update it, with the user's authorization, from a checkout of master:

```sh
sudo install -D -m 755 scripts/deploy/guard.py /usr/local/lib/dotabod-guard/guard.py
sudo install -m 644 scripts/deploy/dotabod-guard.service /etc/systemd/system/
sudo -n docker inspect -f '{{range .Config.Env}}{{println .}}{{end}}' i8gccg8 |
  grep '^DISCORD_SERVER_WEBHOOK=' | sudo sh -c 'umask 077; cat > /etc/dotabod-guard.env'
sudo systemctl daemon-reload && sudo systemctl enable dotabod-guard && sudo systemctl restart dotabod-guard
sudo python3 -I /usr/local/lib/dotabod-guard/guard.py status
```

Before the first Rust release of a service, `status` must show a Node version to go back to. The
guard learns it after Node has run for ten minutes. A stopped container `dotabod-guard-<service>`
keeps that image from Coolify's cleanup, so do not remove it.

Put Node back by hand:

```sh
sudo python3 -I /usr/local/lib/dotabod-guard/guard.py rollback dota
```

After any return to Node, also set the service to `node` in `runtimes.json`. Otherwise its next
release brings Rust back. Logs from before the change are in `/var/lib/dotabod-guard/logs`. They
can hold user tokens, so do not copy them off the host.

Release one service at a time, and wait a day before the next.

## API and credentials

The `prod` GitHub environment supplies `COOLIFY_HOST` and `COOLIFY_API_KEY`.
Credentials stay on GitHub-hosted runners; never print or copy them into a local
file, skill, issue, or PR. The token needs application read/update, deploy, and
deployment-status access.

The proven API sequence is:

1. `GET /api/v1/applications/<uuid>` and check the app and hard-cutover settings.
2. `PATCH /api/v1/applications/<uuid>` with the desired `docker_registry_image_tag`
   in Coolify's `sha256-<digest>` format (Vision: `git_commit_sha` set to the full
   commit); read it back to confirm.
3. `POST /api/v1/deploy?uuid=<uuid>&force=false` and retain the returned deployment UUID.
4. Poll `GET /api/v1/deployments/<deployment-uuid>`, then read the application again.

Send `Authorization: Bearer ...`, `Accept: application/json`, JSON content type,
and an explicit User-Agent. During the first verified deployment on 2026-11-16,
an initial urllib request returned 403; a retry with Accept and User-Agent headers
worked using the same credentials. A single 403 is not proof the token is invalid.
Inspect bounded status diagnostics before replacing credentials, and never dump
application logs or response bodies that might contain user tokens.

The old `registry_package` release workflow only printed messages because its
deploy request was commented out. Do not restore it: registry events alone do not
establish that the image passed CI or identify a complete release.
