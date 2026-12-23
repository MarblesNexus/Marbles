#!/bin/sh
# Baut Marbles.app für macOS: Kern in Rust, Oberfläche in Swift. Läuft nur auf einem Mac.
# Aufruf: build.sh SYMBOL.png ZIELORDNER [PEER ...]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
. "$here/../version.sh"
icon=$1 app=$2/Marbles.app
shift 2
min=14.0
[ ! -e "$app" ] || { echo "$app gibt es schon" >&2; exit 1; }

# Keine Pfade und Namen dieses Rechners im Programm.
export MACOSX_DEPLOYMENT_TARGET=$min
export RUSTFLAGS="--remap-path-prefix=$HOME=/build"
export CFLAGS="-ffile-prefix-map=$HOME=/build" CXXFLAGS="-ffile-prefix-map=$HOME=/build"
(cd "$here/../core" && nice cargo build -j5 --release --locked)

mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
nice xcrun swiftc -O -whole-module-optimization -swift-version 5 -parse-as-library \
    -target "arm64-apple-macos$min" -file-prefix-map "$HOME=/build" \
    -import-objc-header "$here/../core/marbles.h" "$here"/*.swift \
    -L "$here/../core/target/release" -lmarbles_app -lc++ -Xlinker -dead_strip \
    -o "$app/Contents/MacOS/Marbles"
strip -S -x "$app/Contents/MacOS/Marbles"

work=$(mktemp -d)
mkdir "$work/Marbles.iconset"
for size in 16 32 128 256 512; do
    sips -z $size $size "$icon" --out "$work/Marbles.iconset/icon_${size}x$size.png" >/dev/null
    sips -z $((size * 2)) $((size * 2)) "$icon" --out "$work/Marbles.iconset/icon_${size}x$size@2x.png" >/dev/null
done
iconutil -c icns "$work/Marbles.iconset" -o "$app/Contents/Resources/Marbles.icns"
rm -r "$work"

cat > "$app/Contents/Info.plist" <<END
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Marbles</string>
<key>CFBundleDisplayName</key><string>Marbles</string>
<key>CFBundleIdentifier</key><string>marbles.wallet</string>
<key>CFBundleExecutable</key><string>Marbles</string>
<key>CFBundleIconFile</key><string>Marbles</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>$build</string>
<key>CFBundleDevelopmentRegion</key><string>en</string>
<key>CFBundleLocalizations</key><array><string>en</string><string>de</string></array>
<key>LSMinimumSystemVersion</key><string>$min</string>
<key>LSApplicationCategoryType</key><string>public.app-category.finance</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSLocalNetworkUsageDescription</key><string>Marbles connects to nodes in your network.</string>
<key>MarblesPeers</key><string>$*</string>
</dict></plist>
END
mkdir "$app/Contents/Resources/en.lproj" "$app/Contents/Resources/de.lproj"
: > "$app/Contents/Resources/en.lproj/InfoPlist.strings"
cat > "$app/Contents/Resources/de.lproj/InfoPlist.strings" <<END
NSLocalNetworkUsageDescription = "Marbles verbindet sich mit Nodes in deinem Netzwerk.";
END
plutil -lint "$app/Contents/Info.plist" "$app/Contents/Resources/de.lproj/InfoPlist.strings"
# Nur mit Prüfsummen, ohne Namen eines Entwicklers.
codesign --force --sign - "$app"
codesign --verify --strict "$app"
echo "Fertig: $app"
