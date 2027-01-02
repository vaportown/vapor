#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

# Build and sign the macOS Vapor.app bundle.
# Usage:
#   bash scripts/build-mac-app.sh [output-app-path] [--install] [--app-only]
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
package_dir="$repo_root/macos/VaporApp"
out_app="$repo_root/target/Vapor.app"
install_app=0
app_only=0

for arg in "$@"; do
  case "$arg" in
    --app-only)
      app_only=1
      ;;
    --install)
      install_app=1
      ;;
    --help|-h)
      echo "Usage: bash scripts/build-mac-app.sh [output-app-path] [--install] [--app-only]"
      exit 0
      ;;
    -*)
      echo "Unknown option: $arg" >&2
      exit 2
      ;;
    *)
      out_app="$arg"
      ;;
  esac
done

case "$out_app" in
  *.app) ;;
  *)
    echo "Output path must end with .app: $out_app" >&2
    exit 2
    ;;
esac

version="$(python3 - "$repo_root/Cargo.toml" <<'PY'
import pathlib, re, sys
text = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
section = re.search(r"(?ms)^\[workspace\.package\]\s*(.*?)(?:^\[|\Z)", text)
block = section.group(1) if section else text
match = re.search(r'(?m)^version\s*=\s*"([^"]+)"', block)
print(match.group(1) if match else "0.0.0")
PY
)"

swift build --disable-keychain -c release --package-path "$package_dir"
bin_dir="$(swift build --disable-keychain -c release --package-path "$package_dir" --show-bin-path)"
binary="$bin_dir/VaporApp"
if [[ ! -x "$binary" ]]; then
  echo "Expected compiled binary at $binary" >&2
  exit 1
fi

stage_dir="$(mktemp -d "${TMPDIR:-/tmp}/vapor-mac-app.XXXXXXXX")"
trap 'rm -rf "$stage_dir"' EXIT

# A release includes the exact programs tested by the archive build. Developers can
# keep using their own binary with --app-only and VAPOR_BIN.
runtime="${VAPOR_MAC_RUNTIME:-}"
build_number="${VAPOR_MAC_BUILD:-$version}"
[[ -z "${VAPOR_MAC_BUILD:-}" || "$build_number" =~ ^[1-9][0-9]*$ ]] || { echo "Invalid Mac build number." >&2; exit 1; }
if [[ $app_only == 0 && -z "$runtime" ]]; then
  runtime="$stage_dir/runtime"
  (
    cd "$repo_root"
    sh scripts/build-voice.sh "$stage_dir/vapor-voice"
    sh scripts/build-guide.sh "$stage_dir/vapor-guide"
    # A signed distribution must include the same Home as the Linux and
    # Mac archives. Allow a terminal-only source build without the compiler.
    features=()
    if [[ -n "${VAPOR_MAC_BUILD:-}" || "${VAPOR_BLOOD_DESKTOP:-0}" == 1 ]]; then
      features=(--features "vapor-home/desktop,vapor-notify/blood")
      if [[ -n "${VAPOR_MAC_BUILD:-}" ]]; then
        source scripts/remap-registry.sh aarch64-apple-darwin
      fi
    fi
    VAPOR_VOICE="$stage_dir/vapor-voice" VAPOR_GUIDE="$stage_dir/vapor-guide" \
      cargo build --locked --release --target aarch64-apple-darwin \
        ${features[@]+"${features[@]}"} --bin vapor-runtime --bin vapor-plugin-host
    sh scripts/stage-runtime.sh "${CARGO_TARGET_DIR:-target}/aarch64-apple-darwin/release" "$runtime"
    sh scripts/stage-trail.sh "$runtime" aarch64-apple-darwin
  )
fi

