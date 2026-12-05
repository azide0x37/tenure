#!/usr/bin/env bash
# Keep local signing credentials and literal Apple signing IDs out of tracked source.
# Print the kind of match only. CI logs are public.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

credential_files=$(git ls-files -- ':(icase)*.p8' ':(icase)*.p12' ':(icase)*.pfx' ':(icase)*.keychain' ':(icase)*.keychain-db')
if [[ -n $credential_files ]]; then
    echo "A tracked file has a signing-credential extension. Keep the credential in your local Keychain." >&2
    exit 1
fi

private_key='-{5}BEGIN ([A-Z0-9]+ )*PRIVATE KEY-{5}'
identity='Developer ID Application: [^()]{1,160}\([A-Z0-9]{10}\)|AuthKey_[A-Z0-9]{10}\.p8'
option="(--(team|key)-id[=[:space:]]+|((APPLE_|ASC_|NOTARY_|MACOS_|APP_STORE_CONNECT_)([A-Z0-9_]*_)?(TEAM|KEY)_?ID|DEVELOPMENT_TEAM|TEAM_ID)[\"']?[[:space:]]*[:=][[:space:]]*)[\"']?[A-Z0-9]{10}([^A-Za-z0-9_]|$)"
fingerprint="(--sign[=[:space:]]+|TENURE_SIGN_IDENTITY[\"']?[[:space:]]*[:=][[:space:]]*)[\"']?[[:xdigit:]]{40}([[:xdigit:]]{24})?([^[:xdigit:]]|$)"

if git grep --cached -I -q -E -e "$private_key" -e "$identity" -e "$option" -e "$fingerprint" --; then
    echo "Tracked text contains a private-key marker or an Apple signing ID. Pass signing settings through the local environment." >&2
    exit 1
else
    status=$?
    if [[ $status != 1 ]]; then exit "$status"; fi
fi
