FROM python:3.13-slim-bookworm

RUN apt-get update \
    && apt-get install -y --no-install-recommends git ca-certificates \
    && rm -rf /var/lib/apt/lists/*

COPY --chmod=0755 claude codex /usr/local/bin/
RUN --network=none claude --version && codex --version