app_stage="$stage_dir/Vapor.app"
mkdir -p "$app_stage/Contents/MacOS" "$app_stage/Contents/Resources"
cp "$binary" "$app_stage/Contents/MacOS/Vapor"
chmod 755 "$app_stage/Contents/MacOS/Vapor"
main="$app_stage/Contents/MacOS/Vapor"
strip -x "$main"
frameworks="$app_stage/Contents/Frameworks"
mkdir -p "$frameworks"
ditto "$bin_dir/Sparkle.framework" "$frameworks/Sparkle.framework"
cp "$package_dir"/.build/artifacts/*/Sparkle/LICENSE "$app_stage/Contents/Resources/Sparkle-LICENSE"
cp "$repo_root/LICENSE" "$app_stage/Contents/Resources/LICENSE"
# Never load a framework from the build tree or next to the executable.
while IFS= read -r path; do
  case "$path" in
    @loader_path|@executable_path|/*/.build/*|/*.xctoolchain/*)
      install_name_tool -delete_rpath "$path" "$main" ;;
  esac
done < <(otool -l "$main" | awk '$1 == "cmd" { r = ($2 == "LC_RPATH") } r && $1 == "path" { print $2 }')
install_name_tool -add_rpath '@executable_path/../Frameworks' "$main"

if [[ $app_only == 0 ]]; then
  cp "$repo_root/blood/Blood-LICENSE.txt" "$app_stage/Contents/Resources/"
  cp "$repo_root/crates/vapor-home/src/marks/LobeHub-LICENSE.txt" "$app_stage/Contents/Resources/"
  helpers="$app_stage/Contents/Helpers"
  mkdir "$helpers"
  trail=("$runtime"/vapor-trail-*)
  [[ ${#trail[@]} == 1 && "${trail[0]##*/}" =~ ^vapor-trail-[0-9]+[.][0-9]+[.][0-9]+$ ]] || exit 1
  for name in vapor vapord vapor-plugin-host "${trail[0]##*/}"; do
    [[ -f "$runtime/$name" && ! -L "$runtime/$name" && -x "$runtime/$name" ]] || exit 1
    cp "$runtime/$name" "$helpers/$name"
  done
  [[ "$("$helpers/vapor" --version)" == "vapor $version" ]] || { echo "The CLI version differs from the app." >&2; exit 1; }
  cmp "$helpers/vapor" "$helpers/vapord"
fi

# Generate AppIcon.icns using crisp resolution-independent Vapor wisp curves on a dark squircle tile.
iconset="$stage_dir/AppIcon.iconset"
mkdir -p "$iconset"
swift - "$iconset" <<'SWIFT'
import AppKit
import CoreGraphics
import Foundation

let args = CommandLine.arguments
guard args.count >= 2 else { exit(1) }
let iconsetURL = URL(fileURLWithPath: args[1])

