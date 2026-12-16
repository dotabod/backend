# syntax=docker/dockerfile:1
FROM node:24.22.1-slim AS base

RUN corepack enable && corepack prepare pnpm@11.2.2 --activate

WORKDIR /app

# Workspace manifests and patches are the only inputs to the install.
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY patches patches/

# All workspace package.json files (needed so pnpm install hydrates the graph
# even if only one service is being built)
COPY packages/dota/package.json packages/dota/
COPY packages/steam/package.json packages/steam/
COPY packages/twitch-chat/package.json packages/twitch-chat/
COPY packages/twitch-events/package.json packages/twitch-events/
COPY packages/shared-utils/package.json packages/shared-utils/
COPY packages/profanity-filter/package.json packages/profanity-filter/

RUN pnpm install --frozen-lockfile

#------------------------ shared

FROM base AS shared

COPY tsconfig.json tsdown.config.ts ./
COPY packages/profanity-filter/index.ts packages/profanity-filter/
COPY packages/profanity-filter/src packages/profanity-filter/src/
COPY packages/shared-utils/src packages/shared-utils/src/

# Build workspace dependencies before selecting or copying a service.
RUN pnpm --filter @dotabod/profanity-filter --filter @dotabod/shared-utils run build

#------------------------ production dependencies

FROM shared AS production-deps

ARG BUILD_CONTEXT
# Deploy the service manifest and its production dependencies, including the
# compiled workspace packages. Service sources and locales are added separately.
RUN pnpm --filter ./$BUILD_CONTEXT --prod deploy /deploy

#------------------------ builder

FROM shared AS builder

ARG BUILD_CONTEXT
COPY $BUILD_CONTEXT/src $BUILD_CONTEXT/src/
# Chat only uses the English offline reply. Bundle it directly.
COPY packages/twitch-chat/locales/en/translation.json packages/twitch-chat/locales/en/translation.json
RUN pnpm --filter ./$BUILD_CONTEXT run build

#------------------------ prod

FROM node:24.22.1-slim AS prod

ARG BUILD_CONTEXT
ARG DOTABOD_ENV
ARG COMMIT_HASH

LABEL org.opencontainers.image.source="https://github.com/dotabod/backend" \
    org.opencontainers.image.description="Dotabod container: ${BUILD_CONTEXT}" \
    org.opencontainers.image.licenses="AGPL-3.0"

WORKDIR /app
# Independent layers keep the dependency tree reusable across source, locale,
# and healthcheck changes.
COPY --link --from=production-deps /deploy/ ./
COPY --link --from=builder /app/$BUILD_CONTEXT/dist/ ./dist/
COPY --link $BUILD_CONTEXT/src/ ./src/
COPY --link $BUILD_CONTEXT/locales/ ./locales/

# GC liveness probe (steam only; no-ops for other services via SERVICE_CONTEXT).
# The build context is the repo root, so this path exists for every service
# build even though only steam is probed. See packages/steam/healthcheck.sh.
COPY --link packages/steam/healthcheck.sh ./healthcheck.sh

ENV DOTABOD_ENV=$DOTABOD_ENV
ENV COMMIT_HASH=$COMMIT_HASH
# Lets the shared healthcheck tell which service this image is.
ENV SERVICE_CONTEXT=$BUILD_CONTEXT
# Reports `unhealthy` when steam's GC has been dead/stale (visibility + alerting;
# the app self-restarts via process.exit once the GC is unrecoverable). Other
# services exit successfully without starting a Node process for every probe.
HEALTHCHECK --interval=30s --timeout=5s --start-period=120s --start-interval=5s --retries=3 \
  CMD case "$SERVICE_CONTEXT" in *steam) . ./healthcheck.sh ;; esac
# Dota turns over full GSI packets on every POST. Bound V8's young generation
# for that workload only. Leave old space and the other services at their defaults.
CMD ["sh", "-c", "if [ \"$SERVICE_CONTEXT\" = packages/dota ]; then set -- --max-semi-space-size=32; fi; exec node \"$@\" ${CPU_PROF:+--cpu-prof --cpu-prof-dir=/tmp/profiles} dist/index.js"]
