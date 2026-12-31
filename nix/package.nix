{
  appRevision ? "Local build",
  lib,
  craneLib,
  callPackage,
  pkg-config,
  makeWrapper,
  coreutils,
  wl-clipboard,
  wayland,
  libxkbcommon,
  libx11,
  libxcb,
  libxcursor,
  libxi,
  libxrandr,
  libxrender,
  libxfixes,
  vulkan-loader,
  makeFontsConf,
  dejavu_fonts,
  withGnome ? false,
  gnomeExtension ? null,
}:
assert withGnome -> gnomeExtension != null;
let
  desktopLibraries = [ wayland libxkbcommon libx11 libxcb libxcursor libxi libxrandr libxrender libxfixes vulkan-loader ];
  firefoxHost = import ./firefox-host.nix;
  src = lib.cleanSourceWith {
    src = ../.;
    name = "rolling-pin-source";
    filter =
      path: type:
      let
        relative = lib.removePrefix (toString ../. + "/") (toString path);
        root = builtins.head (lib.splitString "/" relative);
      in
      lib.elem relative [
        "assets"
        "assets/fonts"
        "assets/fonts/lucide"
        "assets/fonts/lucide/actions.ttf"
        "assets/fonts/lucide/LICENSE"
        "assets/fonts/inter"
        "assets/fonts/inter/Inter-Regular.ttf"
        "assets/fonts/inter/Inter-SemiBold.ttf"
        "assets/fonts/inter/LICENSE.txt"
        "assets/icons"
        "assets/icons/32x32"
        "assets/icons/32x32/ing.ovenl.rolling_pin.png"
        "assets/icons/512x512"
        "assets/icons/512x512/ing.ovenl.rolling_pin.png"
        "packaging"
        "packaging/browser"
        "packaging/browser/identity.json"
      ]
      || (
        lib.elem root [
          "Cargo.toml"
          "Cargo.lock"
          "crates"
        ]
        && (
          craneLib.filterCargoSources path type
          || relative == "crates/rolling-pin-image/src/avif.c"
          || relative == "crates/rolling-pin/src/pins/scale.wgsl"
          || lib.hasPrefix "crates/rolling-pin/tests/fixtures/image-formats/" relative
        )
      );
  };
  commonArgs = {
    cargoVendorDir = craneLib.vendorCargoDeps {
      cargoLock = ../Cargo.lock;
      outputHashes = {
        "git+https://github.com/Ovenling/ovenling-crossplatform?rev=1ccfcadf7a7da1317c8a8bf109ac231cf66e011c#1ccfcadf7a7da1317c8a8bf109ac231cf66e011c" = "sha256-YiF5bthinMS3JfK9g20PgO2c+CmsXZZglKb2+mGg5SU=";
        "git+https://github.com/Ovenling/ovenling-hotkeys?rev=b6ff4d7caf80a61c8f5fcc870fb89a9bf6d83372#b6ff4d7caf80a61c8f5fcc870fb89a9bf6d83372" = "sha256-XqGus5LK+OjI97H4B7xz0lR85F2cM6CTsrgd9oJ6+MA=";
        "git+https://github.com/Ovenling/ovenling-ui?rev=2306c9b9c40fcc01250957ca27e998cb21bf7473#2306c9b9c40fcc01250957ca27e998cb21bf7473" = "sha256-7pMTu7QgDqytSXZW42qZS3yO9aRPcrQ9jozoZPfFd7k=";
      };
    };
    inherit src;
    pname = if withGnome then "rolling-pin-gnome" else "rolling-pin";
    inherit ((builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package) version;
    env.CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16";
    cargoExtraArgs =
      "--locked --offline --workspace" + lib.optionalString withGnome " --features rolling-pin/gnome";
    cargoTestCommand = "cargo test";
    nativeBuildInputs = [
      pkg-config
      makeWrapper
    ];
    buildInputs = [
      (callPackage ./avif.nix { })
      wayland
      libxkbcommon
    ];
    strictDeps = true;
    doCheck = true;
  };
in
craneLib.buildPackage (
  commonArgs
  // {
    OVENLING_REVISION = appRevision;
    cargoArtifacts = craneLib.buildDepsOnly commonArgs;
    env = commonArgs.env // {
      # Both Linux backends load these at runtime, including during cargo test.
      LD_LIBRARY_PATH = lib.makeLibraryPath desktopLibraries;
      # Supply a font in the build sandbox without overriding the user's desktop.
      FONTCONFIG_FILE = "${makeFontsConf { fontDirectories = [ dejavu_fonts ]; }}";
    };
    postInstall = ''
      install -Dm644 ${../packaging/desktop/ing.ovenl.rolling_pin.settings.desktop} "$out/share/applications/ing.ovenl.rolling_pin.settings.desktop"
      wrapProgram "$out/bin/rolling-pin" \
        --prefix PATH : "${
          lib.makeBinPath [
            wl-clipboard
            coreutils
          ]
        }"
      wrapProgram "$out/bin/rolling-pind" \
        --prefix PATH : "${
          lib.makeBinPath [
            wl-clipboard
            coreutils
          ]
        }" \
        --prefix LD_LIBRARY_PATH : "${
          lib.makeLibraryPath desktopLibraries
        }"
      test -s "$out/lib/librolling_pin_app.so"
      test -x "$out/bin/rolling-pin-browser-host"
      mkdir -p "$(dirname "$out/${firefoxHost.relativePath}")"
      cat > "$out/${firefoxHost.relativePath}" <<EOF
      ${builtins.toJSON (firefoxHost.manifest "$out/bin/rolling-pin-browser-host")}
      EOF
      install -Dm444 ${../examples/config.example.toml} "$out/share/doc/rolling-pin/config.example.toml"
      install -Dm444 ${../LICENSE} "$out/share/licenses/rolling-pin/LICENSE"
      install -Dm444 ${../packaging/THIRD-PARTY-NOTICES.txt} "$out/share/licenses/rolling-pin/THIRD-PARTY-NOTICES.txt"
      install -Dm444 ${../packaging/systemd/ing.ovenl.rolling_pin.service} "$out/lib/systemd/user/ing.ovenl.rolling_pin.service"
      for size in 16 32 512; do
        install -Dm444 "${../assets/icons}/''${size}x''${size}/ing.ovenl.rolling_pin.png" \
          "$out/share/icons/hicolor/''${size}x''${size}/apps/ing.ovenl.rolling_pin.png"
      done
      substituteInPlace "$out/lib/systemd/user/ing.ovenl.rolling_pin.service" \
        --replace-fail 'ExecStart=/usr/bin/rolling-pind' "ExecStart=$out/bin/rolling-pind" \
        --replace-fail 'ExecReload=/usr/bin/rolling-pin reload' "ExecReload=$out/bin/rolling-pin reload"
    ''
    + lib.optionalString withGnome ''
      mkdir -p "$out/share/gnome-shell/extensions"
      ln -s ${gnomeExtension}/share/gnome-shell/extensions/ing.ovenl.rolling_pin \
        "$out/share/gnome-shell/extensions/ing.ovenl.rolling_pin"
    '';
    passthru = {
      inherit withGnome;
    }
    // lib.optionalAttrs withGnome { inherit gnomeExtension; };
    meta = {
      description = "Independent floating image pins for X11 and Wayland";
      license = lib.licenses.mit;
      mainProgram = "rolling-pin";
      platforms = lib.platforms.linux;
    };
  }
)
