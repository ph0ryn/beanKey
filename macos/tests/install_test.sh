#!/bin/bash
set -euo pipefail

install_template=$1
source_bundle=$2

root=$(mktemp -d "${TMPDIR:-/tmp}/beankey-install-test.XXXXXX")
root=$(cd "$root" && pwd -P)
trap '[[ "$root" == /*/beankey-install-test.* ]] && rm -r -- "$root"' EXIT

fail() {
  echo "install test failed: $*" >&2
  exit 1
}

package="$root/package"
app="$package/Library/Input Methods/beanKey.app"
mkdir -p "$package/bin" "$(dirname "$app")"
/usr/bin/ditto "$source_bundle" "$app"
mkdir -p "$app/Contents/Resources/beankey/bin"
cp /usr/bin/true "$app/Contents/Resources/beankey/bin/beankey-daemon"
cp /usr/bin/true "$app/Contents/Resources/beankey/bin/beankey"

# Do not register a real input source during the test.
cat > "$package/bin/beankey-register-input-method" <<'EOF'
#!/bin/bash
if [[ -n "${BEANKEY_TEST_REGISTER_FAILURE:-}" ]]; then
  exit 1
fi
EOF
chmod +x "$package/bin/beankey-register-input-method"

# Stub nix-store: record the invocation and create the indirect GC root symlink.
nix_store="$root/nix-store"
cat > "$nix_store" <<'EOF'
#!/bin/bash
set -euo pipefail
printf '%s\n' "$*" >> "$BEANKEY_TEST_NIX_LOG"
realise=
add_root=
while (($#)); do
  case "$1" in
    --realise)
      realise=$2
      shift 2
      ;;
    --add-root)
      add_root=$2
      shift 2
      ;;
    *) shift ;;
  esac
done
if [[ -n "$add_root" ]]; then
  if [[ -e "$add_root" && ! -L "$add_root" ]]; then
    echo 'nix-store: add-root target is not a symlink' >&2
    exit 1
  fi
  ln -sfn -- "$realise" "$add_root"
fi
EOF
chmod +x "$nix_store"

sed 's|@BEANKEY_NIX_STORE@||g' "$install_template" > "$package/bin/beankey-install"
sed "s|@BEANKEY_NIX_STORE@|$nix_store|g" "$install_template" > "$package/bin/beankey-install-nix"
chmod +x "$package/bin/beankey-install" "$package/bin/beankey-install-nix"

run_install() {
  local installer=$1
  local home=$2
  HOME="$home" BEANKEY_TEST_NIX_LOG="${BEANKEY_TEST_NIX_LOG:-}" /bin/bash "$package/bin/$installer"
}

printf '[conversion]\ntype_backslash = true\n' > "$root/settings.toml"
for scenario in new existing symlink dangling; do
  home="$root/$scenario"
  config="$home/.config/beankey/config.toml"
  mkdir -p "$home"
  if [[ "$scenario" != new ]]; then
    mkdir -p "$(dirname "$config")"
  fi
  cp "$root/settings.toml" "$home/settings.toml"
  case "$scenario" in
    existing) cp "$home/settings.toml" "$config" ;;
    symlink) ln -s "$home/settings.toml" "$config" ;;
    dangling) ln -s "$home/missing.toml" "$config" ;;
  esac
  run_install beankey-install "$home"
  case "$scenario" in
    new)
      test -f "$config"
      awk '!/^[[:space:]]*(#|$)/ { print "Installer must delegate defaults to the daemon"; exit 1 }' "$config"
      test "$(/usr/bin/stat -f %Lp "$config")" = 644
      ;;
    existing) cmp "$root/settings.toml" "$config" ;;
    symlink)
      test "$(readlink "$config")" = "$home/settings.toml"
      cmp "$root/settings.toml" "$config"
      ;;
    dangling)
      test "$(readlink "$config")" = "$home/missing.toml"
      test ! -e "$config"
      ;;
  esac
  test -d "$home/Library/Input Methods/beanKey.app"
done

# A Nix build creates an indirect GC root from the package path to the bundle.
home="$root/gc-root"
mkdir -p "$home"
gc_log="$root/gc.log"
BEANKEY_TEST_NIX_LOG="$gc_log" run_install beankey-install-nix "$home"
package_root="$home/Library/Application Support/beanKey/package"
[[ -L "$package_root" ]] || fail 'nix-backed install must create a GC root symlink'
[[ "$(readlink "$package_root")" == "$package" ]] || fail 'GC root must point at the Nix package'
grep -Fx -- "--realise $package --add-root $package_root --indirect" "$gc_log" >/dev/null ||
  fail 'nix-store must be called with --realise, --add-root and --indirect'

# A package path that exists but is not a symlink is a conflict, not a GC root.
home="$root/conflict"
conflict="$home/Library/Application Support/beanKey/package"
mkdir -p "$(dirname "$conflict")"
printf 'occupied\n' > "$conflict"
conflict_log="$root/conflict.log"
if HOME="$home" BEANKEY_TEST_NIX_LOG="$conflict_log" /bin/bash "$package/bin/beankey-install-nix" 2>"$root/conflict.err"; then
  fail 'installer must reject a non-symlink package path'
fi
[[ -f "$conflict" && "$(cat "$conflict")" == occupied ]] || fail 'installer must not replace the conflicting path'
[[ ! -e "$home/Library/Input Methods/beanKey.app" ]] || fail 'installer must not install after a conflict'
[[ ! -e "$conflict_log" ]] || fail 'installer must reject the conflict before invoking nix-store'
grep -q 'package' "$root/conflict.err" || fail 'installer must explain the package conflict'

