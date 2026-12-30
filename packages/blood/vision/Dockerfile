# syntax=docker/dockerfile:1
# The Blood Vision service. Build from the repository root:
#   docker build -f packages/blood/vision/Dockerfile .
#
# FFmpeg, Leptonica and Tesseract are built here in the versions that the Python image uses,
# with only the parts that the service needs. This stage is the same as in packages/vision-rs, so
# both images share it.
FROM debian:bookworm-slim AS libs

RUN apt-get update && apt-get install -y --no-install-recommends \
    autoconf automake ca-certificates g++ libssl-dev libtool make nasm pkg-config xz-utils \
    zlib1g-dev
# The models that the Python image reads with.
RUN mkdir /tmp/models && cd /tmp/models \
    && apt-get download tesseract-ocr-eng tesseract-ocr-rus \
    && for package in *.deb; do dpkg-deb -x "$package" .; done \
    && mv usr/share/tesseract-ocr/5/tessdata /tessdata

# The checksum of FFmpeg was taken from a tarball whose signature by the release key
# FCF986EA15E6E293A5644F10B4322F04D67658D8 was good.
ADD --checksum=sha256:e64f1d22416723f672da97db6f962d04e778f1826e46992d7ae10314d09ec999 \
    https://ffmpeg.org/releases/ffmpeg-5.1.11.tar.xz /src/ffmpeg.tar.xz
ADD --checksum=sha256:155302ee914668c27b6fe3ca9ff2da63b245f6d62f3061c8f27563774b8ae2d6 \
    https://github.com/DanBloomberg/leptonica/releases/download/1.82.0/leptonica-1.82.0.tar.gz \
    /src/leptonica.tar.gz
ADD --checksum=sha256:7e70870f8341e5ea228af2836ce79a36eefa11b01b56177b4a8997f330c014b8 \
    https://github.com/tesseract-ocr/tesseract/archive/refs/tags/5.3.0.tar.gz \
    /src/tesseract.tar.gz

# Clips are MP4 files, and streams are HLS over HTTPS. Both carry H.264 and AAC.
RUN mkdir /src/ffmpeg && tar -xf /src/ffmpeg.tar.xz -C /src/ffmpeg --strip-components=1 \
    && cd /src/ffmpeg \
    && ./configure --prefix=/usr/local --enable-shared --disable-static --disable-autodetect \
        --disable-everything --disable-programs --disable-doc --disable-avdevice \
        --disable-avfilter --disable-swresample --disable-postproc \
        --enable-pthreads --enable-zlib --enable-openssl --enable-version3 \
        --enable-demuxer=hls,mov,mpegts,aac \
        --enable-decoder=h264,aac --enable-parser=h264,aac \
        --enable-protocol=crypto,file,http,https,tcp,tls \
    && make -j4 && make install

# Tesseract gets pixels from memory, so Leptonica needs no image formats.
RUN mkdir /src/leptonica && tar -xf /src/leptonica.tar.gz -C /src/leptonica --strip-components=1 \
    && cd /src/leptonica \
    && ./configure CFLAGS="-O2 -DNO_CONSOLE_IO" --disable-static --disable-programs --without-zlib --without-libpng \
        --without-jpeg --without-giflib --without-libtiff --without-libwebp \
        --without-libwebpmux --without-libopenjpeg \
    && make -j4 && make install

# OpenMP is off because the service reads with one thread, as `OMP_THREAD_LIMIT=1` does.
RUN mkdir /src/tesseract && tar -xf /src/tesseract.tar.gz -C /src/tesseract --strip-components=1 \
    && cd /src/tesseract \
    && ./autogen.sh \
    && ./configure --disable-static --disable-openmp --disable-doc --disable-graphics \
        --without-archive --without-curl CXXFLAGS=-O2 \
    && make -j4 && make install \
    && rm -rf /usr/local/bin \
    && strip --strip-unneeded /usr/local/lib/*.so.*

#------------------------ build

# The same Debian as the final image, so that the libraries match.
FROM debian:bookworm-slim AS build

ARG TARGETARCH
ARG BLOOD_VERSION=0.0.28
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates clang-16 curl git libfreetype-dev libssl-dev lld-16 llvm-16 zlib1g-dev \
    && for tool in clang lld ld.lld llvm-ar; do ln -sf "/usr/bin/$tool-16" "/usr/bin/$tool"; done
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
COPY --from=libs /usr/local/include/ /usr/local/include/
COPY --from=libs /usr/local/lib/ /usr/local/lib/
RUN ldconfig

WORKDIR /src
COPY packages/blood/ ./
RUN blood pkg fetch
# Production runs on Ampere Altra, which is Neoverse N1. The libraries are the ones built above.
RUN set -eu; \
    if [ "$TARGETARCH" = arm64 ]; then export BLOOD_CPU=neoverse-n1; fi; \
    mkdir /app; \
    LIBRARY_PATH=/usr/local/lib blood build vision.main --release -o /app/service
# The libraries that the base of the final image does not have.
RUN mkdir /app/lib && ldd /app/service | awk '$3 ~ /^\// { print $3 }' \
    | grep -vE '/(libc|libm|libpthread|libdl|librt|libresolv|libgcc_s|libstdc\+\+|libssl|libcrypto)\.so' \
    | xargs -I{} cp -L {} /app/lib/

#------------------------ prod

# Runs as root like the Python image, because the existing assets volume belongs to root.
FROM gcr.io/distroless/cc-debian12 AS prod

ARG DOTABOD_ENV
ARG COMMIT_HASH

LABEL org.opencontainers.image.source="https://github.com/dotabod/backend" \
    org.opencontainers.image.description="Dotabod container: vision in Blood" \
    org.opencontainers.image.licenses="AGPL-3.0"

WORKDIR /app
COPY --link --from=build /app/service /service
COPY --link --from=build /app/lib/ ./lib/
COPY --link --from=libs /tessdata/ ./tessdata/
# The font that ranks are read with.
COPY --link packages/clip-processor-py/src/radiance-regular.otf ./

ENV DOTABOD_ENV=$DOTABOD_ENV
ENV COMMIT_HASH=$COMMIT_HASH
ENV LD_LIBRARY_PATH=/app/lib
ENV TESSDATA_PREFIX=/app/tessdata
ENV PORT=5000
EXPOSE 5000
# The first check also waits while the portraits are fetched.
HEALTHCHECK --interval=30s --timeout=10s --start-period=120s --start-interval=5s --retries=3 \
  CMD ["/service", "health"]
CMD ["/service"]
