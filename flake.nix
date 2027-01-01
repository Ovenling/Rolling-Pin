{
  description = "Rolling Pin";
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/83199d0d373dd3ac2b9a1996b1d0263f76ab7a4c";
    crane.url = "github:ipetkov/crane";
    home-manager = {
      url = "github:nix-community/home-manager/release-26.05";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };
  outputs =
    {
      self,
      nixpkgs,
      crane,
      home-manager,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      eachSystem = nixpkgs.lib.genAttrs systems;
    in
    {
      packages = eachSystem (
        system:
        let
          pkgs = import nixpkgs { inherit system; };
        in
        rec {
          rolling-pin = pkgs.callPackage ./nix/package.nix {
            appRevision = self.shortRev or self.dirtyShortRev or "Local build";
            craneLib = crane.mkLib pkgs;
          };
          browser-extensions =
            (pkgs.callPackage ./nix/browser-extensions.nix { app = "rolling-pin"; }).package;
          firefox-extension = pkgs.callPackage ./nix/firefox-extension.nix {
            browserExtensions = browser-extensions;
          };
          gnome-shell-extension-rolling-pin = pkgs.callPackage ./nix/gnome-extension.nix { };
          rolling-pin-gnome = pkgs.callPackage ./nix/package.nix {
            appRevision = self.shortRev or self.dirtyShortRev or "Local build";
            craneLib = crane.mkLib pkgs;
            withGnome = true;
            gnomeExtension = gnome-shell-extension-rolling-pin;
          };
          default = rolling-pin;
        }
      );
      apps = eachSystem (system: {
        rolling-pin = {
          type = "app";
          program = "${self.packages.${system}.rolling-pin}/bin/rolling-pin";
          meta.description = "Pin an image on the desktop";
        };
        default = self.apps.${system}.rolling-pin;
        rolling-pind = {
          type = "app";
          program = "${self.packages.${system}.default}/bin/rolling-pind";
        };
      });
      homeManagerModules = {
        rolling-pin = import ./nix/home-manager.nix self;
        default = self.homeManagerModules.rolling-pin;
      };
      nixosModules = {
        rolling-pin = import ./nix/nixos.nix self;
        default = self.nixosModules.rolling-pin;
      };
      checks = eachSystem (
        system:
        let
          pkgs = import nixpkgs { inherit system; };
          browserExtensions = pkgs.callPackage ./nix/browser-extensions.nix { app = "rolling-pin"; };
        in
        {
          package = self.packages.${system}.default;
          browser = browserExtensions.check;
          firefox-extension =
            pkgs.runCommand "rolling-pin-firefox-extension-check" { nativeBuildInputs = [ pkgs.python3 ]; }
              ''
                extension=${self.packages.${system}.firefox-extension}/share/rolling-pin/firefox
                package=${self.packages.${system}.rolling-pin}
                test -x "$package/bin/rolling-pin-browser-host"
                python3 - "$extension" "$package" <<'PY'
                import json
                import sys
                from pathlib import Path
                from zipfile import ZipFile

                extension, package = map(Path, sys.argv[1:])
                manifest = json.loads((extension / "extension/manifest.json").read_bytes())
                with ZipFile(extension / "ing.ovenl.rolling_pin.xpi") as archive:
                    assert json.loads(archive.read("manifest.json")) == manifest
                host = json.loads(
                    (package / "lib/mozilla/native-messaging-hosts/ing.ovenl.rolling_pin.json").read_bytes()
                )
                assert host["name"] == "ing.ovenl.rolling_pin"
                assert host["type"] == "stdio"
                assert host["path"] == str(package / "bin/rolling-pin-browser-host")
                assert host["allowed_extensions"] == [manifest["browser_specific_settings"]["gecko"]["id"]]
                PY
                touch "$out"
              '';
          gnome-package-separation =
            pkgs.runCommand "rolling-pin-gnome-package-separation"
              {
                nativeBuildInputs = [
                  pkgs.binutils
                  pkgs.gnugrep
                ];
              }
              ''
                base=${self.packages.${system}.rolling-pin}
                gnome=${self.packages.${system}.rolling-pin-gnome}
                test ! -e "$base/share/gnome-shell/extensions"
                test -f "$gnome/share/gnome-shell/extensions/ing.ovenl.rolling_pin/metadata.json"
                # rolling-pind loads the implementation from the private application library.
                bridge=ing.ovenl.rolling_pin.bridge1
                strings "$base/lib/librolling_pin_app.so" > base-strings
                strings "$gnome/lib/librolling_pin_app.so" > gnome-strings
                if grep -Fq "$bridge" base-strings; then
                  echo 'GNOME bridge code leaked into the default application library' >&2
                  exit 1
                fi
                if ! grep -Fq "$bridge" gnome-strings; then
                  echo 'GNOME bridge missing from the GNOME application library' >&2
                  exit 1
                fi
                mkdir "$out"
              '';
        }
        // import ./tests/nix/modules.nix {
          inherit
            self
            nixpkgs
            home-manager
            pkgs
            system
            ;
        }
      );
    };
}
