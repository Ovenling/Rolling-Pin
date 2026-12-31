#!/usr/bin/env bash
# Run in a second, fresh target image without the build dependencies.
set -euo pipefail
source packaging/native-target.sh
package="$output/$filename"
test -s "$package"
checks=(desktop-file-utils diffutils file findutils python3)
if [[ $format == deb ]]; then
    apt-get update
    # Minimal Ubuntu images exclude the example configuration checked below.
    apt-get install -y --no-install-recommends \
        -o 'Dpkg::Options::=--path-include=/usr/share/doc/rolling-pin/*' "$package"
    [[ $(dpkg-query -W -f='${Version} ${Architecture}' "$name") == "$version-$revision amd64" ]]
    apt-get install -y --no-install-recommends "${checks[@]}"
else
    # Fedora container images omit documentation, including the example config tested below.
    dnf install -y --setopt=tsflags= --setopt=install_weak_deps=False "$package"
    [[ $(rpm -q --qf '%{VERSION}-%{RELEASE} %{ARCH}' "$name") == "$version-$revision x86_64" ]]
    dnf install -y "${checks[@]}"
fi
bash packaging/smoke-native.sh "$version"
if [[ $format == deb ]]; then
    apt-get purge -y "$name"
else
    dnf remove -y "$name"
fi
test ! -e "/usr/bin/$name"
test ! -L "/usr/lib/systemd/user/graphical-session.target.wants/ing.ovenl.rolling_pin.service"
