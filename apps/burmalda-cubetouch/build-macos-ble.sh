#!/bin/sh
set -eu
project=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH='' cd -- "$project/../.." && pwd)
: "${BURMALDA_TUYA_SWIFT_SOURCE:?Set BURMALDA_TUYA_SWIFT_SOURCE to the SmartLock directory containing Data}"
sdk=$(CDPATH='' cd -- "$BURMALDA_TUYA_SWIFT_SOURCE/Data" && pwd)
if [ ! -f "$sdk/Models/TuyaBLEPacketBuilder.swift" ]; then
    printf '%s\n' 'The Swift Tuya source does not contain the expected packet builder.' >&2
    exit 1
fi
app="$root/target/cubetouch/Adlamrub Fingerbot Bridge.app"
mkdir -p "$app/Contents/MacOS"
find "$sdk" -name '*.swift' ! -name 'TuyaBLECredentialsProvider.swift' -print0 |
    xargs -0 swiftc -parse-as-library "$project/LocalBridge/Fingerbot.swift" "$project/LocalBridge/DeviceVault.swift" -o "$app/Contents/MacOS/AdlamrubFingerbot"
cp "$project/LocalBridge/Info.plist" "$app/Contents/Info.plist"
codesign --force --sign "${BURMALDA_MACOS_CODESIGN_IDENTITY:--}" "$app"
printf '%s\n' "$app/Contents/MacOS/AdlamrubFingerbot"
