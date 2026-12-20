# Image the agent runs in. Add your project's toolchain here (Rust, Go, Python packages, ...):
# verify_cmd runs in this image too.
FROM node:22-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends \
        git ripgrep build-essential python3 python3-pip ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
# Pinned: the worker parses `opencode run --format json` events (cost, tokens).
ARG OPENCODE_VERSION=1.19.6
RUN npm install -g opencode-ai@${OPENCODE_VERSION} && npm cache clean --force
# The worker runs the container as its own uid with HOME on the workspace.
COPY opencode.json /etc/opencode/opencode.json
ENV OPENCODE_CONFIG=/etc/opencode/opencode.json
WORKDIR /workspace
