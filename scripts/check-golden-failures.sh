#!/usr/bin/env bash
# Exercise the same tests as CI with an incomplete corpus and a changed reference.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
export TENURE_TEST_FIXTURES="$scratch"
goldens="$PWD/test-support/goldens"

expect_failure() {
    local suite=$1 case_name=$2 diagnostic=$3
    if cargo test --locked -p tenure-capture --test "$suite" "$case_name" -- --exact >"$scratch/result" 2>&1; then
        echo "Expected $case_name to fail" >&2
        cat "$scratch/result" >&2
        exit 1
    fi
    grep -Fq "$diagnostic" "$scratch/result" || { cat "$scratch/result" >&2; exit 1; }
    echo "$case_name failed as expected ($diagnostic)"
}

# Supply the first three core cases. The last one must also run.
cores=revision-test/fixtures
mkdir -p "$scratch/$cores"
for variant in AIX zOS zOS-RDW; do
    ln -s "$goldens/$cores/$variant" "$scratch/$cores/$variant"
done
expect_failure golden_capture constructed_cores_match_workbench "missing golden fixture: $scratch/$cores/zOS-VB/"

mkdir -p "$scratch/browser-test"
cp "$goldens/legacy.phd" "$scratch/"
expected="$scratch/browser-test/web-legacy.hprof"
cp "$goldens/browser-test/web-legacy.hprof" "$expected"
printf '\377' >>"$expected"
expect_failure golden_phd legacy_matches_workbench "differs from $expected at byte"
