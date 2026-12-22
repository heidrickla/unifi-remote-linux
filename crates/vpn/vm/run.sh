#!/bin/sh
# Boots a throwaway virtual machine that tests the VPN against real WireGuard servers, with every
# network inside the machine. Nothing of it touches the network of the host.
# usage: vm/run.sh <folder with account, mock-console and the test's programs> <work folder> [<test>]
# The test is vm-test with the program vpn, or split-vm with the program split.
# Needs docker and /dev/kvm. Run it as root, so that files keep their owners.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bin=$(realpath "$1") work=$2 test=${3:-vm-test}
mkdir -p "$work" && work=$(realpath "$work")
root=$work/root
docker build -q -t uur-vpn-vm "$here" > /dev/null
docker build -q -t uur-vpn-qemu -f "$here/qemu.Dockerfile" "$here" > /dev/null
if [ ! -e "$root/etc/uur-ready" ]; then
  mkdir -p "$root"
  id=$(docker create uur-vpn-vm)
  docker export "$id" | tar -x -C "$root"
  docker rm "$id" > /dev/null
  rm -f "$root/.dockerenv" "$root/etc/resolv.conf"
  ln -s /run/systemd/resolve/stub-resolv.conf "$root/etc/resolv.conf"
  echo vm > "$root/etc/hostname"
  echo "127.0.0.1 localhost vm" > "$root/etc/hosts"
  cat > "$root/etc/systemd/system/test.service" <<'UNIT'
[Unit]
After=multi-user.target
[Service]
Type=oneshot
ExecStart=/opt/bin/test
StandardOutput=file:/dev/ttyS0
StandardError=file:/dev/ttyS0
UNIT
  ln -s ../test.service "$root/etc/systemd/system/multi-user.target.wants/test.service" 2> /dev/null ||
    { mkdir -p "$root/etc/systemd/system/multi-user.target.wants" && ln -s ../test.service "$root/etc/systemd/system/multi-user.target.wants/test.service"; }
  cp "$root"/boot/vmlinuz-* "$work/vmlinuz"
  cp "$root"/boot/initrd.img-* "$work/initrd"
  touch "$root/etc/uur-ready"
fi
mkdir -p "$root/opt/bin"
cp "$bin"/* "$root/opt/bin/"
ln -sf "$test" "$root/opt/bin/test"
rm -f "$work/console"
docker run --rm --name "uur-vpn-$(basename "$work")" --network none --device /dev/kvm --memory 3g -v "$work:/work" uur-vpn-qemu sh -c '
  rm -f /work/disk && truncate -s 3G /work/disk && mke2fs -q -t ext4 -d /work/root /work/disk
  timeout 1500 qemu-system-x86_64 -enable-kvm -cpu host -smp 2 -m 1536 -display none -monitor none -nic none \
    -kernel /work/vmlinuz -initrd /work/initrd -append "root=/dev/vda rw console=ttyS0 quiet loglevel=3 systemd.show_status=no" \
    -drive file=/work/disk,if=virtio,format=raw,cache=unsafe -serial file:/work/console; rm -f /work/disk'
sed 's/\r$//' "$work/console" | grep -aE '^(ok|FAIL|==|     |ALL OK)' || true
grep -aq '^ALL OK' "$work/console"
