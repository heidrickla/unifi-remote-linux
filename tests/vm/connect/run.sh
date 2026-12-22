#!/bin/sh
# Tests the sign-ins with everything they connect, as installed, in a throwaway virtual machine:
# an update from an older version, a restart and the removal included. All networks are inside it.
# usage: tests/vm/connect/run.sh <debian|ubuntu> <directory with the new packages, mock, mock-helper
#        and mock-console> <directory with the old packages> <directory with playwright-core and
#        chrome-headless-shell-linux64> <work directory>
# debian is a server without NetworkManager and systemd-resolved, ubuntu a GNOME desktop with both.
# On ubuntu, TEST=sharing tests screen sharing instead, and TEST=window the settings window and the
# tray icon from the first installation on.
# Leaves the console's output and pictures of what failed (shots) in the work directory.
# Needs docker and /dev/kvm. Run it as root, so that files keep their owners.
set -eu
repo=$(cd "$(dirname "$0")/../../.." && pwd)
system=$1 bin=$2 old=$3 browser=$4 work=$5
root=$work/root
sh "$repo/tests/vm/connect/images.sh" "$system"
docker build -q -t uur-vpn-qemu -f "$repo/crates/vpn/vm/qemu.Dockerfile" "$repo/crates/vpn/vm" > /dev/null
rm -rf "$root" "$work/shots"
mkdir -p "$root"
id=$(docker create "uur-connect-$system" true)
docker export "$id" | tar -x -C "$root"
docker rm "$id" > /dev/null
mkdir -p "$root/opt/repo/tests" "$root/opt/repo/packaging" "$root/opt/bin" "$root/opt/dist" "$root/opt/browser" "$root/opt/shots" "$root/opt/old"
cp -r "$repo/tests/e2e" "$repo/tests/vm" "$repo/tests/window" "$root/opt/repo/tests/"
cp "$bin/mock" "$bin/mock-helper" "$bin/mock-console" "$root/opt/bin/"
cp "$bin"/unifi-remote_*_amd64.deb "$root/opt/dist/package.deb"
cp "$old"/unifi-remote_*_amd64.deb "$root/opt/old/package.deb"
if [ "$system" = ubuntu ]; then
    cp "$bin"/unifi-remote-desktop_*_amd64.deb "$root/opt/dist/desktop.deb"
    cp "$old"/unifi-remote-desktop_*_amd64.deb "$root/opt/old/desktop.deb"
    cp "$repo/crates/desktop/examples/private_session/target.js" "$root/opt/target.js"
    ln -sf /run/systemd/resolve/stub-resolv.conf "$root/etc/resolv.conf"
fi
if [ "${TEST:=test}" = window ]; then
    cp "$bin"/unifi-remote*_amd64.deb "$bin/SHA256SUMS" "$root/opt/dist/"
    cp "$repo/packaging/install.sh" "$root/opt/repo/packaging/"
    # Lets the test press keys, also in the shell's own questions for a password.
    mkdir -p "$root/etc/systemd/user/org.gnome.Shell@.service.d"
    printf '[Service]\nExecStart=\nExecStart=/usr/bin/gnome-shell --mode=%%i --unsafe-mode\n' \
      > "$root/etc/systemd/user/org.gnome.Shell@.service.d/test.conf"
fi
cp -r "$browser/playwright-core" "$browser/chrome-headless-shell-linux64" "$root/opt/browser/"
sed "s|ExecStart=.*|ExecStart=/usr/bin/env node /opt/repo/tests/vm/connect/$TEST.mjs|; /^ExecStopPost/d" \
  "$repo/tests/vm/test.service" > "$root/etc/systemd/system/test.service"
ln -sf /etc/systemd/system/test.service "$root/etc/systemd/system/multi-user.target.wants/test.service"
echo vm > "$root/etc/hostname"
echo "127.0.0.1 localhost vm" > "$root/etc/hosts"
rm -f "$root/.dockerenv" "$work/console"
cp "$root"/boot/vmlinuz-* "$work/vmlinuz"
cp "$root"/boot/initrd.img-* "$work/initrd"
# Two network cards on one cable: the machine's own, and the port of the switch that it leads to.
docker run --rm --init --name "uur-connect-$system-$(basename "$work")" --network none --device /dev/kvm --memory 7g --cpus 6 \
  -v "$work:/work" uur-vpn-qemu sh -c '
  rm -f /work/disk && truncate -s 10G /work/disk && mke2fs -q -t ext4 -d /work/root /work/disk
  timeout 1500 qemu-system-x86_64 -enable-kvm -cpu host -smp 4 -m '"${MEM:-3072}"' -display none -vga '"${VGA:-std}"' -monitor none \
    -kernel /work/vmlinuz -initrd /work/initrd \
    -append "root=/dev/vda rw console=ttyS0 quiet loglevel=3 noresume systemd.show_status=no" \
    -drive file=/work/disk,if=virtio,format=raw,cache=unsafe -nic none \
    -netdev hubport,id=own,hubid=1 -device virtio-net-pci,netdev=own,mac=52:54:00:00:00:01 \
    -netdev hubport,id=port,hubid=1 -device virtio-net-pci,netdev=port,mac=52:54:00:00:00:02 \
    -serial file:/work/console
  debugfs -R "rdump /opt/shots /work" /work/disk 2> /dev/null; rm -f /work/disk'
rm -rf "$root"
sed 's/\r$//' "$work/console" | grep -aE '^(ok|FAIL|==|     |ALL OK)' || true
grep -aq '^ALL OK' "$work/console"
