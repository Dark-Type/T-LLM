#!/bin/sh
set -eu

source_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
output_dir=${1:-"$source_dir/../../target/macos-control"}
arch=$(uname -m)

build_app() {
    name=$1
    identifier=$2
    shift 2
    bundle="$output_dir/$name.app"
    mkdir -p "$bundle/Contents/MacOS"
    cat >"$bundle/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleExecutable</key><string>$name</string>
    <key>CFBundleName</key><string>$name</string>
    <key>CFBundleIdentifier</key><string>$identifier</string>
    <key>CFBundleShortVersionString</key><string>1.0</string>
    <key>CFBundleVersion</key><string>1</string>
    <key>LSMinimumSystemVersion</key><string>15.2</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF
    xcrun swiftc -swift-version 5 -warnings-as-errors -target "$arch-apple-macosx15.2" -O \
        -o "$bundle/Contents/MacOS/$name" "$source_dir/PracticeForm.swift" "$@"
    codesign --force --sign - "$bundle"
}

build_app "Adlamrub Practice Form" com.burmalda.practice-form "$source_dir/Fixture.swift"
build_app "Adlamrub Computer Control" com.burmalda.computer-control \
    "$source_dir/Accessibility.swift" "$source_dir/LocalSocket.swift" "$source_dir/Companion.swift"
