#!/bin/sh
# Prepares a throwaway container for root.mjs and runs it. Refuses to run anywhere else.
# usage: root.sh <directory with the binaries> [part of a test's name]
set -eu
[ -f /.dockerenv ] && [ "$(id -u)" = 0 ] || { echo "only as root in a container" >&2; exit 2; }
here=$(dirname "$0")
useradd --create-home --shell /bin/bash ada
od -An -N12 -tx1 /dev/urandom | tr -d ' \n' > /run/uur-ada
echo "ada:$(cat /run/uur-ada)" | chpasswd
install -m 644 "$here/../../packaging/pam-debian" /etc/pam.d/unifi-remote-agent
mkdir -p /run/uur-logind
chmod 777 /run/uur-logind
echo no > /run/uur-logind/locked
: > /run/uur-logind/calls
: > /run/uur-logind/commands
chmod 666 /run/uur-logind/commands
exec node "$here/root.mjs" "$@"
