#!/bin/sh
# Runs the tests of nm and files that need a machine of their own, in a virtual machine under KVM.
# usage: tests/net-files-vm/run.sh <directory with nm-vm, nm, files-vm and files> <work directory> [test...]
# The first two are the test program and the example of `nm`, the others those of `files`:
#   cargo test --no-run -p nm -p files && cargo build --examples -p nm -p files
# Needs docker, /dev/kvm and e2fsprogs, and root so that files keep their owners. The disk is made
# once and never written to; remove <work directory>/disk after a change to the Dockerfile.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bin=$1 work=$2
shift 2
[ $# -gt 0 ] || set -- nm-vm files-vm
mkdir -p "$work"
new=$(mktemp -d "$work/new.XXXXXX")
if [ ! -f "$work/disk" ]; then
  docker build -q -t uur-net-files-vm "$here" > /dev/null
  mkdir "$new/root"
  id=$(docker create uur-net-files-vm)
  docker export "$id" | tar -x -C "$new/root"
  docker rm "$id" > /dev/null
  rm -f "$new/root/.dockerenv"
  echo vm > "$new/root/etc/hostname"
  cp "$new"/root/boot/vmlinuz-* "$work/vmlinuz"
  cp "$new"/root/boot/initrd.img-* "$work/initrd"
  truncate -s 3G "$new/disk"
  mke2fs -q -t ext4 -d "$new/root" "$new/disk"
  mv "$new/disk" "$work/disk"
fi
docker build -q -t uur-net-files-qemu - > /dev/null <<'END'
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends qemu-system-x86 seabios ipxe-qemu && rm -rf /var/lib/apt/lists/*
END
mkdir "$new/tests"
cp "$bin/nm-vm" "$bin/nm" "$bin/files-vm" "$bin/files" "$new/tests/"
cat > "$new/tests/run" <<END
for t in $*; do
  echo "== \$t"
  /opt/tests/\$t && continue
  echo "FAIL: \$t"
  tail -n 30 /run/t/*.log
  journalctl --no-pager -n 60 -u NetworkManager -u wpa_supplicant
done
echo ALL DONE
END
truncate -s 1G "$new/tests.img"
mke2fs -q -t ext4 -d "$new/tests" "$new/tests.img"
mv "$new/tests.img" "$work/tests.img"
rm -r "${new:?}"
rm -f "$work/console"
docker run --rm --init --network none --device /dev/kvm --memory 3g --cpus 4 -v "$work:/work" uur-net-files-qemu \
  timeout 1200 qemu-system-x86_64 -enable-kvm -cpu host -smp 4 -m 2048 -display none -no-reboot -monitor none \
  -kernel /work/vmlinuz -initrd /work/initrd \
  -append "root=/dev/vda rw console=ttyS0 quiet loglevel=3 noresume systemd.show_status=no systemd.mask=serial-getty@ttyS0.service" \
  -drive file=/work/disk,if=virtio,format=raw,snapshot=on -drive file=/work/tests.img,if=virtio,format=raw,snapshot=on \
  -nic user,model=virtio,restrict=on -serial file:/work/console || true
sed 's/\r$//' "$work/console" | sed -n '/== /,$p'
grep -aq '^ALL DONE' "$work/console" && ! grep -aqE '^FAIL' "$work/console"
