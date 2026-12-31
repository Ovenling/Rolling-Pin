# Standalone checks use current Lua-capable Home Manager without changing package pins.
{
  system ? builtins.currentSystem,
}:
let
  flake = builtins.getFlake (toString ../..);
  pkgs = import flake.inputs.nixpkgs { inherit system; };
  inherit (pkgs) lib;
  homeManagerSource = builtins.fetchTree {
    type = "github";
    owner = "nix-community";
    repo = "home-manager";
    rev = "640725978b99076e18e069f6e7d2959124584f8f";
    narHash = "sha256-u4DIIZgznEGzByxXrxWCXK19VcMtTBmi/M9gZ7Jk9bM=";
  };
  homeManager = import (homeManagerSource + "/lib") { inherit lib; };
  mangoSource = builtins.fetchTree {
    type = "github";
    owner = "DreamMaoMao";
    repo = "mangowc";
    rev = "641c36fcbbe508c46f27b435d5a68d4e9b32f59f";
    narHash = "sha256-od6lK1KOquakP/GD17fGEm1ck5EMZa/s+jhmvGrRFzk=";
  };
  mangoModule = import (mangoSource + "/nix/hm-modules.nix") {
    packages.${system}.mango = pkgs.mango;
  };
  mkHome =
    modules:
    homeManager.homeManagerConfiguration {
      inherit pkgs;
      modules = [
        flake.homeManagerModules.default
        {
          home.username = "rolling-pin-check";
          home.homeDirectory = "/home/rolling-pin-check";
          home.stateVersion = "26.05";
          home.enableNixpkgsReleaseCheck = false;
        }
      ]
      ++ modules;
    };
  hyprland = {
    wayland.windowManager.hyprland = {
      enable = true;
      configType = "lua";
      systemd.enable = false;
      extraConfig = "rolling_pin_user_config = true";
    };
  };
  mango = {
    imports = [ mangoModule ];
    wayland.windowManager.mango = {
      enable = true;
      systemd.enable = false;
      extraConfig = "# existing Mango configuration\nanimations=1\n";
    };
  };
  enabled = mkHome [
    hyprland
    mango
    {
      services.rolling-pin = {
        enable = true;
        hyprland.enable = true;
        mango.enable = true;
      };
    }
  ];
  defaultHome = mkHome [ { services.rolling-pin.enable = true; } ];
  optOut = mkHome [
    hyprland
    mango
    { services.rolling-pin.enable = true; }
  ];
  disabled = mkHome [
    hyprland
    mango
    {
      services.rolling-pin = {
        hyprland.enable = true;
        mango.enable = true;
      };
    }
  ];
  absentMango = mkHome [
    {
      services.rolling-pin = {
        enable = true;
        mango.enable = true;
      };
    }
  ];
  disabledMango = mkHome [
    mangoModule
    {
      services.rolling-pin = {
        enable = true;
        mango.enable = true;
      };
    }
  ];
  disabledHyprland = mkHome [
    {
      services.rolling-pin = {
        enable = true;
        hyprland.enable = true;
      };
    }
  ];
  wrongHyprlandType = mkHome [
    {
      services.rolling-pin = {
        enable = true;
        hyprland.enable = true;
      };
      wayland.windowManager.hyprland = {
        enable = true;
        configType = "hyprlang";
        systemd.enable = false;
      };
    }
  ];
  succeeds = value: (builtins.tryEval (builtins.deepSeq value true)).success;
  expect = name: value: if value then true else throw "Layer-rule regression: ${name}";
  configFor = home: home.config.wayland.windowManager;
  untouched =
    home:
    (configFor home).hyprland.extraConfig == "rolling_pin_user_config = true"
    && (configFor home).mango.extraConfig == "# existing Mango configuration\nanimations=1\n";
  systemOptions =
    (flake.inputs.nixpkgs.lib.nixosSystem {
      inherit system;
      modules = [ flake.nixosModules.default ];
    }).options.services.rolling-pin;
  evaluation = builtins.all (value: value) [
    (expect "default without optional Mango module" (succeeds defaultHome.config.assertions))
    (expect "Hyprland opt-in default" (!defaultHome.config.services.rolling-pin.hyprland.enable))
    (expect "Mango opt-in default" (!defaultHome.config.services.rolling-pin.mango.enable))
    (expect "disabled integrations preserve configuration" (untouched optOut))
    (expect "disabled application preserves configuration" (untouched disabled))
    (expect "missing Mango module rejected" (!(succeeds absentMango.config.assertions)))
    (expect "disabled Mango rejected" (!(succeeds disabledMango.config.assertions)))
    (expect "disabled Hyprland rejected" (!(succeeds disabledHyprland.config.assertions)))
    (expect "Hyprlang rejected" (!(succeeds wrongHyprlandType.config.assertions)))
    (expect "NixOS has no Hyprland switch" (!(systemOptions ? hyprland)))
    (expect "NixOS has no Mango switch" (!(systemOptions ? mango)))
    (expect "existing module regressions evaluate" (
      succeeds flake.checks.${system}.module-evaluation.drvPath
    ))
  ];
  hyprlandConfig = enabled.config.xdg.configFile."hypr/hyprland.lua".text;
  mangoConfig = (configFor enabled).mango.extraConfig;
in
{
  inherit evaluation hyprlandConfig mangoConfig;
  syntaxCheck =
    assert evaluation;
    pkgs.runCommand "rolling-pin-compositor-rules"
      {
        nativeBuildInputs = [
          pkgs.lua
          pkgs.python3
        ];
      }
      ''
        cp ${pkgs.writeText "hyprland.lua" hyprlandConfig} hyprland.lua
        luac -p hyprland.lua
        lua ${./check-layer-rules.lua} hyprland.lua
        cp ${enabled.config.xdg.configFile."mango/config.conf".source} mango.conf
        python3 ${./check-mango-rules.py} mango.conf
        mkdir "$out"
        cp hyprland.lua mango.conf "$out/"
      '';
}
