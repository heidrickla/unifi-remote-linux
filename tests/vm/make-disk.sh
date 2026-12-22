#!/bin/sh
# Makes the disk of a throwaway virtual machine that installs the built packages and tests them.
# usage: tests/vm/make-disk.sh <debian|ubuntu|arch> <directory with the packages> <directory with mock
#        and mock-helper> <directory with playwright-core and chrome-headless-shell-linux64> <work directory>
# debian is a server and gets the one package, ubuntu and arch have a GNOME desktop and get both.
# With ARCH=arm64 the machine is an arm64 one, with Debian's browser in place of the one given.
# Its image needs a builder that runs arm64 programs, such as one made with: docker buildx create
# Needs docker and e2fsprogs. Run it as root, so that files keep their owners.
set -eu
repo=$(cd "$(dirname "$0")/../.." && pwd)
system=$1 packages=$2 bin=$3 browser=$4 work=$5
arch=${ARCH:-amd64}
root=$work/root
mkdir -p "$root"
docker build -q --load --platform "linux/$arch" -t "uur-vm-$system-$arch" "$repo/tests/vm/$system" > /dev/null
id=$(docker create --platform "linux/$arch" "uur-vm-$system-$arch" true)
docker export "$id" | tar -x -C "$root"
docker rm "$id" > /dev/null
mkdir -p "$root/opt/repo/tests" "$root/opt/repo/packaging" "$root/opt/bin" "$root/opt/browser" "$root/opt/shots" "$root/opt/dist"
cp -R "$repo/tests/e2e" "$repo/tests/vm" "$root/opt/repo/tests/"
cp "$repo/packaging/install.sh" "$root/opt/repo/packaging/"
cp "$bin/mock" "$bin/mock-helper" "$root/opt/bin/"
cp "$packages"/unifi-remote* "$packages/SHA256SUMS" "$root/opt/dist/"
cp "$repo/crates/desktop/examples/private_session/target.js" "$root/opt/target.js"
cp -R "$browser/playwright-core" "$root/opt/browser/"
if [ "$arch" = amd64 ]; then
    cp -R "$browser/chrome-headless-shell-linux64" "$root/opt/browser/"
else
    mkdir "$root/opt/browser/chrome-headless-shell-linux64"
    ln -s /usr/bin/chromium-headless-shell "$root/opt/browser/chrome-headless-shell-linux64/chrome-headless-shell"
fi
cp "$repo/tests/vm/test.service" "$root/etc/systemd/system/"
mkdir -p "$root/etc/systemd/system/multi-user.target.wants"
ln -sf /etc/systemd/system/test.service "$root/etc/systemd/system/multi-user.target.wants/test.service"
echo vm > "$root/etc/hostname"
echo "127.0.0.1 localhost vm" > "$root/etc/hosts"
rm -f "$root/.dockerenv"
cp "$root"/boot/vmlinuz-* "$work/vmlinuz"
cp "$root"/boot/initrd.img-* "$work/initrd"
truncate -s 8G "$work/disk"
mke2fs -q -t ext4 -d "$root" "$work/disk"
rm -rf "$root"
