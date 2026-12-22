#!/bin/bash
# What one user stored, another cannot read. Runs as root in a throwaway container that has the
# users alice and bob, dbus, gnome-keyring and systemd, never on a computer in use:
#   two-users.sh <folder with mock-console and examples/account>
set -euo pipefail
[ -f /.dockerenv ] && [ "$(id -u)" = 0 ] || { echo "only as root in a container" >&2; exit 2; }
work=$(mktemp -d)
chmod 755 "$work"
install -m 755 "$1/mock-console" "$1/examples/account" "$work/"
account=$work/account servers=$work/servers.json

coproc MOCK { "$work/mock-console" "$work"; }
read -r line <&"${MOCK[0]}"
[ "$line" = running ]
chmod 644 "$servers"
value() { python3 -c 'import json,sys; v=json.load(open(sys.argv[1]))
for k in sys.argv[2:]: v = v[int(k)] if isinstance(v, list) else v[k]
print(v)' "$servers" "$@"; }
tell() { echo "$1" >&"${MOCK[1]}"; read -r line <&"${MOCK[0]}"; [ "$line" = "$1" ]; }

# Runs a command as a user whose keyring is open, like in a desktop session. Its output goes through
# a file, since a keyring that outlives the session would keep a pipe open.
as() {
  local user=$1 rc=0; shift
  runuser -u "$user" -- env -i HOME="/home/$user" PATH="$PATH" dbus-run-session -- bash -c '
    printf keyring-of-$0 | gnome-keyring-daemon --unlock --components=secrets >/dev/null 2>&1
    exec "$@"' "$user" "$@" >"$work/out" 2>&1 || rc=$?
  grep -v '^dbus-daemon\|^GNOME_KEYRING' "$work/out" || true
  return $rc
}
passed=0
ok() { echo "ok: $1"; passed=$((passed + 1)); }
# The command has to fail, and say why.
refused() {
  local what=$1 why=$2 said; shift 2
  if said=$("$@" 2>&1); then echo "NOT REFUSED: $what"; exit 1; fi
  [[ $said == *"$why"* ]] || { echo "$what: other reason: $said"; exit 1; }
  ok "$what: $said"
}

value links organization | as alice "$account" --mock "$servers" login - | tee -a "$work/said"
tell browser
value links return 0 | as alice "$account" --mock "$servers" login "$(value organization)" 2>&1 | tee -a "$work/said"
tell password
{ value username; value password; } |
  as alice "$account" --mock "$servers" login "$(value organization)" 2>&1 | tee -a "$work/said"
value links console | as alice "$account" --mock "$servers" login - | tee -a "$work/said"
as alice "$account" --mock "$servers" status | tee -a "$work/said" | grep "Pat's Home" >/dev/null
ok "alice signed in by link, browser, password and to a console, and it was kept between runs"
# A refresh waits ten seconds after a sign-in.
sleep 11
as alice "$account" --mock "$servers" refresh std-org-0001 | tee -a "$work/said" | grep Unchanged >/dev/null
ok "alice refreshed"

share=.local/share/unifi-remote-linux
files=/home/alice/$share/accounts/user-$(id -u alice)
[ "$(find "$files" -name 'site-*' | wc -l)" = 2 ]
[ -z "$(find "$files" -perm /077)" ]
ok "alice's files are hers alone: $(stat -c '%A %U' "$files")"
for file in "$files"/*; do
  refused "bob reads $(basename "$file" | cut -c1-12)" "Permission denied" runuser -u bob -- cat "$file"
done
refused "bob opens alice's account" "" as bob "$account" --root "/home/alice/$share/accounts" status

# Even with the files in hand: bob gets a copy under his own name, first without a key of his own.
theirs=/home/bob/$share/accounts/user-$(id -u bob)
install -d -m 700 -o bob -g bob /home/bob/.local /home/bob/.local/share "/home/bob/$share" \
  "/home/bob/$share/accounts"
cp -r "$files" "$theirs"; chown -R bob:bob "$theirs"
refused "bob opens a copy without a key" "only it opens them" as bob "$account" --mock "$servers" status
rm -rf "$theirs"
as bob "$account" --mock "$servers" status >/dev/null
rm -rf "$theirs"; cp -r "$files" "$theirs"; chown -R bob:bob "$theirs"
refused "bob opens a copy with his own key" "another key" as bob "$account" --mock "$servers" status

refused "alice without a Secret Service" "no Secret Service" \
  runuser -u alice -- env -i HOME=/home/alice PATH="$PATH" "$account" --mock "$servers" status

# Nobody can answer the keyring's question here, which counts as "no".
refused "alice with a keyring that stays locked" "stayed locked" \
  runuser -u alice -- env -i HOME=/home/alice PATH="$PATH" dbus-run-session -- \
  "$account" --mock "$servers" status

machine=/var/lib/uur-test
value links return 1 > "$work/return"
tell browser
"$account" --machine --root $machine --mock "$servers" login "$(value organization)" \
  < "$work/return" 2>&1 | tee -a "$work/said"
"$account" --machine --root $machine --mock "$servers" status 2>&1 | tee -a "$work/said" | grep Acme >/dev/null
ok "the machine signed in; $(grep -m1 '^key:' "$work/said"); $(find $machine/keys -type f -printf '%M %u %f ')"
[ -z "$(find $machine -perm /077)" ]
refused "alice opens the machine's account" "belongs to someone else" \
  as alice "$account" --machine --root $machine --mock "$servers" status
for file in $machine/keys/* $machine/machine/*; do
  refused "alice reads the machine's $(basename "$file" | cut -c1-12)" "Permission denied" \
    runuser -u alice -- cat "$file"
done

as alice "$account" --mock "$servers" logout std-org-0001 | tee -a "$work/said" | grep Done >/dev/null
as alice "$account" --mock "$servers" logout std-console-0001 | tee -a "$work/said" | grep HereOnly >/dev/null
[ -z "$(find "$files" -name 'site-*')" ]
ok "alice signed out"

# None of the invented secrets is in what was said, nor in clear in any file.
for secret in "$(value password)" vpn-private-key wifi-password cookie-value smb-password; do
  if grep -rla -- "$secret" "$work/said" $machine /home/alice/$share /home/bob/$share \
    /home/alice/.local/share/keyrings; then echo "IN CLEAR: ${secret:0:4}..."; exit 1; fi
done
ok "no secret in clear"
eval "exec ${MOCK[1]}>&-"
rm -rf "$work" $machine
echo "passed $passed"
