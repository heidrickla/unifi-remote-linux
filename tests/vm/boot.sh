#!/bin/sh
# Boots the disk that make-disk.sh made, shows the test's output and ends with its result.
# usage: tests/vm/boot.sh <work directory>
# With ARCH=arm64 it emulates that processor, which takes many times longer. With SOAK=<minutes> it
# runs one long session instead, on the ubuntu disk.
set -eu
if [ "${ARCH:-amd64}" = arm64 ]; then
    slow=10 console=ttyAMA0
    machine="qemu-system-aarch64 -M virt -cpu cortex-a76 -accel tcg,thread=multi"
else
    slow=1 console=ttyS0
    machine="qemu-system-x86_64 -enable-kvm -cpu host -vga ${VGA:-none}"
fi
# shellcheck disable=SC2086
timeout $((900 * slow + ${SOAK:-0} * 60)) $machine -smp 4 -m "${MEM:-2048}" -display none -no-reboot -monitor none \
  -kernel "$1/vmlinuz" -initrd "$1/initrd" -append "root=/dev/vda rw console=$console quiet loglevel=3 systemd.show_status=no systemd.setenv=SLOW=$slow${SOAK:+ systemd.setenv=SOAK=$SOAK}" \
  -drive "file=$1/disk,if=virtio,format=raw,cache=unsafe" -nic user,model=virtio,restrict=on -serial "file:$1/console" || true
sed 's/\r$//' "$1/console" | grep -aE '^(ok|FAIL|     |\||ALL OK)' || true
grep -aq '^ALL OK' "$1/console"
