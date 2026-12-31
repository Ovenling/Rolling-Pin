{ pkgs, ... }:
{
  # Keep the toolchain from the packaging nixpkgs pin; rust-toolchain.toml
  # continues to declare 1.95.0 for developers who use rustup.
  packages = with pkgs; [
    cargo
    clippy
    rustc
    rustfmt
    wayland-scanner
    python3
    nodejs
    grim
    xorg-server
    xauth
    xwininfo
    xdotool
    xclip
    xrandr
    imagemagick
    wl-clipboard
    dbus
    wayland-utils
    bubblewrap
    gjs
    glib
    # Native qualification uses private nested/headless compositor sessions.
    # GNOME is included to check its protocol compatibility as well.
    sway
    niri
    mango # MangoWC
    labwc
    wayfire
    gnome-shell
    mutter
    kdePackages.kwin
    kdePackages.plasma-workspace
    kdePackages.plasma-desktop
    kdePackages.kactivitymanagerd
    # These were inherited from the package through mkShell.inputsFrom.
    pkg-config
    installShellFiles
    makeWrapper
    wayland
    libxkbcommon
    (pkgs.callPackage ./nix/avif.nix { })
  ];
  # The synthetic shell output contains spaces in this checkout path.
  env.NIX_NO_SELF_RPATH = "1";
  # The menu and pin tests dynamically load native window libraries in the development shell.
  env.LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (with pkgs; [ wayland libxkbcommon libx11 libxcb libxcursor libxi libxrandr libxrender libxfixes vulkan-loader ]);
  # Keep font selection reproducible for tests, including the minimal MangoWC guest.
  env.ROLLING_PIN_TEST_FONTCONFIG_FILE = "${pkgs.makeFontsConf {
    fontDirectories = [ pkgs.dejavu_fonts ];
  }}";
  # Only the private native harness uses this to select software EGL on hosts
  # whose active desktop uses a different driver (for example NVIDIA).
  env.ROLLING_PIN_TEST_MESA = "${pkgs.mesa}";
  env.ROLLING_PIN_TEST_PLASMA_DESKTOP = "${pkgs.kdePackages.plasma-desktop}";
  env.ROLLING_PIN_TEST_KACTIVITYMANAGERD = "${pkgs.kdePackages.kactivitymanagerd}/libexec/kactivitymanagerd";
  # MangoWC's renderer needs DMA-BUFs. Its isolated test uses a virtual GPU,
  # with software rendering on the host and no host kernel/device changes.
  env.ROLLING_PIN_TEST_VM_QEMU = "${pkgs.qemu}/bin/qemu-system-x86_64";
  env.ROLLING_PIN_TEST_VM_KERNEL = "${pkgs.linuxPackages.kernel}";
  env.ROLLING_PIN_TEST_VM_MODULES = "${pkgs.linuxPackages.kernel.modules}";
  env.ROLLING_PIN_TEST_VM_KERNEL_VERSION = pkgs.linuxPackages.kernel.modDirVersion;
  env.ROLLING_PIN_TEST_VM_SHELL = "${pkgs.pkgsStatic.busybox}/bin/sh";
  env.ROLLING_PIN_TEST_VM_MOUNT = "${pkgs.util-linux}/bin/mount";
  env.ROLLING_PIN_TEST_VM_INSMOD = "${pkgs.kmod}/bin/insmod";
  env.ROLLING_PIN_TEST_VM_MODPROBE = "${pkgs.kmod}/bin/modprobe";
  env.ROLLING_PIN_TEST_CLIENT_LIBRARIES = pkgs.lib.makeLibraryPath [
    pkgs.wayland
    pkgs.libxkbcommon
  ];
  # Only the GTK test client needs the GdkPixbuf typelib.
  env.ROLLING_PIN_TEST_GTK_TYPELIB_PATH = pkgs.lib.makeSearchPath "lib/girepository-1.0" [
    pkgs.gtk4
    pkgs.gdk-pixbuf
    pkgs.pango.out
    pkgs.harfbuzz
    pkgs.graphene
    pkgs.gobject-introspection
  ];

  # MinGW is only on PATH for the Windows build; keep native pkg-config isolated.
  profiles.windows.module = {
    packages = with pkgs; [ nsis cmake meson ninja nasm pkg-config curl gnutar gzip xz ];
    scripts.windows-installer.exec = ''
      set -euo pipefail
      toolchain=$(${pkgs.rustup}/bin/rustup which --toolchain stable rustc)
      export PATH="$(dirname "$toolchain"):${pkgs.pkgsCross.mingwW64.stdenv.cc}/bin:$PATH"
      export NIX_LDFLAGS_x86_64_w64_mingw32="-L${pkgs.pkgsCross.mingwW64.windows.pthreads}/lib"
      exec ./packaging/windows/build.sh
    '';
  };

  scripts.dev-test-compositors.exec = ''
    python3 tests/native/compositors.py "$@"
  '';

  scripts.dev-fmt.exec = "cargo fmt --all -- --check";
  scripts.dev-lint.exec = "cargo clippy --workspace --all-targets --all-features --locked --offline";
  scripts.dev-test-browser.exec = "node --test tests/browser_extension.mjs";
  scripts.dev-test.exec = ''
    FONTCONFIG_FILE="$ROLLING_PIN_TEST_FONTCONFIG_FILE" cargo test --workspace --all-features --locked --offline
  '';
  scripts.dev-check.exec = "cargo check --workspace --all-targets --all-features --locked --offline";

  # Environment smoke only: entering or testing the shell does not build the app.
  enterTest = ''
    echo "Development environment smoke checks"
    cargo --version
    rustc --version
    pkg-config --modversion wayland-client xkbcommon
    test "$NIX_NO_SELF_RPATH" = 1
    for tool in sway niri mango labwc wayfire gnome-shell mutter kwin_wayland plasmashell wayland-info bwrap; do
      command -v "$tool" >/dev/null
    done
    test -f "$ROLLING_PIN_TEST_MESA/share/glvnd/egl_vendor.d/50_mesa.json"
  '';
}