# An existing bundle that is not beanKey must be rejected without modification.
home="$root/foreign"
foreign_app="$home/Library/Input Methods/beanKey.app"
mkdir -p "$foreign_app/Contents"
cat > "$foreign_app/Contents/Info.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>org.example.other</string>
</dict>
</plist>
EOF
cp "$foreign_app/Contents/Info.plist" "$root/foreign.plist"
if HOME="$home" /bin/bash "$package/bin/beankey-install" 2>"$root/foreign.err"; then
  fail 'installer must reject a foreign bundle'
fi
cmp "$root/foreign.plist" "$foreign_app/Contents/Info.plist"
[[ ! -e "$foreign_app/Contents/Resources" ]] || fail 'installer must not modify a foreign bundle'
grep -q 'beanKey以外' "$root/foreign.err" || fail 'installer must explain the foreign bundle'

# An existing destination without Info.plist is reported clearly.
home="$root/missing-plist"
broken_app="$home/Library/Input Methods/beanKey.app"
mkdir -p "$broken_app/Contents/Resources"
printf 'keep\n' > "$broken_app/Contents/Resources/marker"
if HOME="$home" /bin/bash "$package/bin/beankey-install" 2>"$root/missing-plist.err"; then
  fail 'installer must reject a destination without Info.plist'
fi
[[ -f "$broken_app/Contents/Resources/marker" ]] || fail 'installer must not modify the destination'
grep -q 'Info.plist' "$root/missing-plist.err" || fail 'installer must report the missing Info.plist'

# Registration failure restores the previous bundle and the previous GC root.
home="$root/rollback"
previous_app="$home/Library/Input Methods/beanKey.app"
mkdir -p "$(dirname "$previous_app")" "$home/Library/Application Support/beanKey"
/usr/bin/ditto "$app" "$previous_app"
printf 'previous\n' > "$previous_app/Contents/Resources/previous-marker"
old_root="$root/old-package"
mkdir -p "$old_root"
ln -s "$old_root" "$home/Library/Application Support/beanKey/package"
rollback_log="$root/rollback.log"
if HOME="$home" BEANKEY_TEST_NIX_LOG="$rollback_log" BEANKEY_TEST_REGISTER_FAILURE=1 \
  /bin/bash "$package/bin/beankey-install-nix" 2>"$root/rollback.err"; then
  fail 'installer must fail when registration fails'
fi
[[ -f "$previous_app/Contents/Resources/previous-marker" ]] ||
  fail 'registration failure must restore the previous bundle'
[[ "$(readlink "$home/Library/Application Support/beanKey/package")" == "$old_root" ]] ||
  fail 'registration failure must restore the previous GC root'
if compgen -G "$(dirname "$previous_app")/.beanKey-install.*" >/dev/null; then
  fail 'registration failure must remove the staging directory'
fi
grep -q -- '--add-root' "$rollback_log" || fail 'rollback test must exercise GC root replacement'

# Registration failure on a fresh install removes the new bundle and GC root.
home="$root/rollback-fresh"
mkdir -p "$home/Library/Application Support/beanKey"
if HOME="$home" BEANKEY_TEST_NIX_LOG="$root/rollback-fresh.log" BEANKEY_TEST_REGISTER_FAILURE=1 \
  /bin/bash "$package/bin/beankey-install-nix" 2>"$root/rollback-fresh.err"; then
  fail 'fresh install must fail when registration fails'
fi
[[ ! -e "$home/Library/Input Methods/beanKey.app" ]] ||
  fail 'registration failure on a fresh install must remove the new bundle'
[[ ! -e "$home/Library/Application Support/beanKey/package" &&
  ! -L "$home/Library/Application Support/beanKey/package" ]] ||
  fail 'registration failure on a fresh install must remove the created GC root'
if compgen -G "$home/Library/Input Methods/.beanKey-install.*" >/dev/null; then
  fail 'fresh install failure must remove the staging directory'
fi

# A failed rollback must preserve the staging backup instead of deleting it.
home="$root/restore-failure"
previous_app="$home/Library/Input Methods/beanKey.app"
mkdir -p "$(dirname "$previous_app")" "$home/Library/Application Support/beanKey"
/usr/bin/ditto "$app" "$previous_app"
printf 'preserved\n' > "$previous_app/Contents/Resources/previous-marker"
injected="$root/injected-bin"
mkdir -p "$injected"
cat > "$injected/mv" <<'EOF'
#!/bin/bash
if [[ "$1" == -- && "$2" == */previous.app && "$3" == */beanKey.app ]]; then
  exit 1
fi
exec /bin/mv "$@"
EOF
chmod +x "$injected/mv"
if HOME="$home" PATH="$injected:$PATH" BEANKEY_TEST_REGISTER_FAILURE=1 \
  /bin/bash "$package/bin/beankey-install" 2>"$root/restore-failure.err"; then
  fail 'installer must fail when the previous bundle cannot be restored'
fi
[[ ! -e "$previous_app" ]] ||
  fail 'a failed restore must not leave a partial destination'
preserved_staging=("$home/Library/Input Methods"/.beanKey-install.*)
[[ -e "${preserved_staging[0]}" ]] ||
  fail 'a failed restore must preserve the staging directory'
[[ -f "${preserved_staging[0]}/previous.app/Contents/Resources/previous-marker" ]] ||
  fail 'a failed restore must preserve the previous bundle backup'
grep -q '復元できませんでした' "$root/restore-failure.err" ||
  fail 'a failed restore must explain the failure'
grep -q 'previous.app' "$root/restore-failure.err" ||
  fail 'a failed restore must report the preserved backup path'
