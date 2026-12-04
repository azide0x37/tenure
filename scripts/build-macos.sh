#!/usr/bin/env bash
# Build a universal macOS disk image. Pass prebuilt arm64 and x86_64 binaries to
# package two native builds of the same revision (the hosted release workflow).
# Use --notarize on the signing Mac to produce the public download. The signing
# private key and notarytool credential profile stay in the local Keychain.
set -euo pipefail
cd "$(dirname "$0")/.."

arm=aarch64-apple-darwin
intel=x86_64-apple-darwin
export MACOSX_DEPLOYMENT_TARGET=14.0
notarize=false
if [[ ${1:-} == --notarize ]]; then
    notarize=true
    shift
    : "${TENURE_SIGN_IDENTITY:?Set the Developer ID Application signing identity}"
    : "${TENURE_NOTARY_PROFILE:?Set the notarytool Keychain profile name}"
fi
if [[ $# == 0 ]]; then
    rustup target add "$arm" "$intel"
    for target in "$arm" "$intel"; do
        cargo build --release --locked -p tenure-app --target "$target"
    done
    set -- "target/$arm/release/tenure" "target/$intel/release/tenure"
elif [[ $# != 2 ]]; then
    echo "Usage: $0 [--notarize] [arm64-executable x86_64-executable]" >&2
    exit 2
fi

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
app="$stage/Tenure.app"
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

# Notary submissions cover the app and the outer disk image separately. Stapling
# the app before packaging keeps its ticket with copies taken off the image.
submit_and_staple() {
    local archive=$1 target=$2 submission status
    xcrun notarytool submit "$archive" --keychain-profile "$TENURE_NOTARY_PROFILE" --output-format json > "$stage/submission.json"
    submission=$(plutil -extract id raw -o - "$stage/submission.json")
    echo "Apple notarization submission for $(basename "$target"): $submission"
    xcrun notarytool wait "$submission" --keychain-profile "$TENURE_NOTARY_PROFILE" --output-format json > "$stage/verdict.json"
    status=$(plutil -extract status raw -o - "$stage/verdict.json")
    if [[ $status != Accepted ]]; then
        xcrun notarytool log "$submission" --keychain-profile "$TENURE_NOTARY_PROFILE" >&2
        return 1
    fi
    xcrun stapler staple "$target"
    xcrun stapler validate "$target"
}

if "$notarize"; then
    codesign --force --sign "$TENURE_SIGN_IDENTITY" --options runtime --timestamp "$app"
    codesign --verify --strict --all-architectures -R='anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists' "$app"
    ditto -c -k --keepParent "$app" "$stage/app.zip"
    submit_and_staple "$stage/app.zip" "$app"
else
    codesign --force --sign - --timestamp=none "$app"
fi
codesign --verify --strict --all-architectures "$app"
for arch in arm64 x86_64; do
    lipo "$app/Contents/MacOS/Tenure" -verify_arch "$arch"
done
swift packaging/macos/background.swift packaging/macos/marble-run.jpg "$stage"
image="$stage/Tenure-macOS.dmg"
uv run --no-project --with dmgbuild==1.6.7 dmgbuild -s packaging/macos/finder.py \
    -D app="$app" -D background="$stage/background.png" Tenure "$image"
if "$notarize"; then
    codesign --force --sign "$TENURE_SIGN_IDENTITY" --timestamp "$image"
    codesign --verify --strict "$image"
    submit_and_staple "$image" "$image"
    spctl --assess --type open --context context:primary-signature --verbose=2 "$image"
fi
hdiutil verify "$image"
mv -f "$image" dist/Tenure-macOS.dmg
