{
  self,
  nixpkgs,
  home-manager,
  pkgs,
  system,
}:
let
  inherit (pkgs) lib;
  package = self.packages.${system}.default;
  representative = {
    globalShortcuts = {
      pinClipboard = [ "Ctrl+Alt+V" ];
      toggleVisibility = [
        "F6"
        "F7"
      ];
      restoreInteraction = [ ];
    };
    pin = {
      default_opacity = 0.8;
      minimum_opacity = 0.05;
      minimum_scale = 0.05;
      maximum_scale = 12.0;
      wheel_factor = 1.2;
      maximum_count = 32;
    };
    save = {
      directory = "xdg-pictures:Pins/{year}/{month}";
      filename = "Image_{date}_{time}.PNG";
      create_directory = false;
      file_mode = "0640";
    };
    limits = {
      maximum_image_megapixels = 64;
      maximum_image_dimension = 8192;
      maximum_image_memory_mib = 512;
    };
  };
  mkHome =
    options:
    home-manager.lib.homeManagerConfiguration {
      inherit pkgs;
      modules = [
        self.homeManagerModules.default
        {
          home.username = "rolling-pin-check";
          home.homeDirectory = "/home/rolling-pin-check";
          home.stateVersion = "26.05";
          home.enableNixpkgsReleaseCheck = false;
          services.rolling-pin = options;
        }
      ];
    };
  mkSystem =
    options:
    nixpkgs.lib.nixosSystem {
      inherit system;
      modules = [
        self.nixosModules.default
        {
          boot.isContainer = true;
          system.stateVersion = "26.05";
          services.rolling-pin = options;
        }
      ];
    };
  home =
    (mkHome {
      enable = true;
      settings = representative;
    }).config;
  nixos =
    (mkSystem {
      enable = true;
      settings = representative;
    }).config;
  disabledHome = (mkHome { }).config;
  disabledSystem = (mkSystem { }).config;
  manualHome =
    (mkHome {
      enable = true;
      autostart = false;
    }).config;
  manualSystem =
    (mkSystem {
      enable = true;
      autostart = false;
    }).config;
  # A different derivation proves package selection reaches the unit and PATH.
  customPackage = package.overrideAttrs (_: {
    pname = "rolling-pin-override-check";
  });
  customHome =
    (mkHome {
      enable = true;
      package = customPackage;
      browser.enable = true;
      browser.chromeExtensionId = chromeId;
    }).config;
  customSystem =
    (mkSystem {
      enable = true;
      package = customPackage;
      browser.enable = true;
    }).config;
  firefoxHost = ".mozilla/native-messaging-hosts/ing.ovenl.rolling_pin.json";
  chromeHost = "google-chrome/NativeMessagingHosts/ing.ovenl.rolling_pin.json";
  chromeId = "abcdefghijklmnopabcdefghijklmnop";
  chromeManifest = builtins.fromJSON (
    builtins.unsafeDiscardStringContext customHome.xdg.configFile.${chromeHost}.text
  );
  firefoxOnlyHome =
    (mkHome {
      enable = true;
      browser.enable = true;
      browser.chromeExtensionId = null;
    }).config;
  inactiveBrowserHome =
    (mkHome {
      enable = true;
      browser.chromeExtensionId = chromeId;
    }).config;
  disabledBrowserHome =
    (mkHome {
      browser.enable = true;
      browser.chromeExtensionId = chromeId;
    }).config;
  disabledBrowserSystem = (mkSystem { browser.enable = true; }).config;
  homeFile = home.xdg.configFile."ing.ovenl.rolling_pin/config.nix.toml".source;
  systemFile = nixos.environment.etc."xdg/ing.ovenl.rolling_pin/config.nix.toml".source;
  homeService = home.systemd.user.services."ing.ovenl.rolling_pin";
  systemService = nixos.systemd.user.services."ing.ovenl.rolling_pin";
  succeeds = value: (builtins.tryEval (builtins.deepSeq value true)).success;
  accepts =
    settings:
    succeeds
      (mkHome {
        enable = true;
        inherit settings;
      }).config.services.rolling-pin.settings;
  assertionsHold = config: lib.all (entry: entry.assertion) config.assertions;
  evaluated =
    assert package.drvPath == self.packages.${system}.rolling-pin.drvPath;
    assert self.apps.${system}.default.program == "${package}/bin/rolling-pin";
    assert self.apps.${system}.rolling-pin.program == self.apps.${system}.default.program;
    assert assertionsHold home;
    assert assertionsHold nixos;
    assert lib.elem package home.home.packages;
    assert lib.elem package nixos.environment.systemPackages;
    assert !(disabledHome.xdg.configFile ? "ing.ovenl.rolling_pin/config.nix.toml");
    assert !(disabledHome.systemd.user.services ? "ing.ovenl.rolling_pin");
    assert !(disabledSystem.environment.etc ? "xdg/ing.ovenl.rolling_pin/config.nix.toml");
    assert !(disabledSystem.systemd.user.services ? "ing.ovenl.rolling_pin");
    assert !(home.home.file ? ${firefoxHost});
    assert nixos.programs.firefox.nativeMessagingHosts.packages == [ ];
    assert !(disabledBrowserHome.home.file ? ${firefoxHost});
    assert !(disabledBrowserHome.xdg.configFile ? ${chromeHost});
    assert !(inactiveBrowserHome.xdg.configFile ? ${chromeHost});
    assert firefoxOnlyHome.home.file ? ${firefoxHost};
    assert !(firefoxOnlyHome.xdg.configFile ? ${chromeHost});
    assert chromeManifest.name == "ing.ovenl.rolling_pin";
    assert chromeManifest.type == "stdio";
    assert chromeManifest.path == "${customPackage}/bin/rolling-pin-browser-host";
    assert chromeManifest.allowed_origins == [ "chrome-extension://${chromeId}/" ];
    assert !(chromeManifest ? allowed_extensions);
    assert
      !(succeeds
        (mkHome { browser.chromeExtensionId = "*"; }).config.services.rolling-pin.browser.chromeExtensionId
      );
    assert disabledBrowserSystem.programs.firefox.nativeMessagingHosts.packages == [ ];
    assert toString homeService.Service.ExecStart == "${package}/bin/rolling-pind";
    assert homeService.Service.ExecReload == "${package}/bin/rolling-pin reload";
    assert lib.all (
      name: toString homeService.Service.${name} == toString systemService.serviceConfig.${name}
    ) (builtins.attrNames systemService.serviceConfig);
    assert homeService.Unit.After == [ "graphical-session.target" ];
    assert homeService.Unit.PartOf == [ "graphical-session.target" ];
    assert
      homeService.Unit.ConditionEnvironment == [
        "|WAYLAND_DISPLAY"
        "|DISPLAY"
        "XDG_RUNTIME_DIR"
      ];
    assert systemService.after == homeService.Unit.After;
    assert systemService.partOf == homeService.Unit.PartOf;
    assert systemService.unitConfig.ConditionEnvironment == homeService.Unit.ConditionEnvironment;
    assert homeService.Install.WantedBy == [ "graphical-session.target" ];
    assert systemService.wantedBy == homeService.Install.WantedBy;
    assert homeService.Unit.X-Reload-Triggers == [ homeFile ];
    assert systemService.reloadTriggers == [ systemFile ];
    assert manualHome.systemd.user.services."ing.ovenl.rolling_pin".Install.WantedBy == [ ];
    assert manualSystem.systemd.user.services."ing.ovenl.rolling_pin".wantedBy == [ ];
    assert lib.elem customPackage customHome.home.packages;
    assert lib.elem customPackage customSystem.environment.systemPackages;
    assert
      toString customHome.home.file.${firefoxHost}.source
      == "${customPackage}/lib/mozilla/native-messaging-hosts/ing.ovenl.rolling_pin.json";
    assert customSystem.programs.firefox.nativeMessagingHosts.packages == [ customPackage ];
    assert !customSystem.programs.firefox.enable;
    assert
      toString customHome.systemd.user.services."ing.ovenl.rolling_pin".Service.ExecStart
      == "${customPackage}/bin/rolling-pind";
    assert
      customSystem.systemd.user.services."ing.ovenl.rolling_pin".serviceConfig.ExecReload
      == "${customPackage}/bin/rolling-pin reload";
    assert !(accepts { pin.maximum_count = 0; });
    assert !(accepts { pin.minimum_opacity = 0.001; });
    assert !(accepts { pin.wheel_factor = 1.0; });
    assert !(accepts { limits.maximum_image_dimension = 1000001; });
    assert !(accepts { save.file_mode = "0755"; });
    assert !(accepts { save.directory = "xdg-pictures:../Pins"; });
    assert !(accepts { save.filename = "Image_{unknown}.png"; });
    assert !(accepts { pin.unknown = true; });
    assert
      !(accepts {
        pin.default_opacity = 0.1;
        pin.minimum_opacity = 0.2;
      });
    assert
      !(accepts {
        pin.minimum_scale = 0.5;
        pin.maximum_scale = 0.25;
      });
    # An omitted value can come from a lower layer, so validate relationships
    # here only when both sides are explicitly specified.
    assert accepts { pin.default_opacity = 0.05; };
    true;
  defaultFile =
    (mkHome { enable = true; }).config.xdg.configFile."ing.ovenl.rolling_pin/config.nix.toml".source;
  partialFile =
    (mkHome {
      enable = true;
      settings.pin.minimum_opacity = 0.05;
    }).config.xdg.configFile."ing.ovenl.rolling_pin/config.nix.toml".source;
  inheritedSystemFile =
    (mkSystem {
      enable = true;
      settings.pin = {
        minimum_opacity = 0.05;
        maximum_count = 31;
      };
    }).config.environment.etc."xdg/ing.ovenl.rolling_pin/config.nix.toml".source;
  inheritedHomeFile =
    (mkHome {
      enable = true;
      settings.pin.default_opacity = 0.06;
    }).config.xdg.configFile."ing.ovenl.rolling_pin/config.nix.toml".source;
  coexist =
    (nixpkgs.lib.nixosSystem {
      inherit system;
      modules = [
        self.nixosModules.rolling-pin
        home-manager.nixosModules.home-manager
        {
          boot.isContainer = true;
          system.stateVersion = "26.05";
          users.users.rolling-pin-check.isNormalUser = true;
          services.rolling-pin = {
            enable = true;
            settings.pin.minimum_opacity = 0.05;
          };
          home-manager.useGlobalPkgs = true;
          home-manager.users.rolling-pin-check = {
            imports = [ self.homeManagerModules.rolling-pin ];
            home.stateVersion = "26.05";
            home.enableNixpkgsReleaseCheck = false;
            services.rolling-pin = {
              enable = true;
              settings.pin.maximum_count = 31;
            };
          };
        }
      ];
    }).config;
  coexistHome = coexist.home-manager.users.rolling-pin-check;
  homeUnit = home.xdg.configFile."systemd/user/ing.ovenl.rolling_pin.service".source;
  systemUnit =
    pkgs.writeTextDir "ing.ovenl.rolling_pin.service"
      nixos.systemd.user.units."ing.ovenl.rolling_pin.service".text;
