#!/usr/bin/env bash
# build-packages.sh: the .deb and the .rpm of this version in target/packages and, in target/packages/older,
# the same programs labelled 0.0.1, for package-test.sh to upgrade from. Needs Docker.
set -euo pipefail

nfpm=2.49.2
nfpm_sha256=494554fc9105c0bcea5c5e8e6cb9b4ac155ff5b22f27501c9e9e8d8803ca1c15

cd "$(dirname "$0")/.."
out=target/packages build=target/packages/build
mkdir -p "$build" "$out/older"
rm -f "${out:?}"/*.{deb,rpm} "${out:?}"/older/*.{deb,rpm}

# The launcher's image is mostly downloads, so it is made while the first programs compile.
# Ubuntu 22.04 is the oldest supported system that has WebKitGTK 4.1.
docker build -q -t compass-launcher-build - <<'END' &
FROM rust:slim AS rust
FROM ubuntu:22.04
RUN apt-get update -q && apt-get install -yq --no-install-recommends build-essential ca-certificates libwebkit2gtk-4.1-dev && rm -rf /var/lib/apt/lists/*
COPY --from=rust /usr/local/rustup /usr/local/rustup
COPY --from=rust /usr/local/cargo /usr/local/cargo
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/tmp/cargo PATH=/usr/local/cargo/bin:/usr/bin:/bin
END
image=$!

# What is linked with Debian 11's C library runs on every later system. The image's own compiler is no longer updated.
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/src" -w /src -e CARGO_TARGET_DIR="$build" rust:bullseye bash -ec '
  rustup -q toolchain install stable --profile minimal
  cargo +stable build --release --locked -p compass-cli -p compass-service
'

# The page, away from the node_modules of whoever works here, which may be those of another system.
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/src" -e HOME=/tmp node:24 bash -ec '
  mkdir /tmp/ui
  tar -C /src/ui --exclude=./node_modules --exclude=./dist -c . | tar -C /tmp/ui -x
  cd /tmp/ui
  npm ci --no-audit --no-fund
  npm run build
  rm -rf /src/ui/dist
  cp -r dist /src/ui/dist
'

wait "$image"
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/src" -w /src -e CARGO_TARGET_DIR="$build/launcher" compass-launcher-build \
  cargo build --release --locked -p compass-ui --features launcher,custom-protocol

archive=$build/nfpm-$nfpm.tar.gz
[ -f "$archive" ] || curl -fsSLo "$archive" "https://github.com/goreleaser/nfpm/releases/download/v$nfpm/nfpm_${nfpm}_Linux_x86_64.tar.gz"
echo "$nfpm_sha256  $archive" | sha256sum -c --quiet -
tar -xzf "$archive" -C "$build" nfpm

# package VERSION FOLDER
package() {
  for format in deb rpm; do
    COMPASS_PACKAGE_VERSION=$1 "$build/nfpm" package -f packaging/linux/nfpm.yaml -p "$format" -t "$2"
  done
}
package 0.0.1 "$out/older"
package "$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)" "$out"
