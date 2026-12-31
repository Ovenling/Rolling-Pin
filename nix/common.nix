flake:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.rolling-pin;
  schema = import ./settings.nix { inherit lib; };
in
{
  options.services.rolling-pin = {
    enable = lib.mkEnableOption "Rolling Pin image pins and its X11 and Wayland user service";
    browser.enable = lib.mkEnableOption "native messaging registration for Pin with Rolling Pin";
    package = lib.mkOption {
      type = lib.types.package;
      default = flake.packages.${pkgs.stdenv.hostPlatform.system}.rolling-pin;
      defaultText = lib.literalExpression "inputs.rolling-pin.packages.\${pkgs.stdenv.hostPlatform.system}.rolling-pin";
      description = "Rolling Pin package used by the client and user service.";
    };
    autostart = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Start the daemon with graphical-session.target. The compositor session
        must import DISPLAY or WAYLAND_DISPLAY, plus XDG_RUNTIME_DIR, into the systemd user
        manager. When disabled, the unit remains available for manual startup
        and image commands can still start the daemon on demand.
      '';
    };
    settings = lib.mkOption {
      type = schema.settingsType;
      default = { };
      example = {
        pin.minimum_opacity = 0.05;
      };
      description = ''
        Rolling Pin settings using the same names as examples/config.example.toml.
        Unset values inherit lower configuration layers and application defaults.
        The module writes config.nix.toml with schema_version = 1 automatically;
        a config.toml in the same directory takes precedence.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = schema.settingsAssertions cfg.settings;
  };
}
