#!/usr/bin/env bash
set -euo pipefail

# Packages beanKey for macOS (beanKey.app with bundled daemon, CLI, fixed assets,
# licenses, and standalone installer) into a .tar.gz archive.
#
# Usage: scripts/package-macos.sh <arch> <output-tarball>

if [ "$#" -ne 2 ]; then
  echo "Usage: $0 <arch> <output-tarball>" >&2
  exit 2
fi

ARCH="$1"
OUT="$2"
BUILD_DIR="${BUILD_DIR:-build-release-macos-${ARCH}}"

REPO_ROOT="$(cd -- "$(dirname -- "$0")/.." && pwd -P)"
STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

JOBS="$(sysctl -n hw.ncpu)"

CMAKE_ARGS=(
  -S "$REPO_ROOT"
  -B "$BUILD_DIR"
  -G Ninja
  -DCMAKE_BUILD_TYPE=Release
  -DBEANKEY_NIX_STORE=
  -DBUILD_TESTING=ON
)

cmake "${CMAKE_ARGS[@]}"
cmake --build "$BUILD_DIR" --parallel "$JOBS"
ctest --test-dir "$BUILD_DIR" --output-on-failure

PKG_NAME="beankey-macos-${ARCH}"
PKG_ROOT="${STAGE_DIR}/${PKG_NAME}"
mkdir -p "$PKG_ROOT" "$(dirname -- "$OUT")"

cmake --install "$BUILD_DIR" --component Frontend --prefix "$PKG_ROOT"
install -m 0755 \
  "${PKG_ROOT}/Library/Input Methods/beanKey.app/Contents/Resources/beankey/bin/beankey" \
  "${PKG_ROOT}/bin/beankey"
install -m 0644 "${REPO_ROOT}/LICENSE" "${PKG_ROOT}/LICENSE"
install -m 0644 "${REPO_ROOT}/THIRD_PARTY_NOTICES.txt" "${PKG_ROOT}/THIRD_PARTY_NOTICES.txt"

verify_system_dylibs_only() {
  local binary="$1"
  local deps bad
  deps="$(otool -L "$binary" | tail -n +2 | awk '{print $1}')"
  bad="$(printf '%s\n' "$deps" | grep -Ev '^(/usr/lib/|/System/Library/|@rpath/|@executable_path/|@loader_path/)' || true)"
  if [ -n "$bad" ]; then
    echo "Unexpected non-system dynamic library dependency in ${binary}:" >&2
    printf '%s\n' "$bad" >&2
    exit 1
  fi
}

verify_system_dylibs_only "${PKG_ROOT}/Library/Input Methods/beanKey.app/Contents/MacOS/beanKey"
verify_system_dylibs_only "${PKG_ROOT}/Library/Input Methods/beanKey.app/Contents/Resources/beankey/bin/beankey-daemon"
verify_system_dylibs_only "${PKG_ROOT}/Library/Input Methods/beanKey.app/Contents/Resources/beankey/bin/beankey"
verify_system_dylibs_only "${PKG_ROOT}/bin/beankey-register-input-method"

COPYFILE_DISABLE=1 tar -C "$STAGE_DIR" -czf "$OUT" "$PKG_NAME"
ls -lh "$OUT"
