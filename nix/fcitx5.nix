{
  addon,
  cfg,
  lib,
}:
{
  enable = lib.mkDefault true;
  type = lib.mkDefault "fcitx5";
  fcitx5 = {
    addons = [ addon ];
    settings.addons = lib.optionalAttrs cfg.useBeanKeyTheme {
      classicui.globalSection = {
        Font = lib.mkDefault "Sans 13";
        Theme = lib.mkDefault "beanKey";
        UseAccentColor = lib.mkDefault "False";
      };
    };
  };
}
