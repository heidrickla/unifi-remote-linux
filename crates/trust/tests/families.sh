#!/bin/bash
# Installs and removes a certificate in the real trust store of a distribution. Runs as root in a
# throwaway container with ca-certificates and openssl, never on a computer in use:
#   families.sh <the program examples/ca>
set -euo pipefail
trap 'echo "FAILED: stopped at line $LINENO" >&2' ERR
[ -f /.dockerenv ] && [ "$(id -u)" = 0 ] || { echo "only as root in a container" >&2; exit 2; }
ca=$1 work=$(mktemp -d)
cd "$work"
make_ca() {
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout "$1.key" -out "$1.pem" \
    -days 30 -subj "/CN=$2" -addext basicConstraints=critical,CA:TRUE \
    -addext keyUsage=critical,keyCertSign 2>/dev/null
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout "$1-leaf.key" \
    -out "$1.csr" -subj "/CN=leaf.example" 2>/dev/null
  openssl x509 -req -in "$1.csr" -CA "$1.pem" -CAkey "$1.key" -days 30 -out "$1-leaf.pem" 2>/dev/null
  openssl x509 -in "$1.pem" -outform DER -out "$1.der"
  base64 -w0 "$1.der" > "$1.b64"
}
sha256() { sha256sum "$1.der" | cut -d' ' -f1; }
sha1() { sha1sum "$1.der" | cut -d' ' -f1; }
trusted() { openssl verify "$1-leaf.pem" >/dev/null 2>&1; }
passed=0
ok() { echo "ok: $1"; passed=$((passed + 1)); }
no() { echo "FAILED: $1" >&2; exit 1; }
# How many authorities programs on this system see.
count() {
  local file
  for file in /etc/ssl/certs/ca-certificates.crt /etc/pki/tls/certs/ca-bundle.crt \
    /var/lib/ca-certificates/ca-bundle.pem /etc/ssl/cert.pem; do
    if [ -s "$file" ]; then grep -c 'BEGIN CERTIFICATE' "$file"; return; fi
  done
}

make_ca ours "Workspace Inspection"
make_ca second "Second Workspace"
make_ca company "Company Root"
make_ca leaf "Unused"
for one in ours second company; do ! trusted $one || no "$one is trusted from the start"; done

# An authority the administrator put there, in the same folder.
folder=$(for f in /usr/local/share/ca-certificates /etc/pki/ca-trust/source/anchors \
  /etc/pki/trust/anchors /etc/ca-certificates/trust-source/anchors; do if [ -d $f ]; then echo $f; fi; done)
[ "$(wc -w <<<"$folder")" = 1 ] || no "not one folder: $folder"
cp company.pem "$folder/company.crt"
if command -v update-ca-certificates >/dev/null; then update-ca-certificates; else update-ca-trust; fi >/dev/null 2>&1
trusted company || no "the administrator's own is not trusted"
before=$(count)

! "$ca" install ours.b64 "$(sha256 ours)" no >/dev/null 2>&1 || no "installed without a yes"
! "$ca" install ours.b64 "$(sha256 second)" yes >/dev/null 2>&1 || no "installed with a wrong fingerprint"
base64 -w0 <(openssl x509 -in ours-leaf.pem -outform DER) > plain.b64
fp=$(openssl x509 -in ours-leaf.pem -outform DER | sha256sum | cut -d' ' -f1)
! "$ca" install plain.b64 "$fp" yes >/dev/null 2>&1 || no "installed one that is no authority"
[ "$(ls "$folder")" = company.crt ] && [ "$(count)" = "$before" ] || no "something was left behind"
ok "nothing is installed without a yes and a good check"

"$ca" install ours.b64 "$(sha256 ours)" yes | grep "This lets Test Site read" >/dev/null
trusted ours || no "not trusted after the install"
! trusted second || no "another one is trusted"
"$ca" install second.b64 "$(sha256 second)" yes >/dev/null
trusted second && [ "$("$ca" list | wc -l)" = 2 ] || no "the second"
[ "$(count)" = $((before + 2)) ] || no "$(count) authorities, not $before and two"
[ "$(stat -c '%a %U' "$folder"/unifi-remote-linux-*.crt | sort -u)" = "644 root" ] || no "mode"
ok "programs trust it after the install"

"$ca" remove "$(sha1 ours)"
! trusted ours || no "still trusted after the removal"
trusted second && trusted company || no "the removal took another one along"
"$ca" remove-all
! trusted second || no "still trusted after the uninstall"
trusted company || no "the administrator's own is gone"
[ "$(ls "$folder")" = company.crt ] && [ "$(count)" = "$before" ] || no "something was left behind"
! grep -rl "unifi-remote-linux" /etc/ssl /etc/pki /etc/ca-certificates 2>/dev/null | grep . || no "a trace is left"
[ -z "$(find /etc/ssl /etc/pki /etc/ca-certificates -name '*unifi-remote*' 2>/dev/null)" ] || no "a link is left"
ok "programs do not trust it after the removal, and nothing else changed"
rm -rf "$work"
echo "passed $passed on $(. /etc/os-release; echo "$PRETTY_NAME")"
