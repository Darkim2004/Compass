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

# What is linked with Debian 11's C library runs on every later system. The image's own compiler is no longer updated.
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/src" -w /src -e CARGO_TARGET_DIR="$build" rust:bullseye bash -ec '
  rustup -q toolchain install stable --profile minimal
  cargo +stable build --release --locked -p compass-cli -p compass-service
'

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
