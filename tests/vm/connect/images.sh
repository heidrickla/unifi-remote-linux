#!/bin/sh
# Builds the image of a system with what the sign-ins, screen sharing and the window need for their tests:
# uur-connect-<debian|ubuntu>.
set -eu
repo=$(cd "$(dirname "$0")/../../.." && pwd)
system=$1
more=
[ "$system" = debian ] || more="network-manager wpasupplicant iw wireless-regdb systemd-resolved
  gnome-keyring xdg-utils gvfs gvfs-backends gvfs-daemons gvfs-fuse at-spi2-core gir1.2-atspi-2.0 xdotool gnome-shell-ubuntu-extensions"
docker build -q -t "uur-core-$system" "$repo/tests/vm/$system" > /dev/null
docker build -q -t "uur-connect-$system" --build-arg "SYSTEM=$system" --build-arg "MORE=$(echo $more)" "$repo/tests/vm/connect" > /dev/null
