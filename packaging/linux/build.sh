#!/usr/bin/env bash
# Baut die Linux-Pakete von fotoSync (lokal oder im GitHub-Workflow, Ubuntu/Debian):
#   dist/fotoSync-<Version>-linux-<arch>.tar.gz – Programmordner zum Entpacken, zugleich Paket
#                                                für den eingebauten Updater (Dateien ohne Oberordner)
#   dist/fotoSync-<Version>-linux-<arch>.deb    – Paket für Debian/Ubuntu (nach /opt/fotosync)
#   dist/SHA256SUMS.txt
#
# Das .deb aktualisiert die Paketverwaltung (der Updater meldet dort nur die neue Version).
# Wer das .tar.gz in einen eigenen Ordner entpackt (z. B. ~/.local/opt/fotosync), bekommt
# Updates automatisch. Autostart richtet fotoSync selbst ein (~/.config/autostart).
# Build-Abhängigkeiten (Ubuntu): libgtk-3-dev libxdo-dev libayatana-appindicator3-dev libssl-dev pkg-config
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="${OUT_DIR:-$ROOT/dist}"
VERSION="$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' "$ROOT/Cargo.toml" | head -n1)"
case "$(uname -m)" in
  x86_64) ARCH=x64; DEBARCH=amd64 ;;
  aarch64) ARCH=arm64; DEBARCH=arm64 ;;
  *) echo "Unbekannte Architektur $(uname -m)" >&2; exit 1 ;;
esac
PLATFORM="linux-$ARCH"
REL="$ROOT/target/release"
BINS="fotosync fotolib fotoviewer fujisims"
echo "fotoSync $VERSION für $PLATFORM"

if [ "${SKIP_BUILD:-0}" != "1" ]; then
  (cd "$ROOT" && cargo build --release --workspace)
fi

STAGE="$OUT/stage-$PLATFORM"
rm -rf "$STAGE"
mkdir -p "$STAGE"
for b in $BINS; do
  install -m 755 "$REL/$b" "$STAGE/$b"
done
find "$REL" -maxdepth 1 -name '*.so*' -exec cp {} "$STAGE/" \;

PKG="$OUT/fotoSync-$VERSION-$PLATFORM.tar.gz"
rm -f "$PKG"
(cd "$STAGE" && tar -czf "$PKG" *)

# --- .deb -------------------------------------------------------------------
DEB="$OUT/deb-$PLATFORM"
rm -rf "$DEB"
mkdir -p "$DEB/DEBIAN" "$DEB/opt/fotosync" "$DEB/usr/bin" "$DEB/usr/share/applications"
cp -a "$STAGE/." "$DEB/opt/fotosync/"
for b in $BINS; do
  ln -s "/opt/fotosync/$b" "$DEB/usr/bin/$b"
done

desktop() { # desktop <Datei> <Name> <Binary> <Kommentar> <Icon> [MimeTypes]
  {
    echo "[Desktop Entry]"
    echo "Type=Application"
    echo "Name=$2"
    echo "Comment=$4"
    echo "Exec=/opt/fotosync/$3${6:+ %f}"
    echo "Icon=$5"
    echo "Categories=Graphics;Photography;"
    [ -n "${6:-}" ] && echo "MimeType=$6"
    echo "Terminal=false"
  } > "$DEB/usr/share/applications/$1"
}
desktop fotosync.desktop fotoSync fotosync "SD-Karten-Import und Katalog-Backup" camera-photo
desktop fotolib.desktop fotoLib fotolib "Fotos sichten, vergleichen und bewerten" applications-graphics
desktop fujisims.desktop fujiSims fujisims "Fuji-Looks sammeln und bearbeiten" applications-graphics
# fotoViewer als Betrachter für Bilder und Videos („Öffnen mit“)
desktop fotoviewer.desktop fotoViewer fotoviewer "Schneller Bildbetrachter" image-x-generic \
  "image/jpeg;image/png;image/heif;image/heic;image/tiff;image/webp;image/gif;image/bmp;image/x-fuji-raf;image/x-adobe-dng;image/x-canon-cr2;image/x-canon-cr3;image/x-nikon-nef;image/x-sony-arw;video/mp4;video/quicktime;"

SIZE=$(du -sk "$DEB" | cut -f1)
cat > "$DEB/DEBIAN/control" <<CONTROL
Package: fotosync
Version: $VERSION
Section: graphics
Priority: optional
Architecture: $DEBARCH
Installed-Size: $SIZE
Depends: libc6 (>= 2.38), libgtk-3-0, libxdo3, libssl3
Recommends: libayatana-appindicator3-1 | libappindicator3-1, vlc
Maintainer: fotoSync <noreply@localhost>
Description: SD-Karten-Import, Foto-Bewertung und Bildbetrachter
 fotoSync kopiert Fotos von SD-Karten in den Katalog und sichert ihn auf externe Platten,
 fotoLib sichtet und bewertet Fotos (XMP-Sidecars), fotoViewer zeigt Bilder schnell an.
CONTROL
cat > "$DEB/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
set -e
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q /usr/share/applications || true
POSTINST
chmod 755 "$DEB/DEBIAN/postinst"
DEBFILE="$OUT/fotoSync-$VERSION-$PLATFORM.deb"
dpkg-deb --root-owner-group --build "$DEB" "$DEBFILE" >/dev/null
rm -rf "$DEB"

(cd "$OUT" && sha256sum fotoSync-"$VERSION"-* > SHA256SUMS.txt)
echo "Fertig:"
ls -lh "$OUT"/fotoSync-"$VERSION"-*
