#!/bin/sh
set -eu
project=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH='' cd -- "$project/../.." && pwd)
: "${ADLAMRUB_QPID_SWIFT_SDK:?Set ADLAMRUB_QPID_SWIFT_SDK to the Swift Q-PID checkout}"
scratch="$root/target/cubetouch-swift"
app="$root/target/cubetouch/Adlamrub CubeTouch.app"
swift build --package-path "$project" --scratch-path "$scratch" --product AdlamrubCubeTouchApp
bin=$(swift build --package-path "$project" --scratch-path "$scratch" --show-bin-path)
mkdir -p "$app/Contents/MacOS"
cp "$project/Info.plist" "$app/Contents/Info.plist"
cp "$bin/AdlamrubCubeTouchApp" "$app/Contents/MacOS/AdlamrubCubeTouchApp"
codesign --force --sign - "$app"
printf '%s\n' "$app"