in
{
  module-evaluation =
    assert evaluated;
    assert
      coexistHome.systemd.user.services."ing.ovenl.rolling_pin".Unit.X-Reload-Triggers == [
        coexistHome.xdg.configFile."ing.ovenl.rolling_pin/config.nix.toml".source
        coexist.environment.etc."xdg/ing.ovenl.rolling_pin/config.nix.toml".source
      ];
    pkgs.runCommand "rolling-pin-module-evaluation" { } ''
      touch "$out"
    '';
  module-config =
    pkgs.runCommand "rolling-pin-module-config"
      {
        nativeBuildInputs = [
          package
          pkgs.python3
        ];
      }
      ''
        rolling-pin config check --file ${homeFile} --print > home.toml
        rolling-pin config check --file ${systemFile} --print > system.toml
        rolling-pin config check --file ${defaultFile} --print > defaults.toml
        rolling-pin config check --file ${../../examples/config.example.toml} --print > example.toml
        cmp home.toml system.toml
        cmp defaults.toml example.toml
        mkdir -p system/ing.ovenl.rolling_pin user/ing.ovenl.rolling_pin
        cp ${inheritedSystemFile} system/ing.ovenl.rolling_pin/config.nix.toml
        cp ${inheritedHomeFile} user/ing.ovenl.rolling_pin/config.nix.toml
        export XDG_CONFIG_DIRS="$PWD/system" XDG_CONFIG_HOME="$PWD/user"
        rolling-pin config check --print > inherited.toml
        cat > user/ing.ovenl.rolling_pin/config.toml <<'TOML'
        schema_version = 1
        [pin]
        maximum_count = 7
        TOML
        rolling-pin config check --print > local.toml
        python3 - ${homeFile} ${defaultFile} ${partialFile} <<'PY'
        import sys
        import tomllib
        from pathlib import Path

        rendered, defaults, partial = [tomllib.loads(Path(path).read_text()) for path in sys.argv[1:]]
        assert rendered == {
            "global_shortcuts": {
                "pin_clipboard": ["Ctrl+Alt+V"],
                "toggle_visibility": ["F6", "F7"],
                "restore_interaction": [],
            },
            "schema_version": 1,
            "pin": {
                "default_opacity": 0.8, "minimum_opacity": 0.05,
                "minimum_scale": 0.05, "maximum_scale": 12.0,
                "wheel_factor": 1.2, "maximum_count": 32,
            },
            "save": {
                "directory": "xdg-pictures:Pins/{year}/{month}",
                "filename": "Image_{date}_{time}.PNG",
                "create_directory": False, "file_mode": "0640",
            },
            "limits": {
                "maximum_image_megapixels": 64, "maximum_image_dimension": 8192,
                "maximum_image_memory_mib": 512,
            },
        }, rendered
        assert defaults == {"schema_version": 1}, defaults
        assert partial == {"schema_version": 1, "pin": {"minimum_opacity": 0.05}}, partial
        inherited = tomllib.loads(Path("inherited.toml").read_text())
        assert inherited["pin"]["minimum_opacity"] == 0.05, inherited
        assert inherited["pin"]["default_opacity"] == 0.06, inherited
        assert inherited["pin"]["maximum_count"] == 31, inherited
        local = tomllib.loads(Path("local.toml").read_text())
        assert local["pin"]["minimum_opacity"] == 0.05, local
        assert local["pin"]["default_opacity"] == 0.06, local
        assert local["pin"]["maximum_count"] == 7, local
        PY
        mkdir "$out"
        cp ${homeFile} "$out/home.nix.toml"
        cp ${systemFile} "$out/system.nix.toml"
        cp ${defaultFile} "$out/defaults.nix.toml"
        cp ${partialFile} "$out/partial.nix.toml"
        cp inherited.toml local.toml "$out/"
      '';
  module-service =
    pkgs.runCommand "rolling-pin-module-service"
      {
        nativeBuildInputs = [ pkgs.systemd ];
      }
      ''
                mkdir -p "$TMPDIR/runtime" "$TMPDIR/config" home system
                chmod 700 "$TMPDIR/runtime"
                export XDG_RUNTIME_DIR="$TMPDIR/runtime" XDG_CONFIG_HOME="$TMPDIR/config"
        export SYSTEMD_UNIT_PATH="${pkgs.systemd}/example/systemd/user"
                cp ${homeUnit} home/ing.ovenl.rolling_pin.service
                cp ${systemUnit}/ing.ovenl.rolling_pin.service system/ing.ovenl.rolling_pin.service
        systemd-analyze --user --man=no verify "$PWD/home/ing.ovenl.rolling_pin.service"
        systemd-analyze --user --man=no verify "$PWD/system/ing.ovenl.rolling_pin.service"
                mkdir "$out"
                cp home/ing.ovenl.rolling_pin.service "$out/home.service"
                cp system/ing.ovenl.rolling_pin.service "$out/system.service"
      '';
}
