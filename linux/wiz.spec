# Packt die schon gebauten Programme, aufgerufen von bauen.sh mit --define "version …" und "quelle …".
%define debug_package %{nil}
%define _build_id_links none
%define __os_install_post %{nil}
%define _binary_payload w6.xzdio

Name: wiz
Version: %{version}
Release: 1
Summary: Zeigt, was auf der Platte Platz braucht
License: MIT
URL: https://github.com/LennyGodart/wiz
# Diese Bibliotheken lädt das Fenster erst beim Start, deshalb findet rpmbuild sie nicht selbst
Requires: libX11.so.6()(64bit)
Requires: libX11-xcb.so.1()(64bit)
Requires: libXcursor.so.1()(64bit)
Requires: libXi.so.6()(64bit)
Requires: libxkbcommon.so.0()(64bit)
Requires: libxkbcommon-x11.so.0()(64bit)
Requires: libEGL.so.1()(64bit)
Recommends: libwayland-client.so.0()(64bit)
Recommends: fontconfig
Recommends: xdg-utils
Recommends: mesa-vulkan-drivers

%description
wiz misst Ordner und ganze Laufwerke und zeigt als Karte und Liste,
wo der Platz geblieben ist. wizgui ist das Fenster, wiz die Kommandozeile.

%install
install -Dm755 %{quelle}/target/release/wiz %{buildroot}/usr/bin/wiz
install -Dm755 %{quelle}/target/release/wizgui %{buildroot}/usr/bin/wizgui
install -Dm644 %{quelle}/linux/wiz.desktop %{buildroot}/usr/share/applications/wiz.desktop
install -Dm644 %{quelle}/assets/wiz.png %{buildroot}/usr/share/icons/hicolor/256x256/apps/wiz.png
install -Dm644 %{quelle}/LICENSE %{buildroot}/usr/share/licenses/wiz/LICENSE

%files
/usr/bin/wiz
/usr/bin/wizgui
/usr/share/applications/wiz.desktop
/usr/share/icons/hicolor/256x256/apps/wiz.png
%dir /usr/share/licenses/wiz
%license /usr/share/licenses/wiz/LICENSE
