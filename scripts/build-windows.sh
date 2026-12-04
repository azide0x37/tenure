#!/usr/bin/env bash
# Build the portable Windows executable and its zip, from macOS or Linux, with rustup only.
#
#   scripts/build-windows.sh
#
# Produces dist/Tenure.exe and dist/Tenure-win64.zip (Tenure.exe, README.txt,
# THIRD-PARTY-NOTICES.txt). The toolchain pieces are explained in .cargo/config.toml; this
# script installs them if they are missing (official rustup downloads only).
set -euo pipefail

cd "$(dirname "$0")/.."
TARGET=x86_64-pc-windows-gnullvm
CHANNEL=stable

rustup target add "$TARGET" >/dev/null
# rust-mingw (import libraries, libmingwex, libunwind) ships only with a Windows-host toolchain.
if ! rustup toolchain list | grep -q "^$CHANNEL-$TARGET"; then
    rustup toolchain install "$CHANNEL-$TARGET" --force-non-host --profile minimal
fi

# The flags live in .cargo/config.toml, so this is the same build (and the same cache) as a
# plain `cargo build --target`. No link timestamp: the same sources in the same place give the
# same bytes (source paths do appear in panic messages).
mkdir -p dist
uv run --no-project python scripts/notices.py "$TARGET" dist/THIRD-PARTY-NOTICES.txt
TENURE_WINDOWS_NOTICES="$PWD/dist/THIRD-PARTY-NOTICES.txt" cargo build --locked --release -p tenure-app --target "$TARGET"

version=$(cargo metadata --locked --format-version 1 --no-deps | uv run --no-project python -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="tenure-app"))')
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp "target/$TARGET/release/tenure.exe" dist/Tenure.exe
cp dist/Tenure.exe "$stage/Tenure.exe"
sed "s/@VERSION@/$version/" scripts/README-windows.txt | sed 's/$/\r/' > "$stage/README.txt"
cp dist/THIRD-PARTY-NOTICES.txt "$stage/THIRD-PARTY-NOTICES.txt"

# Fixed timestamps and order in the zip, so the archive is as reproducible as the exe.
uv run --no-project python - "$stage" dist/Tenure-win64.zip <<'EOF'
import os, sys, zipfile
stage, out = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    for name in ["Tenure.exe", "README.txt", "THIRD-PARTY-NOTICES.txt"]:
        info = zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
        info.compress_type = zipfile.ZIP_DEFLATED
        info.external_attr = 0o644 << 16
        with open(os.path.join(stage, name), "rb") as f:
            z.writestr(info, f.read())
EOF

uv run --no-project python scripts/verify_pe.py dist/Tenure.exe dist/THIRD-PARTY-NOTICES.txt
/bin/ls -l dist/Tenure.exe dist/Tenure-win64.zip
