#!/bin/sh
# Installs unifi-remote on this computer, or updates it, and starts its guided setup.
#
#   sudo sh install.sh                    then answer the questions
#   sudo sh install.sh --answers <file>   whatever follows is for: unifi-remote setup
#
# It finds out what this computer is, fetches the package that fits, checks it against the list of
# checksums beside it, and installs it with the system's own package tool. Where there is a desktop it
# adds the package with the settings window, which also shows the desktop where that is GNOME. Running
# it again updates what is there and keeps the pairing and the settings.
#
# UNIFI_REMOTE_FROM is where the packages are: an https address, or a folder on this computer, which
# needs no network. A release puts its own address in the next line. In the source it is empty,
# because nothing has been published yet.
from=${UNIFI_REMOTE_FROM:-}
set -eu

fail() {
    echo "$*" >&2
    exit 1
}

# What this computer is

[ "$(uname -s)" = Linux ] || fail "unifi-remote is for Linux."
[ -r /etc/os-release ] || fail "This system does not say what it is (/etc/os-release is missing)."
# shellcheck source=/dev/null
system=$(. /etc/os-release && echo "$ID ${ID_LIKE:-}")
name=$(. /etc/os-release && echo "${PRETTY_NAME:-$ID}")
case " $system " in
*" debian "* | *" ubuntu "*)
    # Not the kernel's word: a 64-bit kernel may run a 32-bit system.
    machine=$(dpkg --print-architecture)
    case $machine in
    amd64 | arm64) ending=_$machine.deb ;;
    *) fail "There is no package for this kind of processor ($machine), only for x86-64 and arm64." ;;
    esac
    mark=_
    ;;
*" arch "*)
    machine=$(uname -m)
    [ "$machine" = x86_64 ] || fail "There is no Arch package for this kind of processor ($machine), only for x86-64."
    ending=-x86_64.pkg.tar.zst
    mark=-
    ;;
*) fail "There is no package for $name. There are packages for Debian, Ubuntu, Arch Linux and systems made from them." ;;
esac
[ -d /run/systemd/system ] || fail "unifi-remote needs systemd, and this system does not run it."

[ -n "$from" ] || fail "There is nothing to download yet: unifi-remote has not been published.
If you have the packages, name their folder:
  sudo UNIFI_REMOTE_FROM=<folder> sh $0"
[ "$(id -u)" = 0 ] || fail "Installing needs administrator rights. Run it with sudo."

# Fetching and checking

case $from in
https://*)
    if command -v curl > /dev/null; then
        fetch() { curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$2" "$from/$1"; }
    elif command -v wget > /dev/null; then
        fetch() { wget --https-only -q -O "$2" "$from/$1"; }
    else
        fail "Downloading needs curl or wget. Install one of them and run this again."
    fi
    ;;
/* | ./* | ../*) fetch() { cp -- "$from/$1" "$2"; } ;;
*) fail "UNIFI_REMOTE_FROM has to be an https:// address or a folder that begins with / or ./, not: $from" ;;
esac
from=${from%/}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
# The package tool reads the files as a user of its own.
chmod 755 "$work"

fetch SHA256SUMS "$work/SHA256SUMS" || fail "There is nothing to install at $from: its list of packages (SHA256SUMS) could not be fetched."

# Fetches a package's file for this computer into $work and prints its path.
get() {
    file=$(awk -v start="$1$mark" -v end="$ending" 'NF == 2 && index($2, start) == 1 && substr($2, length($2) - length(end) + 1) == end &&
        substr($2, length(start) + 1, 1) ~ /[0-9]/ && $2 !~ /\// { print $2 }' "$work/SHA256SUMS")
    case $file in
    '') fail "$from has no $1 for this computer ($name, $machine)." ;;
    *[!A-Za-z0-9._+~-]*) fail "$from lists more than one $1 for this computer. It should hold one version." ;;
    esac
    fetch "$file" "$work/$file" || fail "$file could not be fetched from $from."
    (cd "$work" && awk -v file="$file" '$2 == file' SHA256SUMS | sha256sum --check --strict --status) ||
        fail "$file is not the file that the list of checksums names. It was not installed. Try again, and if it stays so, do not use it."
    echo "$work/$file"
}

package=$(get unifi-remote)
desktop=
what="unifi-remote, which shows a text console"
for sign in /usr/share/wayland-sessions/*.desktop /usr/share/xsessions/*.desktop "$(command -v gnome-shell)"; do
    [ -e "$sign" ] || continue
    desktop=$(get unifi-remote-desktop)
    what="unifi-remote and unifi-remote-desktop, because there is a desktop here"
    command -v gnome-shell > /dev/null || what="$what. Of the desktops only GNOME can be shown so far"
    break
done

# Installing

echo "$name on $machine: installing $what."
echo "The files are the ones that $from/SHA256SUMS names."
# Standard input stays untouched: it may hold the answers for the setup.
case $ending in
*.deb)
    export DEBIAN_FRONTEND=noninteractive
    tool() { apt-get -o DPkg::Lock::Timeout=120 "$@" < /dev/null; }
    tool install -y "$package" ${desktop:+"$desktop"} || {
        echo "The list of packages may be old. Fetching it and trying again."
        tool update && tool install -y "$package" ${desktop:+"$desktop"}
    } || fail "apt could not install it; what it said is above. Nothing was set up."
    ;;
*) pacman -U --needed --noconfirm "$package" ${desktop:+"$desktop"} < /dev/null || fail "pacman could not install it; what it said is above. Nothing was set up.
If it did not find a package, update the system first: sudo pacman -Syu" ;;
esac
rm -rf "$work"

# Setting up. Its questions go to the terminal, also when this script itself came through a pipe.

echo
if [ $# -gt 0 ] || [ -t 0 ]; then
    unifi-remote setup "$@"
elif (: < /dev/tty) 2> /dev/null; then
    unifi-remote setup < /dev/tty
else
    echo "It is installed. There is no terminal here to ask questions on, so set it up with: sudo unifi-remote setup"
fi
