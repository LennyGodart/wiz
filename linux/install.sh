#!/bin/sh
# Kopiert wiz nach /usr/local und legt den Eintrag im Programmmenü an.
#   sudo ./install.sh              installieren oder erneuern
#   sudo ./install.sh --entfernen  wieder entfernen
set -eu
cd "$(dirname "$0")"
to=/usr/local
if [ "${1:-}" = "--entfernen" ]; then
    rm -f "$to/bin/wiz" "$to/bin/wizgui" "$to/share/applications/wiz.desktop" "$to/share/icons/hicolor/256x256/apps/wiz.png"
    echo "wiz ist entfernt."
    exit 0
fi
install -Dm755 wiz "$to/bin/wiz"
install -Dm755 wizgui "$to/bin/wizgui"
install -Dm644 wiz.desktop "$to/share/applications/wiz.desktop"
install -Dm644 wiz.png "$to/share/icons/hicolor/256x256/apps/wiz.png"
echo "wiz ist installiert. Es steht im Programmmenü, im Terminal heißt es wiz."
