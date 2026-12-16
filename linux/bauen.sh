#!/bin/sh
# Packt die gebauten Programme nach target/linux: wiz_<Version>_amd64.deb, wiz-<Version>-1.x86_64.rpm
# und wiz-<Version>-linux-x86_64.tar.gz. Braucht dpkg-deb und rpmbuild.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out=target/linux
rm -rf "$out"
mkdir -p "$out"

tar="wiz-$version-linux-x86_64"
mkdir "$out/$tar"
install -m755 target/release/wiz target/release/wizgui linux/install.sh "$out/$tar"
install -m644 linux/wiz.desktop assets/wiz.png LICENSE "$out/$tar"
tar -C "$out" --owner=0 --group=0 -czf "$out/$tar.tar.gz" "$tar"
rm -r "${out:?}/$tar"

deb="$out/deb"
install -Dm755 target/release/wiz "$deb/usr/bin/wiz"
install -Dm755 target/release/wizgui "$deb/usr/bin/wizgui"
install -Dm644 linux/wiz.desktop "$deb/usr/share/applications/wiz.desktop"
install -Dm644 assets/wiz.png "$deb/usr/share/icons/hicolor/256x256/apps/wiz.png"
install -Dm644 LICENSE "$deb/usr/share/doc/wiz/copyright"
mkdir "$deb/DEBIAN"
cat > "$deb/DEBIAN/control" <<EOF
Package: wiz
Version: $version
Architecture: amd64
Maintainer: Lenny Godart <161639582+LennyGodart@users.noreply.github.com>
Homepage: https://github.com/LennyGodart/wiz
Section: utils
Priority: optional
Installed-Size: $(du -sk "$deb/usr" | cut -f1)
Depends: libc6 (>= 2.35), libgcc-s1, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxkbcommon0, libxkbcommon-x11-0, libegl1
Recommends: fontconfig, xdg-utils, libwayland-client0, mesa-vulkan-drivers
Description: Zeigt, was auf der Platte Platz braucht
 wiz misst Ordner und ganze Laufwerke und zeigt als Karte und Liste,
 wo der Platz geblieben ist. wizgui ist das Fenster, wiz die Kommandozeile.
EOF
dpkg-deb --root-owner-group --build "$deb" "$out/wiz_${version}_amd64.deb"
rm -r "$deb"

rpmbuild -bb --quiet --target x86_64 --define "version $version" --define "quelle $PWD" \
    --define "_topdir $PWD/$out/rpm" --define "_rpmdir $PWD/$out" --define "_rpmfilename %{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}.rpm" linux/wiz.spec
rm -rf "$out/rpm"
ls -l "$out"
