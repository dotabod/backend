# The Blood job of local-ci.sh: the toolchain that packages/blood/Dockerfile pins, on Debian 12
# with the C libraries that the Vision tests link.
ARG TOOLCHAIN
FROM ${TOOLCHAIN} AS toolchain

FROM debian:bookworm
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl git clang-16 lld-16 pkg-config tesseract-ocr tesseract-ocr-eng \
    tesseract-ocr-rus libtesseract-dev libleptonica-dev libavformat-dev libavcodec-dev \
    libavutil-dev libswscale-dev libturbojpeg0-dev libfreetype-dev ffmpeg postgresql \
    && rm -rf /var/lib/apt/lists/* \
    && for tool in clang clang++ lld ld.lld llvm-ar; do \
        if [ -e "/usr/bin/$tool-16" ]; then ln -sf "/usr/bin/$tool-16" "/usr/bin/$tool"; fi; \
    done
COPY --from=toolchain /opt/blood /opt/blood
ENV PATH=/opt/blood:$PATH
