%global debug_package %{nil}
# Avoid generating full Rust debug data that would be stripped from the RPM.
%global rustflags_debuginfo 0

Name:           rolling-pin
Version:        %{upstream_version}
Release:        1%{?dist}
Summary:        Floating image pins for X11 and Wayland
# MIT covers the application. The package also ships dependency code and assets.
License:        MIT AND Apache-2.0 AND BSD-2-Clause AND BSD-3-Clause AND ISC AND Unicode-3.0 AND Zlib AND CDLA-Permissive-2.0 AND OFL-1.1
URL:            https://ovenl.ing/rolling-pin/
Source0:        %{name}-%{version}.tar.gz
ExclusiveArch:  x86_64
BuildRequires:  gcc gcc-c++ make pkgconf-pkg-config python3
BuildRequires:  libavif-devel >= 1.2
BuildRequires:  wayland-devel libxkbcommon-devel
Requires:       /usr/bin/timeout wl-clipboard
Requires:       libwayland-client libxkbcommon libxkbcommon-x11 dejavu-sans-fonts
Recommends:     vulkan-loader
Requires:       libX11 libX11-xcb libxcb libXcursor libXi libXrandr libXrender libXfixes

%description
Pin images from files, standard input or the clipboard. Includes an optional
GNOME Shell extension and a native messaging host for Firefox and Chrome.

%prep
%setup -q

%build
cargo build --frozen --release --workspace --bins --lib --features rolling-pin/gnome

%install
bash packaging/install-native.sh "%{buildroot}" "%{_libdir}"

%check
cargo test --frozen --release -p rolling-pin-core

%files
%license %{_docdir}/%{name}/copyright
%license %{_docdir}/%{name}/THIRD-PARTY-NOTICES.txt
%doc %{_docdir}/%{name}/config.example.toml
%{_bindir}/rolling-pin
%{_bindir}/rolling-pind
/usr/lib/librolling_pin_app.so
%{_bindir}/rolling-pin-browser-host
%{_libdir}/mozilla/native-messaging-hosts/ing.ovenl.rolling_pin.json
%{_prefix}/lib/systemd/user/ing.ovenl.rolling_pin.service
%{_prefix}/lib/systemd/user/graphical-session.target.wants/ing.ovenl.rolling_pin.service
%{_datadir}/applications/ing.ovenl.rolling_pin.settings.desktop
%{_datadir}/icons/hicolor/*/apps/ing.ovenl.rolling_pin.png
%{_datadir}/gnome-shell/extensions/ing.ovenl.rolling_pin/
