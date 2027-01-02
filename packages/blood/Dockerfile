# syntax=docker/dockerfile:1
# Builds one Blood service into a small image. The build context is packages/blood:
#   docker build --build-arg SERVICE=twitch-chat packages/blood
# The dota service also needs its translations, which are outside of that folder:
#   docker build --build-arg SERVICE=dota --build-context locales=packages/dota/locales packages/blood
# The image of steam has a health check, whose script is outside of that folder:
#   docker build --build-arg SERVICE=steam --target steam --build-context health=packages/steam packages/blood
#
# Each platform builds with its own toolchain instead of cross-compiling, because Blood ignores
# BLOOD_CPU when it builds for another architecture.
FROM debian:trixie-slim AS toolchain

ARG TARGETARCH
ARG BLOOD_VERSION=0.0.28
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates clang curl git lld \
    && rm -rf /var/lib/apt/lists/*
RUN set -eu; \
    case "$TARGETARCH" in \
      amd64) name=linux-x86_64 sum=6722f48ec0407017595c0539682077132385607710f1657e3766884a6483365b ;; \
      arm64) name=linux-arm64 sum=657610f36a2c0b04148a651f2f1308f58ef304e11f2991a4b7e0ad2207db1bce ;; \
      *) echo "Blood has no toolchain for $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/blood.tar.gz \
      "https://github.com/anomalyco/blood/releases/download/v$BLOOD_VERSION/blood-$BLOOD_VERSION-$name.tar.gz"; \
    echo "$sum  /tmp/blood.tar.gz" | sha256sum -c -; \
    mkdir /opt/blood; \
    tar -xzf /tmp/blood.tar.gz -C /opt/blood; \
    rm /tmp/blood.tar.gz
ENV PATH=/opt/blood:$PATH

FROM toolchain AS builder

ARG SERVICE
ARG TARGETARCH
WORKDIR /src
COPY . .
RUN blood pkg fetch
# Production runs on Ampere Altra, which is Neoverse N1.
RUN set -eu; \
    if [ "$TARGETARCH" = arm64 ]; then export BLOOD_CPU=neoverse-n1; fi; \
    mkdir /programs; \
    blood build "$(echo "$SERVICE" | tr - _).main" -o /programs/service; \
    if [ "$SERVICE" = dota ]; then blood build dota.verify_matches.main -o /programs/verify-matches; fi; \
    ldd /programs/*

# Empty, unless the build names a folder for it.
FROM scratch AS locales

FROM gcr.io/distroless/base-debian13 AS prod

ARG SERVICE
ARG DOTABOD_ENV
ARG COMMIT_HASH
LABEL org.opencontainers.image.source="https://github.com/dotabod/backend" \
    org.opencontainers.image.description="Dotabod container: ${SERVICE} in Blood" \
    org.opencontainers.image.licenses="AGPL-3.0"
ENV DOTABOD_ENV=$DOTABOD_ENV
ENV COMMIT_HASH=$COMMIT_HASH
# Names the service in error reports, like the Node images.
ENV SERVICE_CONTEXT=packages/$SERVICE
COPY --from=builder /programs/ /
COPY --from=locales / /locales/
CMD ["/service"]

FROM prod AS steam

WORKDIR /app
# The script only needs a shell and the time. Both programs only need the C library.
COPY --from=toolchain /usr/bin/dash /bin/sh
COPY --from=toolchain /usr/bin/date /bin/date
COPY --from=health healthcheck.sh ./
HEALTHCHECK --interval=30s --timeout=5s --start-period=120s --start-interval=5s --retries=3 CMD . ./healthcheck.sh

# What every other service gets.
FROM prod
