#!/bin/sh
# Baut Marbles.app fürs iPhone, vorerst nur für den Simulator: Dafür braucht es kein
# Entwicklerkonto. Läuft nur auf einem Mac mit Xcode.
# Aufruf: build.sh SYMBOL.png ZIELORDNER [PEER ...]     SYMBOL: 1024 x 1024, ohne Transparenz
set -eu
here=$(cd "$(dirname "$0")" && pwd)
. "$here/../version.sh"
icon=$1 app=$2/Marbles.app
shift 2
min=17.0 rust=aarch64-apple-ios-sim
[ ! -e "$app" ] || { echo "$app gibt es schon" >&2; exit 1; }

# Keine Pfade und Namen dieses Rechners im Programm.
export IPHONEOS_DEPLOYMENT_TARGET=$min
export RUSTFLAGS="--remap-path-prefix=$HOME=/build"
export CFLAGS="-ffile-prefix-map=$HOME=/build" CXXFLAGS="-ffile-prefix-map=$HOME=/build"
(cd "$here/../core" && nice cargo build -j5 --release --locked --target $rust)

mkdir -p "$app"
swift="$here/../swift"
nice xcrun -sdk iphonesimulator swiftc -O -whole-module-optimization -swift-version 5 -parse-as-library \
    -target "arm64-apple-ios$min-simulator" -file-prefix-map "$HOME=/build" \
    -import-objc-header "$here/../core/marbles.h" "$here"/*.swift "$swift/Core.swift" "$swift/Store.swift" "$swift/Pattern.swift" \
    -L "$here/../core/target/$rust/release" -lmarbles_app -lc++ -Xlinker -dead_strip -o "$app/Marbles"
strip -S -x "$app/Marbles"
sips -z 120 120 "$icon" --out "$app/Marbles60x60@2x.png" >/dev/null
sips -z 180 180 "$icon" --out "$app/Marbles60x60@3x.png" >/dev/null

cat > "$app/Info.plist" <<END
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Marbles</string>
<key>CFBundleDisplayName</key><string>Marbles</string>
<key>CFBundleIdentifier</key><string>marbles.wallet</string>
<key>CFBundleExecutable</key><string>Marbles</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>$build</string>
<key>CFBundleDevelopmentRegion</key><string>en</string>
<key>CFBundleLocalizations</key><array><string>en</string><string>de</string></array>
<key>CFBundleSupportedPlatforms</key><array><string>iPhoneSimulator</string></array>
<key>CFBundleIcons</key><dict><key>CFBundlePrimaryIcon</key><dict>
<key>CFBundleIconFiles</key><array><string>Marbles60x60</string></array></dict></dict>
<key>DTPlatformName</key><string>iphonesimulator</string>
<key>MinimumOSVersion</key><string>$min</string>
<key>UIDeviceFamily</key><array><integer>1</integer></array>
<key>UILaunchScreen</key><dict/>
<key>UISupportedInterfaceOrientations</key><array><string>UIInterfaceOrientationPortrait</string></array>
<key>NSCameraUsageDescription</key><string>This lets you scan the address of a recipient.</string>
<key>NSFaceIDUsageDescription</key><string>This lets you approve payments without typing the password.</string>
<key>NSLocalNetworkUsageDescription</key><string>Marbles connects to nodes in your network.</string>
<key>MarblesPeers</key><string>$*</string>
</dict></plist>
END
mkdir "$app/en.lproj" "$app/de.lproj"
: > "$app/en.lproj/InfoPlist.strings"
cat > "$app/de.lproj/InfoPlist.strings" <<END
NSCameraUsageDescription = "Damit scannst du die Adresse eines Empfängers.";
NSFaceIDUsageDescription = "Damit gibst du Zahlungen frei, ohne das Passwort zu tippen.";
NSLocalNetworkUsageDescription = "Marbles verbindet sich mit Nodes in deinem Netzwerk.";
END
plutil -lint "$app/Info.plist" "$app/de.lproj/InfoPlist.strings"
codesign --force --sign - "$app"
echo "Fertig: $app"
