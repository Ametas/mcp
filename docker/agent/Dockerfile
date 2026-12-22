# Base image of every sandbox; compiled into cluster-worker, which builds it itself.
# Project toolchains go into a sandbox's setup script (admin → sandboxes), not here.
FROM node:22-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends \
        git ripgrep build-essential python3 python3-pip ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
# Pinned: the worker parses `opencode run --format json` events (cost, tokens).
ARG OPENCODE_VERSION=1.19.6
RUN npm install -g opencode-ai@${OPENCODE_VERSION} && npm cache clean --force
# OpenCode runs `npm install @opencode-ai/plugin` into its config dir on startup,
# which writes node_modules into every fresh agent HOME. Pre-install it once in
# a read-only dir; runner.rs sets XDG_CONFIG_HOME there for agent runs.
RUN mkdir -p /opt/opencode-xdg/opencode \
    && cd /opt/opencode-xdg/opencode \
    && printf '{"private":true,"dependencies":{"@opencode-ai/plugin":"%s"}}\n' "${OPENCODE_VERSION}" > package.json \
    && npm install --no-audit --no-fund --ignore-scripts --omit=dev \
    && npm cache clean --force \
    && printf 'node_modules\n' > .gitignore \
    && chmod -R a-w /opt/opencode-xdg
# Headless Chromium for checking UI work: `ui-check` and `require("playwright")`.
# Only the headless shell, about 400 MB with its libraries and fonts.
ARG PLAYWRIGHT_VERSION=1.66.1
ENV PLAYWRIGHT_BROWSERS_PATH=/opt/ms-playwright \
    NODE_PATH=/usr/local/lib/node_modules
RUN npm install -g playwright@${PLAYWRIGHT_VERSION} \
    && playwright install --with-deps --only-shell chromium \
    && apt-get install -y --no-install-recommends fonts-noto-core \
    && rm -rf /var/lib/apt/lists/* && npm cache clean --force
COPY --chmod=755 ui-check /usr/local/bin/ui-check
# The worker runs the container as its own uid with HOME on the workspace.
COPY opencode.json /etc/opencode/opencode.json
ENV OPENCODE_CONFIG=/etc/opencode/opencode.json
WORKDIR /workspace
