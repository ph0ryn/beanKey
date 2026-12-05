{
  home-manager,
  nixpkgs,
  pkgs,
  self,
  system,
}:

let
  packages = self.packages.${system};

  # Both assets are fixed-output derivations: their store path is derived from
  # the pinned output hash, so it is already identical on every system. Check
  # that they stay fixed-output instead of evaluating nixpkgs for other systems.
  assetsAreFixed = builtins.all (name: packages.${name}.outputHash != "") [
    "model"
    "input-ngram"
  ];

  # The daemon keeps the dictionary and tokenizer in its own output but points
  # the large fixed model and input n-gram at their FOD store paths. The macOS
  # bundle materializes both again; that is checked per frontend instead.
  runtime-assets = pkgs.runCommand "beankey-runtime-assets" { } ''
    for asset in dictionary hunspell-english hunspell-greek; do
      test -d '${packages.daemon}/share/beankey/'"$asset"
      test ! -L '${packages.daemon}/share/beankey/'"$asset"
    done
    for asset in emoji-dictionary.txt tokenizer.json; do
      test -s '${packages.daemon}/share/beankey/'"$asset"
      test ! -L '${packages.daemon}/share/beankey/'"$asset"
    done
    test -L '${packages.daemon}/share/beankey/model.gguf'
    test "$(readlink '${packages.daemon}/share/beankey/model.gguf')" = \
      '${packages.model}/share/beankey/model/ggml-model-Q5_K_M.gguf'
    test -s '${packages.daemon}/share/beankey/model.gguf'
    test -L '${packages.daemon}/share/beankey/input-ngram'
    test "$(readlink '${packages.daemon}/share/beankey/input-ngram')" = \
      '${packages.input-ngram}/share/beankey/input-ngram'
    test -d '${packages.daemon}/share/beankey/input-ngram'
    touch "$out"
  '';

  moduleConfig =
    beanKey:
    (nixpkgs.lib.nixosSystem {
      inherit system;
      modules = [
        self.nixosModules.default
        {
          programs.beanKey = beanKey;
          system.stateVersion = "26.05";
        }
      ];
    }).config;
  enabled = moduleConfig {
    enable = true;
    useBeanKeyTheme = true;
  };
  withoutTheme = moduleConfig {
    enable = true;
    settings = {
      conversion.live_conversion = false;
      learning.max_count = 65536;
    };
  };
