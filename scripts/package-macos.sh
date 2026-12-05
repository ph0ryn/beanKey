#!/usr/bin/env bash
set -euo pipefail

# Builds an unsigned macOS Installer package.
#
# Usage: scripts/package-macos.sh <arch> <output-pkg>

if [ "$#" -ne 2 ]; then
  echo "Usage: $0 <arch> <output-pkg>" >&2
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

mkdir -p "$(dirname -- "$OUT")"

INSTALL_ROOT="$STAGE_DIR/frontend"
cmake --install "$BUILD_DIR" --component Frontend --prefix "$INSTALL_ROOT"
APP_ROOT="$INSTALL_ROOT/Library/Input Methods"
APP="$APP_ROOT/beanKey.app"
RUNTIME_BIN="$APP/Contents/Resources/beankey/bin"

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

verify_system_dylibs_only "$APP/Contents/MacOS/beanKey"
verify_system_dylibs_only "$RUNTIME_BIN/beankey-daemon"
verify_system_dylibs_only "$RUNTIME_BIN/beankey"

# The installed Apple Silicon executables need local code signatures.
codesign --force --sign - "$RUNTIME_BIN/beankey-daemon"
codesign --force --sign - "$RUNTIME_BIN/beankey"
codesign --force --sign - "$APP"
codesign --verify --deep --strict "$APP"

COMPONENT_PLIST="$STAGE_DIR/component.plist"
pkgbuild --analyze --root "$APP_ROOT" "$COMPONENT_PLIST"
plutil -replace 0.BundleIsRelocatable -bool NO "$COMPONENT_PLIST"
VERSION="$(plutil -extract CFBundleVersion raw -o - "$APP/Contents/Info.plist")"
pkgbuild --root "$APP_ROOT" --component-plist "$COMPONENT_PLIST" \
  --install-location '/Library/Input Methods' \
  --identifier org.ph0ryn.inputmethod.beanKey --version "$VERSION" \
  "$STAGE_DIR/beanKey.pkg"
productbuild --distribution "$REPO_ROOT/macos/installer/distribution.xml" \
  --package-path "$STAGE_DIR" --resources "$REPO_ROOT/macos/installer/resources" \
  "$OUT"
ls -lh "$OUT"
