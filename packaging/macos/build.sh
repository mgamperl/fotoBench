#!/usr/bin/env bash
# Baut die macOS-Pakete von fotoSync (auf einem Mac, lokal oder im GitHub-Workflow):
#   dist/fotoSync-<Version>-macos-<arch>.tar.gz – Paket für den eingebauten Updater
#                                                 (die .app-Bündel ohne Oberordner)
#   dist/fotoSync-<Version>-macos-<arch>.dmg    – Disk-Image zum Installieren (nach /Programme ziehen)
#   dist/SHA256SUMS.txt
#
# Aufbau: fotoSync.app (Hintergrunddienst, ohne Dock-Symbol), fotoLib.app,
# fotoViewer.app (als Betrachter für Bildformate eingetragen). Die Programme finden sich
# gegenseitig über fotocore::os::sibling_exe in den Nachbar-Bündeln.
# Autostart richtet fotoSync selbst ein (LaunchAgent ~/Library/LaunchAgents/de.fotosync.plist).
# Die Bündel sind nur ad hoc signiert: beim ersten Öffnen Rechtsklick → Öffnen.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="${OUT_DIR:-$ROOT/dist}"
VERSION="$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' "$ROOT/Cargo.toml" | head -n1)"
case "$(uname -m)" in
  arm64) ARCH=arm64 ;;
  x86_64) ARCH=x64 ;;
  *) echo "Unbekannte Architektur $(uname -m)" >&2; exit 1 ;;
esac
PLATFORM="macos-$ARCH"
REL="$ROOT/target/release"
echo "fotoSync $VERSION für $PLATFORM"

if [ "${SKIP_BUILD:-0}" != "1" ]; then
  (cd "$ROOT" && cargo build --release --workspace)
fi

STAGE="$OUT/stage-$PLATFORM"
rm -rf "$STAGE"
mkdir -p "$STAGE"

# make_app <Name> <Bundle-ID-Suffix> <Haupt-Binary> <Hintergrund 0/1> <Dokumenttypen-XML> <weitere Binaries…>
make_app() {
  local name="$1" id="$2" main="$3" agent="$4" doctypes="$5"
  shift 5
  local app="$STAGE/$name.app"
  mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
  for bin in "$main" "$@"; do
    cp "$REL/$bin" "$app/Contents/MacOS/"
  done
  # Laufzeitbibliotheken (falls ort sie als dylib mitbringt)
  find "$REL" -maxdepth 1 -name '*.dylib' -exec cp {} "$app/Contents/MacOS/" \;
  cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$name</string>
  <key>CFBundleDisplayName</key><string>$name</string>
  <key>CFBundleIdentifier</key><string>de.fotosync.$id</string>
  <key>CFBundleExecutable</key><string>$main</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSUIElement</key><$( [ "$agent" = 1 ] && echo true || echo false )/>
$doctypes
</dict>
</plist>
PLIST
  codesign --force --deep --sign - "$app" >/dev/null 2>&1 || echo "Hinweis: $name.app nicht signiert"
}

# fotoViewer als Betrachter für Bilder und Videos anbieten („Öffnen mit“, Standardprogramm wählbar)
VIEWER_TYPES='  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>Bild</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key>
      <array>
        <string>public.image</string>
        <string>public.jpeg</string>
        <string>public.png</string>
        <string>public.heic</string>
        <string>public.heif</string>
        <string>public.tiff</string>
        <string>public.camera-raw-image</string>
        <string>com.fujifilm.raw-image</string>
        <string>com.adobe.raw-image</string>
      </array>
    </dict>
    <dict>
      <key>CFBundleTypeName</key><string>Video</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key>
      <array><string>public.movie</string></array>
    </dict>
  </array>'

make_app fotoSync sync fotosync 1 ""
make_app fotoLib lib fotolib 0 ""
make_app fujiSims sims fujisims 0 ""
make_app fotoViewer viewer fotoviewer 0 "$VIEWER_TYPES"

# Update-Paket: die .app-Bündel ohne Oberordner (Updater tauscht sie im Programme-Ordner)
PKG="$OUT/fotoSync-$VERSION-$PLATFORM.tar.gz"
rm -f "$PKG"
(cd "$STAGE" && tar -czf "$PKG" fotoSync.app fotoLib.app fotoViewer.app fujiSims.app)

# Disk-Image mit Verknüpfung auf /Applications
DMG="$OUT/fotoSync-$VERSION-$PLATFORM.dmg"
DMGSRC="$OUT/dmg-$PLATFORM"
rm -rf "$DMGSRC" "$DMG"
mkdir -p "$DMGSRC"
cp -R "$STAGE"/*.app "$DMGSRC/"
ln -s /Applications "$DMGSRC/Programme"
hdiutil create -volname "fotoSync $VERSION" -srcfolder "$DMGSRC" -ov -format UDZO "$DMG" >/dev/null
rm -rf "$DMGSRC"

(cd "$OUT" && shasum -a 256 fotoSync-"$VERSION"-* > SHA256SUMS.txt)
echo "Fertig:"
ls -lh "$OUT"/fotoSync-"$VERSION"-*