func wispsPath(in rect: NSRect) -> NSBezierPath {
    let sX = rect.width / 24.0
    let sY = rect.height / 24.0
    let tx = rect.minX
    let ty = rect.minY

    func pt(_ x: CGFloat, _ y: CGFloat) -> NSPoint {
        NSPoint(x: tx + x * sX, y: ty + y * sY)
    }

    let path = NSBezierPath()

    // Left shorter wisp
    path.move(to: pt(4.2, 2.2))
    path.curve(to: pt(6.6, 11.4), controlPoint1: pt(2.2, 6.2), controlPoint2: pt(4.6, 8.2))
    path.curve(to: pt(5.0, 18.8), controlPoint1: pt(8.6, 14.6), controlPoint2: pt(7.2, 17.6))
    path.curve(to: pt(8.7, 11.6), controlPoint1: pt(9.0, 16.4), controlPoint2: pt(10.0, 14.0))
    path.curve(to: pt(5.6, 2.0), controlPoint1: pt(7.2, 8.8), controlPoint2: pt(4.2, 6.0))
    path.close()

    // Center tall dominant wisp
    path.move(to: pt(10.0, 1.0))
    path.curve(to: pt(12.2, 12.6), controlPoint1: pt(6.6, 5.8), controlPoint2: pt(9.8, 9.0))
    path.curve(to: pt(10.2, 23.0), controlPoint1: pt(15.0, 16.8), controlPoint2: pt(13.2, 21.0))
    path.curve(to: pt(15.2, 12.8), controlPoint1: pt(15.8, 20.4), controlPoint2: pt(17.2, 16.6))
    path.curve(to: pt(11.6, 0.8), controlPoint1: pt(12.8, 8.8), controlPoint2: pt(9.4, 5.4))
    path.close()

    // Right secondary wisp
    path.move(to: pt(17.2, 4.4))
    path.curve(to: pt(18.8, 13.6), controlPoint1: pt(14.8, 8.0), controlPoint2: pt(16.8, 10.8))
    path.curve(to: pt(17.2, 21.2), controlPoint1: pt(21.0, 16.6), controlPoint2: pt(19.6, 19.6))
    path.curve(to: pt(21.2, 13.8), controlPoint1: pt(21.6, 18.8), controlPoint2: pt(22.6, 16.4))
    path.curve(to: pt(18.6, 4.2), controlPoint1: pt(19.4, 10.6), controlPoint2: pt(17.0, 7.8))
    path.close()

    return path
}

func renderIcon(px: Int) -> Data? {
    guard let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil,
        pixelsWide: px,
        pixelsHigh: px,
        bitsPerSample: 8,
        samplesPerPixel: 4,
        hasAlpha: true,
        isPlanar: false,
        colorSpaceName: .deviceRGB,
        bytesPerRow: 0,
        bitsPerPixel: 0
    ) else { return nil }
    rep.size = NSSize(width: px, height: px)
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    defer { NSGraphicsContext.restoreGraphicsState() }

    let size = CGFloat(px)
    let inset = size * 0.08
    let tileRect = NSRect(x: inset, y: inset, width: size - inset * 2, height: size - inset * 2)
    let radius = tileRect.width * 0.225
    let tilePath = NSBezierPath(roundedRect: tileRect, xRadius: radius, yRadius: radius)

    // Deep slate gradient matching Vapor's surface palette.
    let grad = NSGradient(
        starting: NSColor(srgbRed: 0.145, green: 0.15, blue: 0.18, alpha: 1.0),
        ending: NSColor(srgbRed: 0.07, green: 0.075, blue: 0.095, alpha: 1.0)
    )
    grad?.draw(in: tilePath, angle: -90)

    NSColor(srgbRed: 1.0, green: 1.0, blue: 1.0, alpha: 0.12).setStroke()
    tilePath.lineWidth = max(1.0, size * 0.012)
    tilePath.stroke()

    let markSide = tileRect.width * 0.56
    let markRect = NSRect(
        x: (size - markSide) / 2.0,
        y: (size - markSide) / 2.0,
        width: markSide,
        height: markSide
    )

    let markPath = wispsPath(in: markRect)
    let accent = NSGradient(
        starting: NSColor(srgbRed: 1.0, green: 0.96, blue: 0.92, alpha: 1.0),
        ending: NSColor(srgbRed: 0.91, green: 0.365, blue: 0.165, alpha: 1.0)
    )
    accent?.draw(in: markPath, angle: -75)
    return rep.representation(using: .png, properties: [:])
}

let specs: [(String, Int)] = [
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
]

for (name, px) in specs {
    guard let png = renderIcon(px: px) else { exit(2) }
    try png.write(to: iconsetURL.appendingPathComponent(name))
}
SWIFT

iconutil -c icns "$iconset" -o "$app_stage/Contents/Resources/AppIcon.icns"

# The shared Blood runtime targets macOS 15. Match the signed update feed
# so Finder can explain the requirement before the first launch.
minimum_system_version=14.0
if [[ $app_only == 0 && ( -n "${VAPOR_MAC_BUILD:-}" || "${VAPOR_BLOOD_DESKTOP:-0}" == 1 ) ]]; then
  minimum_system_version=15.0
