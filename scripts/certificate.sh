#!/bin/sh
# Makes the certificate that releases are signed with. Needed once in the life of Crust.
#
# It costs nothing and Apple does not know it, so it opens no doors at the first start. What it does:
# macOS takes every version for the same app. Permissions survive an update, and Crust only installs
# an update that was signed with it.
#
# The secret half stays on this Mac, in ~/.config/crust/signing.pem. Keep a copy in a safe place.
# Without it no installed Crust accepts another update, and everybody has to install by hand again.
set -eu
cd "$(dirname "$0")/.."

secret=${CRUST_SIGNING:-$HOME/.config/crust/signing.pem}
public=resources/signing.crt
for file in "$secret" "$public"; do
    if [ -e "$file" ]; then
        echo "There is a certificate already: $file" >&2
        exit 1
    fi
done

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cat > "$work/request" <<'REQUEST'
[req]
distinguished_name = name
x509_extensions = use
prompt = no
[name]
CN = Crust
[use]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
REQUEST

umask 077
/usr/bin/openssl req -x509 -newkey rsa:3072 -nodes -days 10950 -config "$work/request" \
    -keyout "$work/key" -out "$work/certificate" 2> /dev/null
mkdir -p "$(dirname "$secret")"
cat "$work/key" "$work/certificate" > "$secret"
umask 022
cat "$work/certificate" > "$public"

mark=$(/usr/bin/openssl x509 -in "$public" -noout -fingerprint -sha1 | sed 's/.*=//; s/://g')
echo "The secret half is in $secret. Keep a copy of it in a safe place, and never in here."
echo "The public half is in $public. Its mark belongs into install.sh: $mark"
