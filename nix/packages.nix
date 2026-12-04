{ assets, pkgs }:

let
  inherit (pkgs) lib;
  version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;

  # Each derivation only sees the sources it actually compiles. Frontend edits
  # must not change the daemon source, otherwise Rust and llama.cpp rebuild.
  filteredSource =
    name: roots:
    lib.cleanSourceWith {
      inherit name;
      src = ../.;
      filter =
        path: _:
        let
          relative = lib.removePrefix "${toString ../.}/" (toString path);
        in
        # Parent directories of allow-listed paths must stay traversable;
        # cleanSourceWith prunes a directory whose filter returns false.
        builtins.any (
          root: relative == root || lib.hasPrefix "${root}/" relative || lib.hasPrefix "${relative}/" root
        ) roots;
    };

  model = "${assets.model}/share/beankey/model/ggml-model-Q5_K_M.gguf";
  inputNgram = "${assets.input-ngram}/share/beankey/input-ngram";
  # The Rust hooks always pass --target, so artifacts land in a triple subdir.
  daemonBinary = "target/${pkgs.stdenv.targetPlatform.rust.cargoShortTarget}/release/beankey-daemon";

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
    preCheck = ''
      export BEANKEY_TEST_MODEL='${model}'
      export BEANKEY_TEST_INPUT_NGRAM='${inputNgram}'
    '';
    # Mirror the CMake Daemon install rules so the executable keeps resolving
    # its assets through current_exe().canonicalize()/../share/beankey.
    installPhase = ''
      runHook preInstall
      install -Dm755 '${daemonBinary}' "$out/bin/beankey-daemon"
      mkdir -p "$out/share/beankey/dictionary" "$out/share/beankey/input-ngram"
      cp -a crates/converter/assets/dictionary/azookeyKanaKanji/Dictionary/. "$out/share/beankey/dictionary/"
      install -Dm644 crates/converter/assets/dictionary/azookeyEmoji/EmojiDictionary/emoji_all_E17.0.txt \
        "$out/share/beankey/emoji-dictionary.txt"
      install -Dm644 '${model}' "$out/share/beankey/model.gguf"
      cp -a '${inputNgram}/.' "$out/share/beankey/input-ngram/"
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

  fcitx5-addon = pkgs.stdenv.mkDerivation {
    pname = "beankey-fcitx5-addon";
    inherit version;
    src = filteredSource "beankey-fcitx5-source" [
      "Cargo.toml"
      "LICENSE"
      "ipc"
      "fcitx5"
    ];
    nativeBuildInputs = [
      pkgs.cmake
      pkgs.ninja
      pkgs.pkg-config
      pkgs.protobuf
    ];
    buildInputs = [
      pkgs.fcitx5
      pkgs.protobuf
    ];
    configurePhase = ''
      runHook preConfigure
      cmake -S fcitx5 -B build -G Ninja \
        -DCMAKE_BUILD_TYPE=Release \
        -DCMAKE_INSTALL_PREFIX="$out" \
        -DCMAKE_INSTALL_LIBDIR=lib \
        -DBEANKEY_DAEMON_PATH='${daemon}/bin/beankey-daemon' \
        -DBEANKEY_CONFIG_PATH=/etc/beankey/config.toml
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
      runHook postInstall
    '';
    meta = {
      description = "beanKey Fcitx5 addon";
      license = lib.licenses.mit;
      mainProgram = "fcitx5-beankey";
      platforms = lib.platforms.linux;
    };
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
      mkdir -p "$runtime/share"
      cp -a '${daemon}/share/beankey' "$runtime/share/beankey"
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
