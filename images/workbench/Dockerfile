FROM debian:trixie-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends git ca-certificates libgcc-s1 \
    && rm -rf /var/lib/apt/lists/*

COPY --chmod=0755 claude codex /usr/local/bin/
RUN --network=none claude --version && codex --version
