#!/usr/bin/env bash
set -euo pipefail

# Packages beanKey for Linux (Fcitx5 addon, daemon, CLI, fixed assets, licenses,
# and install.sh) into a .tar.gz archive.
#
# Usage: scripts/package-linux.sh <arch> <output-tarball>

if [ "$#" -ne 2 ]; then
  echo "Usage: $0 <arch> <output-tarball>" >&2
  exit 2
fi

ARCH="$1"
OUT="$2"
BUILD_DIR="${BUILD_DIR:-build-release-linux-${ARCH}}"

REPO_ROOT="$(cd -- "$(dirname -- "$0")/.." && pwd -P)"
STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

CMAKE_ARGS=(
  -S "$REPO_ROOT"
  -B "$BUILD_DIR"
  -G Ninja
  -DCMAKE_BUILD_TYPE=Release
  -DCMAKE_INSTALL_PREFIX=/usr/local
  -DCMAKE_INSTALL_LIBDIR=lib
  -DBEANKEY_DAEMON_PATH=/usr/local/bin/beankey-daemon
  -DBEANKEY_CLI_PATH=/usr/local/bin/beankey
  -DBEANKEY_CONFIG_PATH=/etc/beankey/config.toml
  -DBUILD_TESTING=ON
)

cmake "${CMAKE_ARGS[@]}"
cmake --build "$BUILD_DIR" --parallel "$(nproc)"
ctest --test-dir "$BUILD_DIR" --output-on-failure

PKG_NAME="beankey-linux-${ARCH}"
PKG_ROOT="${STAGE_DIR}/${PKG_NAME}"
DESTDIR_ROOT="${STAGE_DIR}/destdir"
mkdir -p "$PKG_ROOT/files" "$(dirname -- "$OUT")"

DESTDIR="$DESTDIR_ROOT" cmake --install "$BUILD_DIR"
cp -a "${DESTDIR_ROOT}/usr/local/." "${PKG_ROOT}/files/"
install -Dm644 "${REPO_ROOT}/LICENSE" "${PKG_ROOT}/LICENSE"
install -Dm644 "${REPO_ROOT}/THIRD_PARTY_NOTICES.txt" "${PKG_ROOT}/THIRD_PARTY_NOTICES.txt"

verify_no_external_protobuf() {
  local binary="$1"
  local deps
  deps="$(ldd "$binary")"
  if printf '%s\n' "$deps" | grep -E 'lib(protobuf|absl|utf8_validity|utf8_range)' >/dev/null; then
    echo "Unexpected dynamic protobuf/abseil dependency in ${binary}:" >&2
    printf '%s\n' "$deps" >&2
    exit 1
  fi
}

verify_no_external_protobuf "${PKG_ROOT}/files/lib/fcitx5/fcitx5-beankey.so"
verify_no_external_protobuf "${PKG_ROOT}/files/bin/beankey-daemon"
verify_no_external_protobuf "${PKG_ROOT}/files/bin/beankey"

install -Dm755 "${REPO_ROOT}/fcitx5/install.sh" "${PKG_ROOT}/install.sh"

tar -C "$STAGE_DIR" --owner=0 --group=0 --numeric-owner -czf "$OUT" "$PKG_NAME"
ls -lh "$OUT"
