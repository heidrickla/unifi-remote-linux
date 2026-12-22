#!/usr/bin/env bash
# Runs a command in a GNOME Shell of its own: headless, with its own D-Bus, PipeWire, settings and
# runtime directory, so nothing reaches the desktop it is started from.
# usage: run.sh <new directory> <WxH> <command> [arguments]
# X11 lets programs use X11 too. MONITORS adds virtual monitors ("1280x720 800x600"), SOURCES sets the keyboard layouts.
set -euo pipefail
[ $# -ge 3 ] || { sed -n 2,6p "$0"; exit 2; }
HERE=$(dirname "$(realpath "$0")")
export PRIVATE=$1 SIZE=$2; shift 2
mkdir "$PRIVATE"; PRIVATE=$(realpath "$PRIVATE")
# A crash in this shell belongs in the test output, not in a report on the real desktop: a core
# limit of 1 byte makes Linux skip the crash handler for everything started from here.
prlimit --pid $$ --core=1:1 2>/dev/null || true
mkdir -p "$PRIVATE"/{run,data,cache,home,config/glib-2.0/settings,config/wireplumber/wireplumber.conf.d}
chmod 700 "$PRIVATE/run"
# The sound and camera devices belong to the real session.
cat > "$PRIVATE/config/wireplumber/wireplumber.conf.d/none.conf" <<'W'
wireplumber.profiles = { main = {
  hardware.audio = disabled, hardware.bluetooth = disabled, hardware.video-capture = disabled } }
W
cat > "$PRIVATE/config/glib-2.0/settings/keyfile" <<W
[org/gnome/shell]
welcome-dialog-last-shown-version='99'
[org/gnome/desktop/input-sources]
sources=${SOURCES:-[('xkb', 'us')]}
[org/gnome/desktop/session]
idle-delay=uint32 0
W
# A system bus of its own as well: the shell would otherwise act on the real login session.
for bus in session system; do cat > "$PRIVATE/$bus.conf" <<W
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><listen>unix:path=$PRIVATE/run/$bus</listen><auth>EXTERNAL</auth>
<policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/>
<allow own="*"/></policy></busconfig>
W
done
exec env -i PATH=/usr/bin:/bin LANG=en_US.UTF-8 HOME="$PRIVATE/home" PRIVATE="$PRIVATE" SIZE="$SIZE" \
  HERE="$HERE" \
  X11="${X11:-}" MONITORS="${MONITORS:-}" XDG_RUNTIME_DIR="$PRIVATE/run" XDG_CONFIG_HOME="$PRIVATE/config" \
  XDG_DATA_HOME="$PRIVATE/data" XDG_CACHE_HOME="$PRIVATE/cache" GSETTINGS_BACKEND=keyfile \
  GIO_USE_VFS=local XDG_CURRENT_DESKTOP=GNOME XDG_SESSION_TYPE=wayland GTK_A11Y=none \
  DBUS_SESSION_BUS_ADDRESS="unix:path=$PRIVATE/run/session" \
  DBUS_SYSTEM_BUS_ADDRESS="unix:path=$PRIVATE/run/system" bash -c '
set -euo pipefail
trap "kill \$(jobs -p) 2>/dev/null || true; wait" EXIT
until_there() { timeout 20 bash -c "until [ -S $1 ]; do sleep 0.1; done"; }
dbus-daemon --config-file="$PRIVATE/session.conf" --nofork &
dbus-daemon --config-file="$PRIVATE/system.conf" --nofork &
until_there "$PRIVATE/run/session"; until_there "$PRIVATE/run/system"
gjs "$HERE/system.js" > "$PRIVATE/system.log" 2>&1 &
timeout 20 bash -c "until grep -q ready $PRIVATE/system.log; do sleep 0.1; done"
pipewire > "$PRIVATE/pipewire.log" 2>&1 &
until_there "$PRIVATE/run/pipewire-0"
wireplumber > "$PRIVATE/wireplumber.log" 2>&1 &
more=(); for size in $MONITORS; do more+=(--virtual-monitor "$size"); done
[ -n "$X11" ] || more+=(--no-x11)
gnome-shell --headless --unsafe-mode --virtual-monitor "$SIZE" "${more[@]}" \
  --wayland-display private > "$PRIVATE/shell.log" 2>&1 &
echo $! > "$PRIVATE/shell.pid"
export WAYLAND_DISPLAY=private
shell() { gdbus call --session --dest org.gnome.Shell --object-path /org/gnome/Shell \
  --method org.gnome.Shell.Eval "$1" 2>/dev/null || true; }
until_true() { for _ in $(seq 100); do shell "$1" | grep -q true.*true && return; sleep 0.2; done
  echo "GNOME Shell never came to: $1" >&2; exit 1; }
# A session starts in the overview, which would keep the keyboard.
until_true "!Main.layoutManager._startingUp"
shell "Main.overview.hide()" > /dev/null
until_true "!Main.overview.visible && !Main.overview.animationInProgress"
shell "global.stage.set_key_focus(null)" > /dev/null
"$@"' _ "$@"
