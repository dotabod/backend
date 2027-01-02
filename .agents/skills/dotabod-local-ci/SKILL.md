---
name: dotabod-local-ci
description: Run Dotabod's CI jobs and Blood tests in local Docker containers instead of GitHub runners. Use to verify a commit on the Windows PC, to rerun one failing job, or when a check passes locally but fails on GitHub or the reverse. Never on the production host.
---

# Local CI

Use this only where the production-host resource policy in `AGENTS.md` does not apply. Never run it on the production host.

## Run

Needs Docker, Git and Git Bash. Commit first: the jobs clone one commit, so uncommitted and untracked files are not tested. `HEAD` is that of the checkout that holds the script.

```sh
bash .agents/skills/dotabod-local-ci/scripts/local-ci.sh
ONLY="fmt clippy test" bash .agents/skills/dotabod-local-ci/scripts/local-ci.sh
REV=<branch or commit> bash .agents/skills/dotabod-local-ci/scripts/local-ci.sh
```

Jobs: `test overlay clippy fmt format-knip lint typecheck build unit1 unit2 scripts python blood`. Each runs in its own container, side by side. The script builds the images that are missing, so the first run takes much longer. It ends with one line per job, the end of each failed log, and the folder of the full logs. Run one copy at a time, because runs share cache volumes. The `dotabod-ci-*` images and volumes stay for the next run and take much disk space.

All 13 jobs passed with it on a 24-thread PC. With the images built, they took about two minutes; `blood` and `test` are the slowest.

## What a local pass does not show

- The `rust` job of `ci.yml` runs on ARM. These containers use the processor of this machine.
- The `rust` job of `ci.yml` runs its socket tests in the Rust container, which has no Node of its own. The `overlay` job here runs them in a Node image, so it cannot show that a setup step fails there.
- The `rust-images` job is not covered. Build the images with `scripts/service-compare/run.sh images`.
- GitHub CI does not run the Blood tests. Only the `blood` job here does.
- `blood lint` findings do not fail the `blood` job. Read them in its log.
- Tests that skip themselves count as passed. The MongoDB tests in `packages/dota-rs/tests/mongo.rs` check nothing without `MONGO_TEST_URL`, which neither CI sets; run them against a throwaway MongoDB after changing `mongo.rs`.
- A failure that appears only on GitHub, or only once, can be a real race. Run the test in a loop under load before calling it flaky: one such failure was a bug in the Rust `twitch-events` that left Twitch subscriptions behind.

Change `scripts/local-ci.sh` together with `.github/workflows/ci.yml`, and `scripts/rust.Dockerfile` with the packages of its `rust` job. The Node and Python images are rebuilt only when lockfiles or shared packages change, so remove them after changing how they are prepared.

## Failures that are not what they look like

| Symptom | Cause and fix |
| --- | --- |
| `overlay` fails or tests old behavior | It starts server programs that `test` built into a cache volume. Run `ONLY="test overlay"`. |
| Socket tests find no server program | `cargo test --all-targets` does not build the plain example programs. Keep `cargo test --workspace`. |
| `format:check` fails on recorded case files | Add their folder to `ignorePatterns` in `oxfmt.config.ts`. Do not reformat them. |
| Many tests report 0 cases, or fail with `std.sys.IoError` | The shared case files are missing. Test a clone of the whole commit, not a copy of some folders. |
| `blood lint` fails in a fresh cache | Run `blood pkg fetch` first. |

## Own `docker` commands in Git Bash

Set `export MSYS_NO_PATHCONV=1` and give host paths as `C:/...`. With it set, `/tmp/x` as the target of `docker cp` means `C:\tmp\x`, which usually does not exist.
