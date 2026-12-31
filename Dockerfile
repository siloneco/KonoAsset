# syntax=docker/dockerfile:1
#
# KonoAsset の Linux 開発用イメージ

FROM debian:trixie-slim@sha256:110eb7328fd5fe79e6ffe98b9049db1d444f645f6978f5b3575aefdf998d4dea AS base
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    build-essential ca-certificates curl dbus-x11 file fonts-dejavu-core git \
    libayatana-appindicator3-dev librsvg2-dev libssl-dev libwebkit2gtk-4.1-dev \
    libxdo-dev patchelf pkg-config xauth xvfb xz-utils \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 1000 --home-dir /tmp --no-create-home --shell /bin/bash developer

ENV PATH=/opt/rust/bin:/opt/pnpm:${PATH} \
    PNPM_CONFIG_STORE_DIR=/opt/konoasset/pnpm-store \
    PNPM_CONFIG_CACHE_DIR=/opt/konoasset/pnpm-cache

FROM base AS tools
RUN apt-get update && apt-get install -y --no-install-recommends python3-yaml rustup
WORKDIR /inputs

FROM tools AS backend

COPY rust-toolchain.toml ./
RUN rustup set profile minimal && rustc --version && cargo fmt --version && cargo clippy --version \
    && mv "$(rustc --print sysroot)" /opt/rust \
    && rm -rf /opt/rust/share/doc/rust/html

COPY src-backend/ src-backend/

# Cargo needs a target for each member, even when only fetching dependencies.
RUN set -eu; \
    for member in src-backend/tauri src-backend/crates/*; do \
        mkdir -p "$member/src"; touch "$member/src/lib.rs"; \
    done; \
    mkdir -p /opt/konoasset/cargo; \
    cargo vendor --locked --manifest-path src-backend/Cargo.toml /opt/konoasset/vendor \
        > /opt/konoasset/cargo/config.toml; \
    chmod -R a+rX /opt/konoasset/vendor

FROM tools AS frontend

COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./

# Bootstrap the native pnpm binary using the integrity hashes in the lockfile.
RUN python3 - <<'PY'
import base64, hashlib, json, platform, subprocess, sys, yaml
from pathlib import Path
version = json.loads(Path("package.json").read_text())["packageManager"].removeprefix("pnpm@")
packages = next(yaml.safe_load_all(Path("pnpm-lock.yaml").read_text()))["packages"]
arch = {"x86_64": "x64", "aarch64": "arm64"}[platform.machine()]
Path("/opt/pnpm").mkdir()
for name in ("pnpm", f"@pnpm/exe.linux-{arch}"):
    integrity = packages[f"{name}@{version}"]["resolution"]["integrity"]
    url = f"https://registry.npmjs.org/{name}/-/{name.split('/')[-1]}-{version}.tgz"
    data = subprocess.check_output(["curl", "-fsS", "--retry", "3", url])
    if "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode() != integrity:
        sys.exit(f"Integrity mismatch for {name}")
    subprocess.run(["tar", "-xz", "--strip-components=1", "-C", "/opt/pnpm"], input=data, check=True)
PY

RUN chmod +x /opt/pnpm/pnpm \
    && pnpm install --frozen-lockfile --ignore-scripts \
    && ln -s "$(readlink -f node_modules/.bin/node)" /opt/pnpm/node \
    && node --version \
    && rm -rf "$PNPM_CONFIG_CACHE_DIR"/v*/metadata* \
    && rm -rf "$PNPM_CONFIG_STORE_DIR"/v*/dir-clone-cache "$PNPM_CONFIG_STORE_DIR"/v*/projects

FROM tools AS inputs
COPY . .
RUN sha256sum package.json pnpm-lock.yaml pnpm-workspace.yaml rust-toolchain.toml \
    src-backend/Cargo.lock src-backend/Cargo.toml src-backend/tauri/Cargo.toml \
    src-backend/crates/*/Cargo.toml > /inputs.sha256

FROM base AS development
COPY --from=backend /opt/ /opt/
COPY --from=frontend /opt/ /opt/
COPY --from=inputs /inputs.sha256 /opt/konoasset/inputs.sha256

ENV HOME=/tmp LANG=C.UTF-8 HUSKY=0 \
    CARGO_HOME=/opt/konoasset/cargo CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 \
    CARGO_BUILD_JOBS=2 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
    PNPM_CONFIG_OFFLINE=true PNPM_CONFIG_FROZEN_STORE=true \
    PNPM_CONFIG_FROZEN_LOCKFILE=true PNPM_CONFIG_IGNORE_SCRIPTS=true \
    PNPM_CONFIG_PACKAGE_IMPORT_METHOD=copy

RUN install -d -o 1000 -g 1000 /work

WORKDIR /work
USER 1000:1000

CMD ["/bin/bash"]