fi
cat > "$app_stage/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>Vapor</string>
    <key>CFBundleExecutable</key>
    <string>Vapor</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundleIdentifier</key>
    <string>town.vapor.app</string>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeRole</key>
            <string>Viewer</string>
            <key>CFBundleURLName</key>
            <string>town.vapor.app</string>
            <key>CFBundleURLSchemes</key>
            <array><string>vapor</string></array>
        </dict>
    </array>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>Vapor</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${version}</string>
    <key>CFBundleVersion</key>
    <string>${build_number}</string>
    <key>NSMicrophoneUsageDescription</key>
    <string>Turn speech into a prompt on this Mac when you press F2.</string>
    <key>LSMinimumSystemVersion</key>
    <string>$minimum_system_version</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSPrincipalClass</key>
    <string>NSApplication</string>
</dict>
</plist>
PLIST

sign_identity="${VAPOR_SIGN_IDENTITY:--}"
if [[ "$sign_identity" != "-" || -n "${VAPOR_MAC_BUILD:-}" ]]; then
  [[ $app_only == 0 && -n "${VAPOR_MAC_BUILD:-}" ]] || { echo "Distribution needs a build number and runtime." >&2; exit 1; }
  plist="$app_stage/Contents/Info.plist"
  plutil -insert SUFeedURL -string "https://vapor.town/mac/appcast.xml" "$plist"
  plutil -insert SUPublicEDKey -string "$(cat "$repo_root/macos/desktop-public-key.txt")" "$plist"
  for key in SUEnableAutomaticChecks SUAutomaticallyUpdate SUVerifyUpdateBeforeExtraction SURequireSignedFeed SURequireFeedBundleIdentifier; do
    plutil -insert "$key" -bool true "$plist"
  done
fi

# Sign nested code from the inside out. Keep the downloader's sandbox entitlements.
sign() {
  local target="$1"
  shift
  local flags=(--force --sign "$sign_identity")
  if [[ "$sign_identity" != "-" ]]; then flags+=(--options runtime --timestamp); fi
  codesign "${flags[@]}" "$@" "$target"
}
fw="$frameworks/Sparkle.framework/Versions/B"
sign "$fw/XPCServices/Installer.xpc"
sign "$fw/XPCServices/Downloader.xpc" --preserve-metadata=entitlements
sign "$fw/Autoupdate"
sign "$fw/Updater.app"
sign "$frameworks/Sparkle.framework"
if [[ $app_only == 0 ]]; then
  for helper in "$helpers"/*; do sign "$helper"; done
fi
sign "$app_stage"
codesign --verify --deep --strict "$app_stage"

mkdir -p "$(dirname "$out_app")"
# Only the compiler output in this checkout can be rebuilt in place. A path
# supplied on the command line may name the older app with a Browser helper.
if [[ "$out_app" == "$repo_root/target/Vapor.app" && ! -L "$repo_root/target" && ! -L "$out_app" &&
      -d "$out_app" && "$(plutil -extract CFBundleIdentifier raw -o - "$out_app/Contents/Info.plist")" == town.vapor.app ]]; then
  mv "$out_app" "$stage_dir/previous.app"
fi
if ! python3 "$repo_root/scripts/copy-mac-app.py" "$app_stage" "$out_app"; then
  if [[ -d "$stage_dir/previous.app" && ! -e "$out_app" && ! -L "$out_app" ]]; then
    mv "$stage_dir/previous.app" "$out_app"
  fi
  exit 1
fi

echo "Built $out_app (version $version)"
du -sh "$out_app"

if [[ "$install_app" -eq 1 ]]; then
  python3 "$repo_root/scripts/copy-mac-app.py" "$out_app" "/Applications/Vapor.app"
  echo "Installed /Applications/Vapor.app"
fi
