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
  toml = (pkgs.formats.toml { }).generate "rolling-pin-config.nix.toml" (schema.toToml cfg.settings);
  service = import ./service.nix { inherit (cfg) package autostart; };
in
{
  imports = [ (import ./common.nix flake) ];

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];
    programs.firefox.nativeMessagingHosts.packages = lib.mkIf cfg.browser.enable [ cfg.package ];
    environment.etc."xdg/ing.ovenl.rolling_pin/config.nix.toml".source = toml;
    systemd.user.services."ing.ovenl.rolling_pin" = {
      description = service.Unit.Description;
      partOf = service.Unit.PartOf;
      after = service.Unit.After;
      unitConfig.ConditionEnvironment = service.Unit.ConditionEnvironment;
      serviceConfig = service.Service;
      wantedBy = service.Install.WantedBy;
      reloadTriggers = [ toml ];
    };
  };
}
