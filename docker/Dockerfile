# One builder, two slim runtime targets: `sandbox` (per-thread container) and `server`, for x86_64 (amd64) and arm64
# (Apple Silicon, Graviton, Ampere). The builder runs on the build machine's own platform and cross-compiles, so only
# the package installs of the other platform run emulated.
FROM --platform=$BUILDPLATFORM rust:1-slim-bookworm AS build
ARG TARGETARCH
ARG BUILDARCH
RUN case "$TARGETARCH" in \
      arm64) echo aarch64-unknown-linux-gnu > /target; cross=gcc-aarch64-linux-gnu ;; \
      amd64) echo x86_64-unknown-linux-gnu > /target; cross=gcc-x86-64-linux-gnu ;; \
      *) echo "unsupported platform: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && if [ "$TARGETARCH" != "$BUILDARCH" ]; then \
         dpkg --add-architecture "$TARGETARCH" \
         && apt-get update \
         && apt-get install -y --no-install-recommends "$cross" "libc6-dev-$TARGETARCH-cross" pkg-config clang libclang-dev \
              "libxmlsec1-dev:$TARGETARCH" \
         && rm -rf /var/lib/apt/lists/*; \
       else \
         apt-get update \
         && apt-get install -y --no-install-recommends pkg-config clang libclang-dev libxmlsec1-dev \
         && rm -rf /var/lib/apt/lists/*; \
       fi \
    && rustup target add "$(cat /target)"
# Debian names each platform's gcc this way, natively and as a cross compiler.
ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc
WORKDIR /src
COPY . .
# SAML is compiled into the server (the License Administrator's key decides whether it is used, see
# `apps/server/src/license.rs`). Cross builds point pkg-config, xmlsec1-config and bindgen at the target's libraries;
# only their packages are installed for the other architecture, so the compiler still runs natively.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/src/target,sharing=locked \
    t=$(cat /target) \
    && gnu=$(case "$TARGETARCH" in arm64) echo aarch64-linux-gnu ;; *) echo x86_64-linux-gnu ;; esac) \
    && if [ "$TARGETARCH" = "$BUILDARCH" ]; then \
         cargo build --release --target "$t" -p threadrun-sandboxd -p threadrun-runner -p threadrun-harness -p threadrun-server \
           --features threadrun-server/saml; \
       else \
         PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_SYSROOT_DIR=/ \
         PKG_CONFIG_LIBDIR="/usr/lib/$gnu/pkgconfig:/usr/share/pkgconfig" \
         BINDGEN_EXTRA_CLANG_ARGS="--target=$gnu --sysroot=/" \
         cargo build --release --target "$t" -p threadrun-sandboxd -p threadrun-runner -p threadrun-harness -p threadrun-server \
           --features threadrun-server/saml; \
       fi \
    && mkdir /out && cp "target/$t/release/threadrun-sandboxd" "target/$t/release/threadrun-trim" "target/$t/release/fake-agent" "target/$t/release/threadrun-harness" "target/$t/release/threadrun-server" /out/

