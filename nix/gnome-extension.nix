{ lib, stdenvNoCC }:
stdenvNoCC.mkDerivation {
  pname = "gnome-shell-extension-rolling-pin";
  inherit ((builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package) version;
  src = ../gnome/extension;
  dontBuild = true;
  installPhase = ''
    runHook preInstall
    destination="$out/share/gnome-shell/extensions/ing.ovenl.rolling_pin"
    mkdir -p "$destination"
    cp metadata.json *.js "$destination/"
    runHook postInstall
  '';
  passthru.extensionUuid = "ing.ovenl.rolling_pin";
  meta = {
    description = "Optional native GNOME window policy for Rolling Pin";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
  };
}
