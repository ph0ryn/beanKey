#!/usr/bin/env bash
set -euo pipefail

install_script="$1"

root="$(mktemp -d "${TMPDIR:-/tmp}/beankey-linux-install-test.XXXXXX")"
root="$(cd -- "$root" && pwd -P)"
trap '[[ "$root" == /*/beankey-linux-install-test.* ]] && rm -rf -- "$root"' EXIT

fail() {
  echo "linux install test failed: $*" >&2
  exit 1
}

pkg="${root}/package"
mkdir -p \
  "${pkg}/files/bin" \
  "${pkg}/files/lib/fcitx5" \
  "${pkg}/files/share/beankey/dictionary" \
  "${pkg}/files/share/fcitx5/addon" \
  "${pkg}/files/share/fcitx5/inputmethod" \
  "${pkg}/files/share/fcitx5/themes/beanKey" \
  "${pkg}/files/share/licenses/beankey/fcitx5"

cp "$install_script" "${pkg}/install.sh"
chmod 0755 "${pkg}/install.sh"
printf '#!/bin/sh\nexit 0\n' > "${pkg}/files/bin/beankey-daemon"
printf '#!/bin/sh\nexit 0\n' > "${pkg}/files/bin/beankey"
chmod 0755 "${pkg}/files/bin/beankey-daemon" "${pkg}/files/bin/beankey"
printf 'addon-binary' > "${pkg}/files/lib/fcitx5/fcitx5-beankey.so"
printf 'dict' > "${pkg}/files/share/beankey/dictionary/mm.binary"
printf '[Addon]\n' > "${pkg}/files/share/fcitx5/addon/beankey.conf"
printf '[InputMethod]\n' > "${pkg}/files/share/fcitx5/inputmethod/beankey.conf"
printf '[Metadata]\n' > "${pkg}/files/share/fcitx5/themes/beanKey/theme.conf"
printf 'MIT\n' > "${pkg}/files/share/licenses/beankey/LICENSE"

printf '[conversion]\ntype_backslash = true\n' > "${root}/settings.toml"

for scenario in new existing symlink dangling; do
  dest="${root}/dest-${scenario}"
  config="${dest}/etc/beankey/config.toml"
  mkdir -p "$dest"
  if [ "$scenario" != new ]; then
    mkdir -p "$(dirname -- "$config")"
  fi
  case "$scenario" in
    existing) cp "${root}/settings.toml" "$config" ;;
    symlink) ln -s "${root}/settings.toml" "$config" ;;
    dangling) ln -s "${root}/missing.toml" "$config" ;;
  esac

  DESTDIR="$dest" bash "${pkg}/install.sh" --addon-dir /usr/lib/test-fcitx5

  test -x "${dest}/usr/local/bin/beankey-daemon" || fail "missing daemon in ${scenario}"
  test -x "${dest}/usr/local/bin/beankey" || fail "missing cli in ${scenario}"
  test -f "${dest}/usr/lib/test-fcitx5/fcitx5-beankey.so" || fail "missing addon in ${scenario}"
  test -f "${dest}/usr/local/share/beankey/dictionary/mm.binary" || fail "missing dict in ${scenario}"
  test -f "${dest}/usr/local/share/fcitx5/addon/beankey.conf" || fail "missing addon conf in ${scenario}"
  test -f "${dest}/usr/local/share/fcitx5/inputmethod/beankey.conf" || fail "missing im conf in ${scenario}"
  test -f "${dest}/usr/local/share/fcitx5/themes/beanKey/theme.conf" || fail "missing theme in ${scenario}"
  test -f "${dest}/usr/local/share/licenses/beankey/LICENSE" || fail "missing license in ${scenario}"

  case "$scenario" in
    new)
      test -f "$config" || fail "installer must create default config"
      awk '!/^[[:space:]]*(#|$)/ { print "Installer must delegate defaults to the daemon"; exit 1 }' "$config"
      ;;
    existing)
      cmp "${root}/settings.toml" "$config" || fail "installer modified existing config"
      ;;
    symlink)
      test "$(readlink "$config")" = "${root}/settings.toml" || fail "installer replaced symlink config"
      cmp "${root}/settings.toml" "$config" || fail "installer modified symlink target"
      ;;
    dangling)
      test "$(readlink "$config")" = "${root}/missing.toml" || fail "installer replaced dangling symlink"
      ;;
  esac
done

# Uninstall removes installed files and preserves configuration.
dest="${root}/dest-existing"
DESTDIR="$dest" bash "${pkg}/install.sh" --addon-dir /usr/lib/test-fcitx5 --uninstall
test ! -e "${dest}/usr/lib/test-fcitx5/fcitx5-beankey.so" || fail "addon not removed"
test ! -e "${dest}/usr/local/bin/beankey-daemon" || fail "daemon not removed"
test ! -e "${dest}/usr/local/bin/beankey" || fail "cli not removed"
test ! -e "${dest}/usr/local/share/beankey" || fail "assets not removed"
test ! -e "${dest}/usr/local/share/fcitx5/addon/beankey.conf" || fail "addon conf not removed"
test ! -e "${dest}/usr/local/share/fcitx5/inputmethod/beankey.conf" || fail "im conf not removed"
test ! -e "${dest}/usr/local/share/fcitx5/themes/beanKey" || fail "theme not removed"
test ! -e "${dest}/usr/local/share/licenses/beankey" || fail "licenses not removed"
cmp "${root}/settings.toml" "${dest}/etc/beankey/config.toml" || fail "uninstall modified config"
