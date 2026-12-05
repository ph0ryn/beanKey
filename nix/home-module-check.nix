{
  home-manager,
  pkgs,
  self,
  system,
}:
let
  inherit (pkgs.stdenv.hostPlatform) isLinux;
  packages = self.packages.${system};
  evaluate =
    beanKey:
    home-manager.lib.homeManagerConfiguration {
      inherit pkgs;
      modules = [
        self.homeModules.default
        {
          home = {
            username = "beankey-test";
            homeDirectory = if isLinux then "/home/beankey-test" else "/Users/beankey-test";
            stateVersion = "25.11";
          };
          programs.beanKey = beanKey;
        }
      ];
    };
  enabled = evaluate {
    enable = true;
    useBeanKeyTheme = true;
    settings = {
      conversion = {
        input_style = "roman_to_kana";
        type_backslash = false;
        type_half_space = true;
        punctuation_style = "period_and_comma";
        custom_input_tables = { };
      };
      learning.max_count = 65536;
      zenz.personalization = {
        base_ngram = "/beankey-test/base-ngram";
        personal_ngram = "/beankey-test/personal-ngram";
        alpha = 1.5;
      };
      lm_typo = {
        enabled = true;
        ngram = {
          prefix = "/beankey-test/typo-ngram";
          tokenizer = "/beankey-test/tokenizer.json";
          n = 5;
          discount = 0.75;
        };
      };
    };
  };
  disabled = evaluate { enable = false; };
  defaults = evaluate { enable = true; };
  config = enabled.config;
  fcitx5-addon = import ./fcitx5-addon.nix {
    inherit pkgs;
    daemon = packages.daemon;
  };
  configFileFor =
    config:
    if isLinux then
      config.xdg.configFile."beankey/config.toml".source
    else
      config.home.file."Library/Application Support/beanKey/config.toml".source;
  configFile = configFileFor config;
in
assert builtins.all (value: value.assertion) config.assertions;
assert builtins.all (value: value.assertion) disabled.config.assertions;
assert !(disabled.config.xdg.configFile ? "beankey/config.toml");
assert !(disabled.config.home.file ? "Library/Application Support/beanKey/config.toml");
assert
  !isLinux
  || (
    config.i18n.inputMethod.enable
    && config.i18n.inputMethod.type == "fcitx5"
    && builtins.elem fcitx5-addon config.i18n.inputMethod.fcitx5.addons
    && !(config.home.activation ? beanKeyInputMethod)
    && !(disabled.config.systemd.user.services ? fcitx5-daemon)
  );
assert
  isLinux
  || (
    builtins.elem packages.macos-input-method config.home.packages
    && config.home.activation ? beanKeyInputMethod
    && !config.i18n.inputMethod.enable
    && !(disabled.config.home.activation ? beanKeyInputMethod)
  );
pkgs.runCommand "beankey-home-module"
  {
    nativeBuildInputs = [ pkgs.python3 ];
  }
  ''
    python - ${configFile} ${configFileFor defaults.config} <<'PY'
    import sys
    import tomllib

    with open(sys.argv[1], "rb") as source:
        config = tomllib.load(source)
    assert config == {
        "conversion": {
            "input_style": "roman_to_kana",
            "type_backslash": False,
            "type_half_space": True,
            "punctuation_style": "period_and_comma",
            "custom_input_tables": {},
        },
        "learning": {"max_count": 65536},
        "zenz": {"personalization": {
            "base_ngram": "/beankey-test/base-ngram",
            "personal_ngram": "/beankey-test/personal-ngram",
            "alpha": 1.5,
        }},
        "lm_typo": {
            "enabled": True,
            "ngram": {
                "prefix": "/beankey-test/typo-ngram",
                "tokenizer": "/beankey-test/tokenizer.json",
                "n": 5,
                "discount": 0.75,
            },
        },
    }, config
    with open(sys.argv[2], "rb") as source:
        assert tomllib.load(source) == {}
    PY
    ${packages.daemon}/bin/beankey-daemon --check-config ${configFile}
    ${packages.daemon}/bin/beankey-daemon --check-config ${configFileFor defaults.config}
    ${pkgs.lib.optionalString isLinux ''
      grep -Fx 'Theme=beanKey' ${config.xdg.configFile.fcitx5.source}/conf/classicui.conf
    ''}
    ln -s ${configFile} "$out"
  ''
