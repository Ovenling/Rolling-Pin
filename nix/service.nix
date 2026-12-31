{ package, autostart }:
{
  Unit = {
    Description = "Rolling Pin image pins";
    PartOf = [ "graphical-session.target" ];
    After = [ "graphical-session.target" ];
    ConditionEnvironment = [
      "|WAYLAND_DISPLAY"
      "|DISPLAY"
      "XDG_RUNTIME_DIR"
    ];
  };
  Service = {
    Type = "simple";
    ExecStart = "${package}/bin/rolling-pind";
    ExecReload = "${package}/bin/rolling-pin reload";
    Restart = "on-failure";
    RestartSec = 1;
    UMask = "0077";
    LimitCORE = 0;
    NoNewPrivileges = true;
    ProtectSystem = "full";
    RestrictAddressFamilies = [
      "AF_UNIX"
      "AF_NETLINK"
    ];
  };
  Install.WantedBy = if autostart then [ "graphical-session.target" ] else [ ];
}
