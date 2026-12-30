#!/bin/sh
# Signs an app with the certificate of Crust, see certificate.sh.
#
#   ./scripts/sign.sh dist/Crust.app
set -eu
cd "$(dirname "$0")/.."

app=${1:?"Usage: ./scripts/sign.sh <app>"}
secret=${CRUST_SIGNING:-$HOME/.config/crust/signing.pem}
stop() { printf '%s\n' "$*" >&2; exit 1; }

mark() { /usr/bin/openssl x509 -in "$1" -noout -fingerprint -sha1 | sed 's/.*=//; s/://g'; }
[ -r "$secret" ] || stop "The certificate for releases is missing, expected it in $secret.
Take it from your copy. A new one would not do, no installed Crust would accept the update."
mark=$(mark "$secret")
[ "$mark" = "$(mark resources/signing.crt)" ] || stop "$secret is not the certificate in resources/signing.crt."
grep -qF "$mark" install.sh || stop "install.sh expects another certificate than $mark."

# A keychain that is gone again afterwards. In the one of the user, macOS would ask for the password.
work=$(mktemp -d)
keychain=$work/signing.keychain-db
trap 'security delete-keychain "$keychain" 2> /dev/null || true; rm -rf "$work"' EXIT
password=$(/usr/bin/openssl rand -hex 16)
(umask 077 && /usr/bin/openssl pkcs12 -export -in "$secret" -out "$work/both.p12" -passout "pass:$password")
security create-keychain -p "$password" "$keychain"
security unlock-keychain -p "$password" "$keychain"
security import "$work/both.p12" -k "$keychain" -P "$password" -T /usr/bin/codesign > /dev/null
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" > /dev/null 2>&1

codesign --force --sign "$mark" --keychain "$keychain" --timestamp=none "$app"
id=$(plutil -extract CFBundleIdentifier raw "$app/Contents/Info.plist")
codesign --verify --strict -R="identifier \"$id\" and certificate leaf = H\"$mark\"" "$app"
