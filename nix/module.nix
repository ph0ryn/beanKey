{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.beanKey;
  packages = self.packages.${pkgs.stdenv.hostPlatform.system};
  settings = import ./settings.nix {
    inherit
      cfg
      lib
      pkgs
      ;
    daemon = packages.daemon;
  };
  # The addon links the user's Fcitx5 C++ ABI, while the daemon comes from the
  # flake's fixed nixpkgs and Cachix cache.
  fcitx5-addon = import ./fcitx5-addon.nix {
    inherit pkgs;
    daemon = packages.daemon;
  };
in
{
  options.programs.beanKey = settings.options;
  config = lib.mkIf cfg.enable {
    i18n.inputMethod = import ./fcitx5.nix {
      inherit cfg lib;
      addon = fcitx5-addon;
    };
    environment.systemPackages = [ packages.daemon ];
    environment.etc."beankey/config.toml".source = settings.configFile;
  };
}
