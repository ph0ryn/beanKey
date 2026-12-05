{ pkgs }:

let
  inherit (pkgs) lib;
  version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;

  # Each derivation only sees the sources it actually compiles. Frontend edits
  # must not change the daemon source, otherwise Rust and llama.cpp rebuild.
  filteredSource = import ./source.nix {
    inherit lib;
    root = ../.;
  };

  # The Rust hooks always pass --target, so artifacts land in a triple subdir.
  targetReleaseDir = "target/${pkgs.stdenv.targetPlatform.rust.cargoShortTarget}/release";

  daemon = pkgs.rustPlatform.buildRustPackage {
    pname = "beankey-daemon";
    inherit version;
    src = filteredSource "beankey-daemon-source" [
      ".cargo"
      "Cargo.lock"
      "Cargo.toml"
      "LICENSE"
      "THIRD_PARTY_NOTICES.txt"
      "crates"
      "ipc/beankey.proto"
    ];
    cargoLock = {
      lockFile = ../Cargo.lock;
      allowBuiltinFetchGit = true;
    };
    cargoBuildType = "release";
    cargoCheckType = "release";
    cargoTestFlags = [
      "--lib"
      "--bins"
      "--tests"
    ];
    # llama-cpp-sys drives CMake/Ninja itself; the stdenv hooks must not take
    # over cargo's build or test phases.
    dontUseNinjaBuild = true;
    dontUseNinjaCheck = true;
    nativeBuildInputs = [
      pkgs.cmake
      pkgs.ninja
      pkgs.pkg-config
      pkgs.protobuf
      pkgs.rustPlatform.bindgenHook
    ];
    buildInputs = [
      pkgs.protobuf
    ];
    # Mirror the CMake Daemon install rules so the executable keeps resolving
    # its assets through current_exe().canonicalize()/../share/beankey. Only
    # the repository assets are installed here; the Zenzai model and the typo
    # correction n-gram are installed into the user's data directory by
    # `beankey setup`, so this package must not bundle them.
    installPhase = ''
      runHook preInstall
      install -Dm755 '${targetReleaseDir}/beankey-daemon' "$out/bin/beankey-daemon"
      install -Dm755 '${targetReleaseDir}/beankey' "$out/bin/beankey"
      mkdir -p "$out/share/beankey/dictionary"
      cp -a crates/converter/assets/dictionary/azookeyKanaKanji/Dictionary/. "$out/share/beankey/dictionary/"
      install -Dm644 crates/converter/assets/dictionary/azookeyEmoji/EmojiDictionary/emoji_all_E17.0.txt \
        "$out/share/beankey/emoji-dictionary.txt"
      mkdir -p "$out/share/beankey/hunspell-english" "$out/share/beankey/hunspell-greek"
      cp -a crates/converter/assets/dictionary/hunspellEnglish/. "$out/share/beankey/hunspell-english/"
      cp -a crates/converter/assets/dictionary/hunspellGreek/. "$out/share/beankey/hunspell-greek/"
      install -Dm644 crates/converter/assets/tokenizer/tokenizer.json \
        "$out/share/beankey/tokenizer.json"
      install -Dm644 LICENSE "$out/share/licenses/beankey/LICENSE"
      install -Dm644 THIRD_PARTY_NOTICES.txt "$out/share/licenses/beankey/THIRD_PARTY_NOTICES.txt"
      runHook postInstall
    '';
    meta = {
      description = "beanKey kana-kanji conversion daemon";
      license = lib.licenses.mit;
      mainProgram = "beankey-daemon";
      platforms = lib.platforms.linux ++ [ "aarch64-darwin" ];
    };
  };

  fcitx5-addon = import ./fcitx5-addon.nix {
    inherit daemon pkgs;
  };

  macos-input-method = pkgs.stdenv.mkDerivation {
    pname = "beankey-macos-input-method";
    inherit version;
    src = filteredSource "beankey-macos-source" [
      "Cargo.toml"
      "LICENSE"
      "ipc"
      "macos"
    ];
    nativeBuildInputs = [
      pkgs.cmake
      pkgs.ninja
      pkgs.pkg-config
      pkgs.protobuf
    ];
    buildInputs = [
      pkgs.protobuf
    ];
    configurePhase = ''
      runHook preConfigure
      cmake -S macos -B build -G Ninja \
        -DCMAKE_BUILD_TYPE=Release \
        -DCMAKE_INSTALL_PREFIX="$out"
      runHook postConfigure
    '';
    buildPhase = ''
      runHook preBuild
      cmake --build build --parallel "$NIX_BUILD_CORES"
      runHook postBuild
    '';
    doCheck = true;
    checkPhase = ''
      runHook preCheck
      ctest --test-dir build --output-on-failure
      runHook postCheck
    '';
    installPhase = ''
      runHook preInstall
      cmake --install build
      runtime="$out/Library/Input Methods/beanKey.app/Contents/Resources/beankey"
      install -Dm755 '${daemon}/bin/beankey-daemon' "$runtime/bin/beankey-daemon"
      install -Dm755 '${daemon}/bin/beankey' "$runtime/bin/beankey"
      install -Dm755 '${daemon}/bin/beankey' "$out/bin/beankey"
      mkdir -p "$runtime/share"
      # Materialize the daemon's share tree so the installed app bundle stays
      # self-contained after being copied to ~/Library/Input Methods.
      cp -aL '${daemon}/share/beankey' "$runtime/share/beankey"
      mkdir -p "$runtime/share/licenses"
      cp -a '${daemon}/share/licenses/beankey' "$runtime/share/licenses/beankey"
      sed "s|@BEANKEY_NIX_STORE@|${pkgs.nix}/bin/nix-store|g" macos/install.sh.in \
        > "$out/bin/beankey-install"
      chmod 0755 "$out/bin/beankey-install"
      runHook postInstall
    '';
    meta = {
      description = "beanKey macOS input method";
      license = lib.licenses.mit;
      mainProgram = "beankey-install";
      platforms = lib.platforms.darwin;
    };
  };
in
{
  inherit daemon;
}
// lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
  inherit macos-input-method;
}
// lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  inherit fcitx5-addon;
}
