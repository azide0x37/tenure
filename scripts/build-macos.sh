#!/usr/bin/env bash
# Build a universal macOS disk image. Pass prebuilt arm64 and x86_64 binaries to
# package two native builds of the same revision (the hosted release workflow).
set -euo pipefail
cd "$(dirname "$0")/.."

arm=aarch64-apple-darwin
intel=x86_64-apple-darwin
export MACOSX_DEPLOYMENT_TARGET=14.0
if [[ $# == 0 ]]; then
    rustup target add "$arm" "$intel"
    for target in "$arm" "$intel"; do
        cargo build --release --locked -p tenure-app --target "$target"
    done
    set -- "target/$arm/release/tenure" "target/$intel/release/tenure"
elif [[ $# != 2 ]]; then
    echo "Usage: $0 [arm64-executable x86_64-executable]" >&2
    exit 2
fi

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
volume="$stage/volume"
app="$volume/Tenure.app"
resources="$app/Contents/Resources"
icons="$stage/Tenure.iconset"
mkdir -p "$app/Contents/MacOS" "$resources" "$icons" dist

lipo "$1" -verify_arch arm64
lipo "$2" -verify_arch x86_64
lipo -create "$1" "$2" -output "$app/Contents/MacOS/Tenure"
chmod 755 "$app/Contents/MacOS/Tenure"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" crates/tenure-app/assets/tenure-256.png --out "$icons/icon_${size}x${size}.png" >/dev/null
    pixels=$((size * 2))
    sips -z "$pixels" "$pixels" crates/tenure-app/assets/tenure-256.png --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$resources/Tenure.icns"
version=$(cargo metadata --locked --no-deps --format-version 1 | uv run --no-project python -c 'import json, sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "tenure-app"))')
sed "s/@VERSION@/$version/g" scripts/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
uv run --no-project python scripts/notices.py "$arm,$intel" "$resources/THIRD-PARTY-NOTICES.txt"
cp LICENSE "$resources/LICENSE"

# An ad-hoc signature seals both slices and resources; it is not Developer ID signing.
codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict --all-architectures "$app"
for arch in arm64 x86_64; do
    lipo "$app/Contents/MacOS/Tenure" -verify_arch "$arch"
done
ln -s /Applications "$volume/Applications"
hdiutil create -quiet -ov -format UDZO -volname Tenure -srcfolder "$volume" dist/Tenure-macOS.dmg
hdiutil verify dist/Tenure-macOS.dmg
