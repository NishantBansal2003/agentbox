# Guest root filesystem for Agentbox with common build tooling. Gondolin
# replaces the kernel and init, so this image only supplies user space.
# Match the host release so tools built on the host run from read-only
# references, and the Agentbox binary finds the glibc it was built against.
FROM ubuntu:26.04
ENV DEBIAN_FRONTEND=noninteractive
# kmod and e2fsprogs let the guest load kernel modules and grow its disk.
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl wget git bash jq ripgrep procps kmod e2fsprogs \
      iproute2 tmux build-essential pkg-config python3 nodejs npm \
      docker.io docker-cli docker-buildx iptables \
      golang-go openjdk-21-jdk-headless maven \
 && rm -rf /var/lib/apt/lists/*
# Runtime libraries for a host-built AFL++ with Nyx mode shared as a
# reference, plus the packages its Nyx packer needs.
RUN apt-get update && apt-get install -y --no-install-recommends \
      libpython3.14 libpixman-1-0 libpng16-16t64 libglib2.0-0t64 \
      python3-jinja2 python3-msgpack pax-utils \
 && rm -rf /var/lib/apt/lists/*
# Gondolin ignores image ENV, so build.json sets the Rust paths and the
# tools are linked into a directory on Agentbox's guest PATH.
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal \
      --default-toolchain stable --no-modify-path \
 && chmod -R a+rX /usr/local/rustup /usr/local/cargo \
 && ln -s /usr/local/cargo/bin/* /usr/local/bin/
RUN npm install -g @anthropic-ai/claude-code @openai/codex
