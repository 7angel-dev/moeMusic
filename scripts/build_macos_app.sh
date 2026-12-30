#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="moeMusic"
BUNDLE_DIR="${ROOT_DIR}/dist/${APP_NAME}.app"
MACOS_DIR="${BUNDLE_DIR}/Contents/MacOS"
RESOURCES_DIR="${BUNDLE_DIR}/Contents/Resources"
GUI_BIN="${ROOT_DIR}/target/release/moemusic-gui"
CLI_BIN="${ROOT_DIR}/target/release/moemusic"

SKIP_BUILD=0
if [[ "${1:-}" == "--skip-build" ]]; then
  SKIP_BUILD=1
fi

cd "${ROOT_DIR}"

if [[ "${SKIP_BUILD}" -eq 0 ]]; then
  echo "Building moeMusic workspace in release mode..."
  cargo build --release --workspace
fi

if [[ ! -f "${GUI_BIN}" ]]; then
  echo "Release GUI binary not found: ${GUI_BIN}" >&2
  exit 1
fi
if [[ ! -f "${CLI_BIN}" ]]; then
  echo "Release CLI binary not found: ${CLI_BIN}" >&2
  exit 1
fi

rm -rf "${BUNDLE_DIR}"
mkdir -p "${MACOS_DIR}" "${RESOURCES_DIR}"

cp "${GUI_BIN}" "${MACOS_DIR}/moemusic-gui"
cp "${CLI_BIN}" "${MACOS_DIR}/moemusic"
chmod +x "${MACOS_DIR}/moemusic-gui" "${MACOS_DIR}/moemusic"

TMP_ICON_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_ICON_DIR}"' EXIT

ICONSET_DIR="${TMP_ICON_DIR}/moeMusic.iconset"
python3 "${ROOT_DIR}/scripts/generate_icons.py" --iconset "${ICONSET_DIR}"

iconutil -c icns "${ICONSET_DIR}" -o "${RESOURCES_DIR}/moeMusic.icns"

cat > "${BUNDLE_DIR}/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>moeMusic</string>
    <key>CFBundleExecutable</key>
    <string>moemusic-gui</string>
    <key>CFBundleIconFile</key>
    <string>moeMusic</string>
    <key>CFBundleIdentifier</key>
    <string>dev.7angel.moemusic</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>moeMusic</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>1.3.14</string>
    <key>CFBundleVersion</key>
    <string>1.3.14</string>
    <key>LSMinimumSystemVersion</key>
    <string>12.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSHumanReadableCopyright</key>
    <string>© 2026 7angel</string>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key>
            <string>Audio File</string>
            <key>CFBundleTypeRole</key>
            <string>Viewer</string>
            <key>LSHandlerRank</key>
            <string>Alternate</string>
            <key>CFBundleTypeExtensions</key>
            <array>
                <string>flac</string>
                <string>mp3</string>
                <string>m4a</string>
                <string>ogg</string>
                <string>wav</string>
            </array>
            <key>LSItemContentTypes</key>
            <array>
                <string>org.xiph.flac</string>
                <string>public.mp3</string>
                <string>public.mpeg-4-audio</string>
                <string>org.xiph.ogg-vorbis</string>
                <string>com.microsoft.waveform-audio</string>
            </array>
        </dict>
    </array>
</dict>
</plist>
PLIST

if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - "${BUNDLE_DIR}" >/dev/null 2>&1 || true
fi

echo "Created macOS application bundle at: ${BUNDLE_DIR}"
ls -lh "${MACOS_DIR}/moemusic-gui" "${MACOS_DIR}/moemusic"
du -sh "${BUNDLE_DIR}"
