{
  lib,
  nodejs,
  python3,
  runCommand,
  app,
}:
let
  version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../LICENSE
      ../assets/icons
      ../browser-extension/build.py
      ../browser-extension/package.toml
      ../browser-extension/extension
      ../packaging/browser/identity.json
    ];
  };
  destination = "share/${app}/browser-extensions";
  package = runCommand "${app}-browser-extensions-${version}" { nativeBuildInputs = [ python3 ]; } ''
    python3 ${src}/browser-extension/build.py --out "$out/${destination}"
  '';
  tests = lib.fileset.toSource {
    root = ../.;
    fileset = ../tests/browser_extension.mjs;
  };
in
{
  inherit package;
  check =
    runCommand "${app}-browser-check"
      {
        nativeBuildInputs = [
          nodejs
          python3
        ];
      }
      ''
        cp -r ${src}/. .
        cp -r ${tests}/tests .
        node --test tests/browser_extension.mjs
        python3 ${../tests/browser_packages.py} ${package}/${destination} "${version}"
        touch "$out"
      '';
}
