# The Rust jobs of local-ci.sh: what the `rust` job of ci.yml installs, so that Vision builds.
FROM rust:1.100-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends \
    clang libavcodec-dev libavformat-dev libavutil-dev libclang-dev libfreetype-dev \
    libleptonica-dev libswscale-dev libtesseract-dev nasm tesseract-ocr-eng tesseract-ocr-rus \
    && rm -rf /var/lib/apt/lists/*
RUN rustup component add clippy rustfmt
