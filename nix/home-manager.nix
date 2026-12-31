flake:
args@{
  config,
  lib,
  pkgs,
  options,
  ...
}:
let
  cfg = config.services.rolling-pin;
  firefoxHost = import ./firefox-host.nix;
  browserIdentity = builtins.fromJSON (builtins.readFile ../packaging/browser/identity.json);
  hasHyprland = options ? wayland.windowManager.hyprland.extraConfig;
  hasMango = options ? wayland.windowManager.mango.extraConfig;
  schema = import ./settings.nix { inherit lib; };
  toml = (pkgs.formats.toml { }).generate "rolling-pin-config.nix.toml" (schema.toToml cfg.settings);
  service = import ./service.nix { inherit (cfg) package autostart; };
  osConfig = args.osConfig or null;
  # This unit shadows the NixOS unit when both modules are enabled. Watch its
  # configuration too, so inherited system settings still trigger a reload.
  systemConfig = lib.optional (
    osConfig != null && (osConfig.services.rolling-pin.enable or false)
  ) osConfig.environment.etc."xdg/ing.ovenl.rolling_pin/config.nix.toml".source;
in
{
  imports = [ (import ./common.nix flake) ];

  options.services.rolling-pin = {
    browser.chromeExtensionId = lib.mkOption {
      type = lib.types.nullOr (lib.types.strMatching "[a-p]{32}");
      default = browserIdentity.chromeId;
      description = ''
        Exact Chrome ID for Pin with Rolling Pin. Set this for an unpacked
        extension. With browser.enable, null registers Firefox alone.
      '';
    };
    hyprland.enable = lib.mkEnableOption "Hyprland Lua layer rules for Rolling Pin";
    mango.enable = lib.mkEnableOption "Mango layer rules for Rolling Pin";
  };

  config = lib.mkIf cfg.enable {
    assertions =
      lib.optionals cfg.hyprland.enable [
        {
          assertion = hasHyprland && config.wayland.windowManager.hyprland.enable;
          message = "services.rolling-pin.hyprland.enable requires Home Manager's Hyprland module to be imported and enabled.";
        }
        {
          assertion = hasHyprland && (config.wayland.windowManager.hyprland.configType or null) == "lua";
          message = "services.rolling-pin.hyprland.enable requires a Lua-capable Home Manager Hyprland module and wayland.windowManager.hyprland.configType = \"lua\".";
        }
      ]
      ++ lib.optionals cfg.mango.enable [
        {
          assertion = hasMango && config.wayland.windowManager.mango.enable;
          message = "services.rolling-pin.mango.enable requires Mango's Home Manager module to be imported and enabled.";
        }
      ];
    wayland.windowManager =
      lib.optionalAttrs hasHyprland {
        hyprland.extraConfig = lib.mkIf cfg.hyprland.enable (
          lib.mkAfter (builtins.readFile ./hyprland-layer-rules.lua)
        );
      }
      // lib.optionalAttrs hasMango {
        mango.extraConfig = lib.mkIf cfg.mango.enable (
          lib.mkAfter (builtins.readFile ./mango-layer-rules.conf)
        );
      };
    home.packages = [ cfg.package ];
    home.file.${firefoxHost.homePath} = lib.mkIf cfg.browser.enable {
      source = "${cfg.package}/${firefoxHost.relativePath}";
    };
    xdg.configFile."google-chrome/NativeMessagingHosts/${browserIdentity.host}.json" =
      lib.mkIf (cfg.browser.enable && cfg.browser.chromeExtensionId != null)
        {
          text = builtins.toJSON {
            name = browserIdentity.host;
            description = "Pin with Rolling Pin";
            path = "${cfg.package}/bin/rolling-pin-browser-host";
            type = "stdio";
            allowed_origins = [ "chrome-extension://${cfg.browser.chromeExtensionId}/" ];
          };
        };
    xdg.configFile."ing.ovenl.rolling_pin/config.nix.toml".source = toml;
    systemd.user.services."ing.ovenl.rolling_pin" = service // {
      Unit = service.Unit // {
        X-Reload-Triggers = [ toml ] ++ systemConfig;
      };
    };
  };
}
