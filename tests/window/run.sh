#!/bin/sh
# Tests the settings window in a GNOME desktop of its own, in a container, against stand-in.mjs.
# usage: tests/window/run.sh <unifi-remote-window> <new directory for the pictures> [pattern for tests' names]
# SCENE=pictures takes pictures of everything in light and dark instead, for a person to look at, and
# with SIZE=2732x1536 at scale 2.
# SYSTEM is the image to take GNOME from, ubuntu:26.10 unless set. In ubuntu:24.04 and debian:trixie the
# test stops after a few steps: older libraries give some elements other names in the accessibility tree.
# Needs docker.
set -eu
repo=$(cd "$(dirname "$0")/../.." && pwd)
program=$(realpath "$1")
mkdir "$2"
pictures=$(realpath "$2")
chmod 777 "$pictures"
: "${SYSTEM:=ubuntu:26.10}"
image=uur-window-gnome:$(echo "$SYSTEM" | tr ':' '-')
docker build -q -t "$image" --build-arg "SYSTEM=$SYSTEM" "$repo/tests/window" > /dev/null
docker run --rm --init --network none --memory 4g --cpus 4 --user 1000:1000 --shm-size 512m \
    -v "$repo:/repo:ro" -v "$program:/usr/bin/unifi-remote-window:ro" -v "$pictures:/pictures" \
    -v "$repo/packaging/window:/packaging:ro" \
    $(for name in pkexec systemctl xdg-open; do echo "-v $repo/tests/window/stub.sh:/usr/bin/$name:ro"; done) \
    -e "ONLY=${3:-}" -e "SCENE=${SCENE:-test}" -e "SIZE=${SIZE:-1366x768}" "$image" \
    sh -c 'cd /tmp && exec bash /repo/crates/desktop/examples/private_session/run.sh /tmp/session "$SIZE" env GTK_A11Y=atspi "ONLY=$ONLY" "SCENE=$SCENE" /usr/local/bin/node /repo/tests/window/test.mjs'
