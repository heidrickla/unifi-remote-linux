#!/bin/bash
# Tests screen sharing in a GNOME session of its own inside a container, with a browser as the viewer.
# usage: tests/e2e/sharing-private.sh <directory with the built programs, mock, mock-helper and
#        mock-console> <directory with playwright-core and chrome-headless-shell-linux64> [test name]
# Needs docker. The virtual machine (TEST=sharing tests/vm/connect/run.sh) has what this has not: GDM,
# systemd and a lock screen that takes a password.
set -euo pipefail
here=$(dirname "$(realpath "$0")")
if [ "${STAGE:-}" = "" ]; then
    repo=$(realpath "$here/../..")
    bash "$repo/tests/vm/connect/images.sh" ubuntu
    exec docker run --rm --init --name "uur-sharing-$$" --memory 6g --cpus 6 --shm-size 1g --cap-add SYS_NICE \
        -e STAGE=root -e ONLY="${3:-}" -v "$repo:/repo:ro" -v "$(realpath "$1"):/bin-new:ro" -v "$(realpath "$2"):/opt/browser:ro" \
        uur-connect-ubuntu bash /repo/tests/e2e/sharing-private.sh
fi
if [ "$STAGE" = root ]; then
    mkdir -p /opt/app /opt/bin /opt/dist /opt/world /run/uur-logind /run/unifi-remote-linux /var/lib/unifi-remote-linux
    cp /bin-new/unifi-remote-agent{,-desktop,-question} /opt/app/
    ln -s /opt/app/unifi-remote-agent /usr/bin/unifi-remote
    cp /bin-new/mock{,-helper,-console} /opt/bin/
    install -m 755 "$here/loginctl.sh" /usr/bin/loginctl
    printf '#!/bin/sh\ncat /tmp/connect.log /tmp/session.log\n' > /usr/bin/journalctl
    echo no > /run/uur-logind/locked
    chown ada /opt/world /opt/app
    # The service takes a person without this folder for somebody who has gone.
    install -d -o ada -m 700 "/run/user/$(id -u ada)"
    chmod 777 /run/uur-logind
    ( until [ -s /opt/world/servers.json ]; do sleep 0.2; done
      exec unifi-remote connect --servers /opt/world/servers.json ) > /tmp/connect.log 2>&1 &
    exec runuser -u ada -- env X11=1 MONITORS=800x600 bash /repo/crates/desktop/examples/private_session/run.sh \
        /tmp/private 1280x720 env STAGE=session ONLY="$ONLY" bash "$0"
fi
unset GTK_A11Y
PATH=$PATH:/usr/local/bin
shell() { gdbus call --session --dest org.gnome.Shell --object-path /org/gnome/Shell --method org.gnome.Shell.Eval "$1"; }
DISPLAY=$(shell "imports.gi.GLib.getenv('DISPLAY')" | grep -o ':[0-9]*')
XAUTHORITY=$(shell "imports.gi.GLib.getenv('XAUTHORITY')" | grep -o '/[^"]*Xw[^"]*')
export DISPLAY XAUTHORITY
/usr/libexec/at-spi-bus-launcher --launch-immediately &
printf private | gnome-keyring-daemon --unlock --components=secrets > /dev/null
# As its unit does, which starts it again.
( while sleep 1; do unifi-remote session; done ) > /tmp/session.log 2>&1 &
export PLAYWRIGHT=/opt/browser/playwright-core BROWSER=/opt/browser/chrome-headless-shell-linux64/chrome-headless-shell
node "$here/sharing-private.mjs" - "$ONLY"