FROM node:22-bookworm-slim AS sandbox
# HARNESSES=1 (default) bakes the real ACP agents: Claude Code (Anthropic's published binary, through its ACP
# adapter), OpenCode, Codex, Gemini CLI, Pi (through pi-acp), Oh My Pi and Mistral Vibe (through vibe-acp).
# 0 = fake agent only. Node 22.19+ is required by Pi.
ARG HARNESSES=1
ARG TARGETARCH
# Oh My Pi is a single prebuilt binary from its GitHub release, checked against these SHA-256 sums.
ARG OMP_VERSION=18.18.6
ARG OMP_SHA256_AMD64=a8059b95de5eaba0b3fb6f7182842d661feae29cb2931cdbeba2986db4751ecb
ARG OMP_SHA256_ARM64=aa9d69380f7ded098bcd3d8023a67edcc8fc3cc0529360a98dededc21cfa101b
# Chromium's runtime libraries and Xvfb (the browser runs headful on a virtual display). The browser itself comes
# from the optional `browser` toolchain.
RUN apt-get update && apt-get install -y --no-install-recommends git ca-certificates ripgrep gh sqlite3 \
    build-essential pkg-config libssl-dev curl unzip jq python3 python3-pip python3-venv \
    libnss3 libnspr4 libatk1.0-0 libatk-bridge2.0-0 libatspi2.0-0 libcups2 libdbus-1-3 libdrm2 \
    libgbm1 libglib2.0-0 libpango-1.0-0 libcairo2 libx11-6 libxcb1 libxcomposite1 libxdamage1 \
    libxext6 libxfixes3 libxkbcommon0 libxrandr2 libxrender1 libxshmfence1 libxss1 libasound2 \
    libexpat1 libfontconfig1 libfreetype6 fonts-liberation xvfb xauth clangd \
    && rm -rf /var/lib/apt/lists/* \
    && npm i -g lsp-mcp-server typescript-language-server typescript bash-language-server \
    && pip install --break-system-packages --no-cache-dir python-lsp-server \
    && npm cache clean --force \
    && if [ "$HARNESSES" = 1 ]; then npm i -g @agentclientprotocol/claude-agent-acp @agentclientprotocol/codex-acp opencode-ai @google/gemini-cli@0.67.0 pi-acp@0.0.34 \
       && npm i -g --ignore-scripts @earendil-works/pi-coding-agent@1.5.2 \
       && npm cache clean --force \
       && ln -s /usr/local/lib/node_modules/@agentclientprotocol/codex-acp/node_modules/.bin/codex /usr/local/bin/codex \
       && case "$TARGETARCH" in arm64) a=arm64 sum=$OMP_SHA256_ARM64;; *) a=x64 sum=$OMP_SHA256_AMD64;; esac \
       && node -e 'fetch(process.argv[1]).then(async r => { if (!r.ok) throw new Error(r.status); require("fs").writeFileSync("/usr/local/bin/omp", Buffer.from(await r.arrayBuffer())) })' \
          "https://github.com/can1357/oh-my-pi/releases/download/v$OMP_VERSION/omp-linux-$a" \
       && echo "$sum  /usr/local/bin/omp" | sha256sum -c - && chmod 755 /usr/local/bin/omp; fi \
    && groupmod -n agent node && usermod -l agent -d /work node && mkdir /work && chown agent:agent /work
# Oh My Pi's settings overlay (`omp acp --config`): root-owned, so neither the agent nor a project can re-enable
# subscription logins.
COPY docker/omp.yml /etc/threadrun/omp.yml
COPY --from=build /out/threadrun-sandboxd /out/threadrun-trim /out/fake-agent /out/threadrun-harness /usr/local/bin/
# `gh` reads the GitHub login sandboxd keeps on tmpfs, so pull requests work and a refreshed login applies at once.
RUN printf '#!/bin/sh\nf=/tmp/threadrun/gh-token\n[ -z "$GH_TOKEN" ] && [ -r "$f" ] && GH_TOKEN=$(cat "$f") && export GH_TOKEN\nexec /usr/bin/gh "$@"\n' \
    > /usr/local/bin/gh && chmod 755 /usr/local/bin/gh
# Toolchain shims: `cargo`, `go`, `java`, `mvn`, `dotnet` run the toolchain the agent enabled in this thread
# (`/work/.toolchains/env`) or say which MCP call enables it. The harness's PATH is fixed when it starts, so the
# shims are what make a toolchain work right after `install_toolchain`.
RUN printf '%s\n' \
      '#!/bin/sh' \
      'name=$(basename "$0")' \
      'case "$name" in' \
      '  cargo|rustc|rustfmt|clippy-driver) var=THREADRUN_RUST_BIN ;;' \
      '  go|gofmt) var=THREADRUN_GO_BIN ;;' \
      '  java|javac|jar) var=THREADRUN_JAVA_BIN ;;' \
      '  mvn) var=THREADRUN_MAVEN_BIN ;;' \
      '  dotnet) var=THREADRUN_DOTNET_BIN ;;' \
      '  *) echo "$name: no toolchain shim for this command" >&2; exit 127 ;;' \
      'esac' \
      '[ -d /opt/toolchains ] || { echo "$name: this runner carries no toolchains. Ask an admin to add one." >&2; exit 127; }' \
      '[ -r /work/.toolchains/env ] && set -a && . /work/.toolchains/env && set +a' \
      'eval "dir=\${$var}"' \
      'if [ -n "$dir" ] && [ -x "$dir/$name" ]; then exec "$dir/$name" "$@"; fi' \
      'echo "$name: this toolchain is not enabled in this thread. Call the install_toolchain tool (MCP) with the language it belongs to." >&2' \
      'exit 127' \
    > /usr/local/bin/threadrun-toolchain \
    && chmod 755 /usr/local/bin/threadrun-toolchain \
    && for n in cargo rustc rustfmt clippy-driver go gofmt java javac jar mvn dotnet; do \
         ln -s threadrun-toolchain "/usr/local/bin/$n"; done
# uv runs PyPI MCP servers (`uvx`), fetching Python on demand.
COPY --from=ghcr.io/astral-sh/uv:0.9 /uv /uvx /usr/local/bin/
# Mistral Vibe ships `vibe` and `vibe-acp`; it needs Python 3.12+, so uv installs its own interpreter beside the tool.
# Both live outside the agent's home, so a thread's workspace never holds the agent itself.
ARG VIBE_VERSION=3.1.3
RUN if [ "$HARNESSES" = 1 ]; then \
      UV_TOOL_DIR=/opt/vibe UV_TOOL_BIN_DIR=/usr/local/bin UV_PYTHON_INSTALL_DIR=/opt/uv-python UV_CACHE_DIR=/tmp/uv-cache \
        uv tool install --python 3.12 "mistral-vibe==$VIBE_VERSION" \
      && rm -rf /tmp/uv-cache \
      && vibe-acp --version; fi
USER agent
# Node honours HTTPS_PROXY only with NODE_USE_ENV_PROXY; the egress proxy is the sandbox's only way out.
# OPENCODE_ENABLE_EXA turns on OpenCode's websearch tool (Exa's hosted search); the egress policy allows exa.ai.
# The rest keeps tools from printing what costs the agent tokens and tells it nothing: colours, funding and update
# notices, progress bars.
# Two parallel compiler jobs at most: each can take a gigabyte, and a sandbox has two CPUs.
ENV HOME=/work OPENCODE_DISABLE_AUTOUPDATE=1 OPENCODE_ENABLE_EXA=1 NODE_USE_ENV_PROXY=1 NODE_NO_WARNINGS=1 UV_CACHE_DIR=/work/.cache/uv UV_PYTHON_INSTALL_DIR=/work/.cache/uv-python \
    NO_COLOR=1 CARGO_TERM_COLOR=never CARGO_BUILD_JOBS=2 NPM_CONFIG_FUND=false NPM_CONFIG_UPDATE_NOTIFIER=false PIP_PROGRESS_BAR=off \
    PIP_DISABLE_PIP_VERSION_CHECK=1
WORKDIR /work
ENTRYPOINT ["threadrun-sandboxd"]

# Toolchain images: one language each, under /opt/toolchain. The runner copies them into its read-only cache
# volume at install time (deploy/install.sh), so no sandbox ever downloads a toolchain and every thread shares
# the same copy. Official multi-arch images, so amd64 and arm64 are both covered.
FROM rust:1-slim-bookworm AS toolchain-rust
RUN rustup component add rust-analyzer \
    && t=$(ls -d /usr/local/rustup/toolchains/*/ | head -1) && mkdir -p /opt/toolchain \
    && cp -a "$t". /opt/toolchain/ \
    && rm -rf /opt/toolchain/share/doc /opt/toolchain/share/man \
    && printf 'THREADRUN_RUST_BIN=/opt/toolchains/rust/bin\nCARGO_HOME=/work/.cargo\n' > /opt/toolchain/env \
    && /opt/toolchain/bin/rustc --version > /opt/toolchain/.version
