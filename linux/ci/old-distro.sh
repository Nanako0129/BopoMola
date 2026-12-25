#!/bin/bash
# The oldest supported distributions, inside their container (.github/workflows/ci.yml, linux-fcitx5-old and linux-settings-old):
#   docker run --rm -v "$PWD:/src:ro" IMAGE bash /src/linux/ci/old-distro.sh fcitx5|settings DISTRO
# The container is root on a throwaway system. It works on a copy: the checkout is mounted read-only and stays the runner's.
# DISTRO is a name from packaging/linux/distros.json; another system than that one is an error.
# `settings` needs RUST_VERSION, RUSTUP_VERSION and RUSTUP_SHA256 (packaging/linux/build.sh host-env).
set -euo pipefail
bash /src/packaging/linux/build.sh check-os-release "${2:-}"
export DEBIAN_FRONTEND=noninteractive
apt-get update -q
case "${1:-}" in
  fcitx5)
    apt-get install -yq --no-install-recommends cmake g++ make libfcitx5core-dev libfcitx5config-dev libfcitx5utils-dev
    dpkg-query -W libfcitx5core-dev
    cp -a /src /work
    cmake -S /work/linux/fcitx5 -B /work/build -DCMAKE_BUILD_TYPE=Release
    cmake --build /work/build --target bopomola_obj
    ;;
  settings)
    apt-get install -yq --no-install-recommends ca-certificates curl git build-essential pkg-config libgtk-4-dev libadwaita-1-dev
    pkg-config --modversion gtk4 libadwaita-1
    curl --proto '=https' --tlsv1.2 -fsSL -o /tmp/rustup-init "https://static.rust-lang.org/rustup/archive/$RUSTUP_VERSION/$(uname -m)-unknown-linux-gnu/rustup-init"
    echo "$RUSTUP_SHA256  /tmp/rustup-init" | sha256sum -c -
    chmod 0755 /tmp/rustup-init
    /tmp/rustup-init -y --no-modify-path --profile minimal --default-toolchain "$RUST_VERSION"
    cp -a /src /work
    cd /work
    "$HOME/.cargo/bin/cargo" build --locked --manifest-path linux/settings/Cargo.toml
    ;;
  *)
    echo "usage: old-distro.sh fcitx5|settings DISTRO" >&2
    exit 2
    ;;
esac
