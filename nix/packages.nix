{
  assets,
  craneLib,
  pkgs,
}:

let
  inherit (pkgs) lib;
  version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;

  # Each derivation only sees the sources it actually compiles. Frontend edits
  # must not change the daemon source, otherwise Rust and llama.cpp rebuild.
  filteredSource = import ./source.nix {
    inherit lib;
    root = ../.;
  };

  model = "${assets.model}/share/beankey/model/ggml-model-Q5_K_M.gguf";
  inputNgram = "${assets.input-ngram}/share/beankey/input-ngram";
  daemonSource = filteredSource "beankey-daemon-source" [
    ".cargo"
    "Cargo.lock"
    "Cargo.toml"
    "LICENSE"
    "THIRD_PARTY_NOTICES.txt"
    "crates"
    "ipc/beankey.proto"
  ];

  # buildDepsOnly sees a dummy workspace whose local package versions are
  # normalized to 0.0.0. Excluding Cargo.lock and stripping the version fields
  # keeps a release bump of Cargo.toml from invalidating cargoArtifacts. The
  # source name must match daemonSource: llama-cpp-sys's CMake cache records
  # absolute build paths, and buildPackage has to unpack at the same directory.
  daemonDepsSource = filteredSource "beankey-daemon-source" [
    ".cargo"
    "Cargo.toml"
    "crates"
  ];

  normalizedCargoLock = craneLib.writeTOML "Cargo.lock" (
    let
      lock = builtins.fromTOML (builtins.readFile ../Cargo.lock);
    in
    lock
    // {
      package = map (p: if p ? source then p else p // { version = "0.0.0"; }) lock.package;
    }
  );

  stripCargoTomlVersion =
    path:
    !(lib.lists.hasPrefix [ "package" "version" ] path)
    && !(lib.lists.hasPrefix [ "workspace" "package" "version" ] path);

  daemonDummySrc = craneLib.mkDummySrc {
    src = daemonDepsSource;
    cargoLock = normalizedCargoLock;
    cleanCargoTomlFilter =
      path: stripCargoTomlVersion path && craneLib.filters.cargoTomlConservative path;
  };

  # Cargo.lock pins rsmarisa to a git revision, so crane must vendor that
  # checkout instead of relying on cargo to fetch it inside the sandbox.
  cargoVendorDir = craneLib.vendorCargoDeps {
    src = daemonSource;
    outputHashes = {
      "git+https://github.com/ph0ryn/rsmarisa?rev=2dd48bcf4f8a68aeb60323bb4e1f0e1d6521c5bc#2dd48bcf4f8a68aeb60323bb4e1f0e1d6521c5bc" =
        "sha256-gNwUWpQ73EVUWpJULeTUaxT5x7Mz7VUIFAsnnALIE0I=";
    };
  };

  # buildDepsOnly and buildPackage must see the same toolchain, environment,
  # and flags, otherwise the workspace crates (and llama.cpp behind
  # llama-cpp-sys-2) would be rebuilt a second time from the real sources.
  commonArgs = {
    pname = "beankey-daemon";
    src = daemonSource;
    inherit cargoVendorDir;
    cargoExtraArgs = "--locked";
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
    env = {
      CARGO_PROFILE = "release";
    };
  };

  # The dependency derivation is keyed on the manifests and lock file only, so
  # it must not follow the workspace version when a release bumps Cargo.toml.
  cargoArtifacts = craneLib.buildDepsOnly (
    commonArgs
    // {
      src = null;
      dummySrc = daemonDummySrc;
      version = "0.0.0";
      cargoTestExtraArgs = "--no-run --lib --bins --tests";
    }
  );

  daemon = craneLib.buildPackage (
    commonArgs
    // {
      inherit version;
      inherit cargoArtifacts;
      doCheck = true;
      cargoTestExtraArgs = "--lib --bins --tests";
      # CMake stores absolute build paths, and Nix gives every Darwin build a
      # different $NIX_BUILD_TOP. Relocate the cached llama.cpp tree so the
      # artifacts from buildDepsOnly are usable without a full C++ rebuild.
      preBuild = ''
        for buildDir in target/release/build/llama-cpp-sys-*/out/build; do
          [ -f "$buildDir/CMakeCache.txt" ] || continue
          oldRoot=$(${pkgs.gnused}/bin/sed -n \
            's|^CMAKE_CACHEFILE_DIR:INTERNAL=\(.*\)/target/.*|\1|p' "$buildDir/CMakeCache.txt" | head -n 1)
          if [ -n "$oldRoot" ] && [ "$oldRoot" != "$PWD" ]; then
            ${pkgs.gnugrep}/bin/grep -rlI -- "$oldRoot" target/release/build | while IFS= read -r file; do
              ${pkgs.gnused}/bin/sed -i "s|$oldRoot|$PWD|g" "$file"
            done || true
          fi
        done
      '';
      preCheck = ''
        export BEANKEY_TEST_MODEL='${model}'
        export BEANKEY_TEST_INPUT_NGRAM='${inputNgram}'
      '';
      # Mirror the CMake Daemon install rules so the executable keeps resolving
      # its assets through current_exe().canonicalize()/../share/beankey. The
      # large fixed model and input n-gram are symlinked to their own store paths
      # so a Rust rebuild never recopies them into a new daemon output.
      installPhase = ''
        runHook preInstall
        install -Dm755 "$postBuildInstallFromCargoBuildLogOut/bin/beankey-daemon" "$out/bin/beankey-daemon"
        mkdir -p "$out/share/beankey/dictionary"
        cp -a crates/converter/assets/dictionary/azookeyKanaKanji/Dictionary/. "$out/share/beankey/dictionary/"
        install -Dm644 crates/converter/assets/dictionary/azookeyEmoji/EmojiDictionary/emoji_all_E17.0.txt \
          "$out/share/beankey/emoji-dictionary.txt"
        ln -s '${model}' "$out/share/beankey/model.gguf"
        ln -s '${inputNgram}' "$out/share/beankey/input-ngram"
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
      passthru = {
        inherit cargoArtifacts;
      };
    }
  );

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
      mkdir -p "$runtime/share"
      # Dereference the daemon's asset symlinks so the installed app bundle is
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