ENTRYPOINT []

FROM golang:1-bookworm AS toolchain-go
RUN mkdir -p /opt/toolchain && cp -a /usr/local/go /opt/toolchain/go \
    && printf 'THREADRUN_GO_BIN=/opt/toolchains/go/go/bin\nGOROOT=/opt/toolchains/go/go\nGOPATH=/work/.cache/go\nGOMODCACHE=/work/.cache/go/mod\nGOCACHE=/work/.cache/go-build\n' > /opt/toolchain/env \
    && /opt/toolchain/go/bin/go version > /opt/toolchain/.version
ENTRYPOINT []

FROM maven:3-eclipse-temurin-21 AS toolchain-java
RUN mkdir -p /opt/toolchain && cp -a /opt/java/openjdk /opt/toolchain/jdk && cp -a /usr/share/maven /opt/toolchain/maven \
    && printf 'THREADRUN_JAVA_BIN=/opt/toolchains/java/jdk/bin\nTHREADRUN_MAVEN_BIN=/opt/toolchains/java/maven/bin\nJAVA_HOME=/opt/toolchains/java/jdk\nMAVEN_HOME=/opt/toolchains/java/maven\n' > /opt/toolchain/env \
    && /opt/toolchain/jdk/bin/java -version 2>&1 | head -1 > /opt/toolchain/.version
ENTRYPOINT []