in
assert pkgs.lib.assertMsg assetsAreFixed
  "beanKey model and input-ngram assets must stay fixed-output derivations";
{
  daemon = packages.daemon;
  inherit runtime-assets;
  home-module = import ./home-module-check.nix {
    inherit
      home-manager
      pkgs
      self
      system
      ;
  };

  daemon-bundled-llama =
    let
      daemon = packages.daemon;
      closure = pkgs.closureInfo { rootPaths = [ daemon ]; };
    in
    pkgs.runCommand "beankey-daemon-bundled-llama"
      {
        nativeBuildInputs = [
          pkgs.gnugrep
        ]
        ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.binutils ]
        ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [ pkgs.darwin.cctools ];
      }
      ''
        ${
          if pkgs.stdenv.hostPlatform.isDarwin then
            "otool -L '${daemon}/bin/beankey-daemon'"
          else
            "readelf --dynamic '${daemon}/bin/beankey-daemon'"
        } > linked-libraries
        if grep -Ei 'lib(llama|ggml)[^[:space:]]*\.(so|dylib)' linked-libraries; then
          echo 'daemon links an external llama/ggml shared library' >&2
          exit 1
        fi
        if grep -E '/[0-9a-z]{32}-(llama-cpp|ggml)(-[0-9]|/|$)' '${closure}/store-paths'; then
          echo 'daemon closure retains an external llama/ggml package' >&2
          exit 1
        fi
        test ! -e '${daemon}/share/beankey/llama-backend'
        touch "$out"
      '';
}
// pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
  macos-input-method = packages.macos-input-method;
  macos-config-separation =
    let
      inputMethod = packages.macos-input-method;
      binary = "${inputMethod}/Library/Input Methods/beanKey.app/Contents/MacOS/beanKey";
      runtime = "${inputMethod}/Library/Input Methods/beanKey.app/Contents/Resources/beankey";
    in
    pkgs.runCommand "beankey-macos-config-separation"
      {
        nativeBuildInputs = [
          pkgs.bash
          pkgs.gnugrep
        ];
      }
      ''
        test ! -e '${inputMethod}/share/beankey/config.toml'
        test ! -e '${inputMethod}/share/beankey/llama-backend'
        test -x '${runtime}/bin/beankey-daemon'
        for asset in dictionary emoji-dictionary.txt model.gguf input-ngram tokenizer.json hunspell-english hunspell-greek; do
          test ! -L '${runtime}/share/beankey/'"$asset"
          test -e '${runtime}/share/beankey/'"$asset"
        done
        cmp '${packages.daemon}/share/beankey/model.gguf' '${runtime}/share/beankey/model.gguf'
        bash -n '${inputMethod}/bin/beankey-install'
        if grep -aqE '/nix/store/[a-z0-9]{32}-beankey-config.toml' '${binary}'; then
          echo 'macOS frontend embeds a generated configuration store path' >&2
          exit 1
        fi
        touch "$out"
      '';
}
// pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  fcitx5-addon = packages.fcitx5-addon;
  fcitx5-config-separation =
    pkgs.runCommand "beankey-fcitx5-config-separation"
      {
        nativeBuildInputs = [ pkgs.gnugrep ];
      }
      ''
        test ! -e '${packages.fcitx5-addon}/share/beankey/config.toml'
        if grep -aqE '/nix/store/[a-z0-9]{32}-beankey-config.toml' \
          '${packages.fcitx5-addon}/lib/fcitx5/'*; then
          echo 'Fcitx5 addon embeds a generated configuration store path' >&2
          exit 1
        fi
        touch "$out"
      '';
  nixos-module =
    let
      # The module builds the addon with the NixOS package set, not with the
      # flake's own nixpkgs.
      addon = import ./fcitx5-addon.nix {
        inherit pkgs;
        daemon = packages.daemon;
      };
    in
    assert !(withoutTheme.environment.etc ? "xdg/fcitx5/conf/classicui.conf");
    assert builtins.elem addon enabled.i18n.inputMethod.fcitx5.addons;
    assert builtins.elem packages.daemon enabled.environment.systemPackages;
    assert !(enabled.systemd.services ? beanKey);
    assert !(enabled.systemd.sockets ? beanKey);
    pkgs.runCommand "beankey-nixos-module"
      {
        nativeBuildInputs = [ pkgs.python3 ];
      }
      ''
        classic_ui_config=${enabled.environment.etc."xdg/fcitx5/conf/classicui.conf".source}
        grep -Fx 'Theme=beanKey' "$classic_ui_config"
        test -f ${addon}/share/fcitx5/themes/beanKey/theme.conf
        python - ${enabled.environment.etc."beankey/config.toml".source} ${
          withoutTheme.environment.etc."beankey/config.toml".source
        } <<'PY'
        import sys
        import tomllib

        with open(sys.argv[1], "rb") as source:
            assert tomllib.load(source) == {}
        with open(sys.argv[2], "rb") as source:
            assert tomllib.load(source) == {
                "conversion": {"live_conversion": False},
                "learning": {"max_count": 65536},
            }
        PY
        ${packages.daemon}/bin/beankey-daemon --check-config ${
          enabled.environment.etc."beankey/config.toml".source
        }
        ${packages.daemon}/bin/beankey-daemon --check-config ${
          withoutTheme.environment.etc."beankey/config.toml".source
        }
        ln -s ${enabled.environment.etc."beankey/config.toml".source} "$out"
      '';
}
