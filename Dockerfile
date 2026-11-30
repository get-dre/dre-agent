# syntax=docker/dockerfile:1
# dre-agent plus a pinned dre. Build for both platforms:
#   docker buildx build --platform linux/amd64,linux/arm64 --build-arg DRE_VERSION=0.14.0-alpha.1 .
ARG DRE_VERSION=0.14.0-alpha.1

FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN cargo build --release --locked

FROM debian:bookworm-slim
ARG DRE_VERSION
ARG TARGETARCH
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl git \
 && rm -rf /var/lib/apt/lists/*
# dre's release binary and its checksum from the same GitHub release.
RUN set -eu; \
    case "$TARGETARCH" in amd64) arch=x86_64 ;; arm64) arch=aarch64 ;; *) exit 1 ;; esac; \
    file="dre-${DRE_VERSION}-linux-${arch}.tar.gz"; \
    base="https://github.com/get-dre/dre/releases/download/v${DRE_VERSION}"; \
    cd /tmp; \
    curl -fsSLO "$base/$file"; \
    curl -fsSL "$base/SHA256SUMS" | grep " $file\$" | sha256sum -c -; \
    tar -xzf "$file" -C /usr/local/bin dre; \
    rm "$file"; \
    dre --version
COPY --from=build /src/target/release/dre-agent /usr/local/bin/dre-agent
RUN useradd --create-home --uid 10001 agent
USER agent
# The agent key (after enrolling) and dre's plugins live here: mount a volume to keep them.
ENV DRE_AGENT_KEY_FILE=/home/agent/.dre-agent/key
ENTRYPOINT ["dre-agent"]