FROM mcr.microsoft.com/dotnet/sdk:8.0 AS toolchain-dotnet
RUN mkdir -p /opt/toolchain && cp -a /usr/share/dotnet /opt/toolchain/dotnet \
    && printf 'THREADRUN_DOTNET_BIN=/opt/toolchains/dotnet/dotnet\nDOTNET_ROOT=/opt/toolchains/dotnet/dotnet\nNUGET_PACKAGES=/work/.cache/nuget\nDOTNET_CLI_HOME=/work/.cache/dotnet\nDOTNET_CLI_TELEMETRY_OPTOUT=1\nDOTNET_NOLOGO=1\nDOTNET_SKIP_FIRST_TIME_EXPERIENCE=1\n' > /opt/toolchain/env \
    && /opt/toolchain/dotnet/dotnet --version > /opt/toolchain/.version
ENTRYPOINT []

# The optional browser toolchain: Playwright and its pinned Chromium, copied once into the runner's cache. The
# sandbox image carries Chromium's runtime libraries; this image carries the browser itself.
FROM node:22-bookworm-slim AS toolchain-browser
ARG PLAYWRIGHT_VERSION=1.55.0
ENV PLAYWRIGHT_BROWSERS_PATH=/opt/toolchain/browsers \
    NODE_PATH=/opt/toolchain/app/node_modules
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /opt/toolchain/app \
    && cd /opt/toolchain/app \
    && npm init -y >/dev/null \
    && npm i --no-audit --no-fund "playwright@$PLAYWRIGHT_VERSION" \
    && npx playwright install chromium \
    && npm cache clean --force
COPY docker/browser/server.mjs /opt/toolchain/app/server.mjs
RUN printf 'PLAYWRIGHT_BROWSERS_PATH=/opt/toolchains/browser/browsers\nNODE_PATH=/opt/toolchains/browser/app/node_modules\nTHREADRUN_BROWSER_DIR=/work/.threadrun/browser\n' \
      > /opt/toolchain/env \
    && /opt/toolchain/app/node_modules/.bin/playwright --version > /opt/toolchain/.version
ENTRYPOINT []

# The optional studio toolchain: documents, slides, spreadsheets, data, diagrams, design, motion, games, audio and
# video. Its renderers are all pure Node, so the image is npm dependencies and the server; Chromium's runtime comes
# from the sandbox image and the browser itself from the browser toolchain, which the studio needs for its renders.
FROM node:22-bookworm-slim AS toolchain-studio
ENV NODE_PATH=/opt/toolchain/app/node_modules
# ffmpeg is the Debian binary, spawned as a subprocess, never linked: the studio keeps its licence clean. The fonts
# give Chromium's PDF and PNG renders a consistent typeface instead of whatever the slim base happens to carry.
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates ffmpeg fonts-dejavu-core \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /opt/toolchain/app
COPY docker/studio/server.mjs docker/studio/package.json docker/studio/package-lock.json /opt/toolchain/app/
COPY docker/studio/lib/ /opt/toolchain/app/lib/
RUN cd /opt/toolchain/app \
    && npm ci --no-audit --no-fund --omit=dev --omit=optional \
    && npm cache clean --force \
    && node --input-type=module -e "await import('./lib/util.mjs'); await import('./lib/docs.mjs'); await import('./lib/sheets.mjs'); await import('./lib/slides.mjs'); await import('./lib/board.mjs'); await import('./lib/design.mjs'); await import('./lib/motion.mjs'); await import('./lib/game.mjs'); await import('./lib/audio.mjs'); await import('./lib/video.mjs'); console.log('modules ok')" \
    && printf 'NODE_PATH=/opt/toolchains/studio/app/node_modules\nTHREADRUN_STUDIO_DIR=/work/.threadrun/studio\nTHREADRUN_FFMPEG=/usr/bin/ffmpeg\n' \
      > /opt/toolchain/env \
    && ffmpeg -version 2>/dev/null | head -1 > /opt/toolchain/.version
ENTRYPOINT []

FROM debian:bookworm-slim AS server
# git computes diffs for threads whose sandboxes predate stored diffs. The xmlsec stack is SAML's runtime, linked
# into the server; it stays idle until an Enterprise license has `saml`.
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates git libxml2 libxslt1.1 \
      libxmlsec1 libxmlsec1-openssl libssl3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/threadrun-server /usr/local/bin/
VOLUME /data
ENV THREADRUN_DB=/data/threadrun.db
EXPOSE 8787
ENTRYPOINT ["threadrun-server"]
