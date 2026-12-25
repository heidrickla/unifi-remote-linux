#!/bin/sh
# Builds, in dist/: unifi-remote_<version>_<arch>.deb, a plain tarball of the same files,
# unifi-remote-desktop_<version>_<arch>.deb with the programs for a desktop, and their SHA-256 sums.
# usage: packaging/build.sh [amd64|arm64] [server|desktop]
# With the last word it builds only the first two files or only the desktop package; the two parts
# share no compiled code, so the release workflow builds them side by side.
# needs cargo-zigbuild, zig, dpkg-dev, and the headers of GStreamer, GTK 4 and libadwaita
# zig links the service against an old glibc, so one build runs on every distribution from 2020 on.
# The desktop's programs are linked against the libraries of the system they are built on. For
# another architecture that system needs its cross compiler and those headers, as Debian has them.
# packaging/arch/build.sh makes the Arch packages from the .deb files.
set -eu
cd "$(dirname "$0")/.."
arch=${1:-amd64}
case $arch in
amd64) target=x86_64-unknown-linux-gnu ;;
arm64) target=aarch64-unknown-linux-gnu ;;
*) echo "unknown architecture: $arch" >&2; exit 2 ;;
esac
part=${2:-all}
case $part in all | server | desktop) ;; *) echo "unknown part: $part" >&2; exit 2 ;; esac
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
targets=${CARGO_TARGET_DIR:-target}
mkdir -p "${DIST:=dist}"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
put() { install -D -m "$1" "$2" "$root/$3"; }
control() { # <package> <depends> <further fields> <description>
    mkdir -p "$root/DEBIAN"
    cat > "$root/DEBIAN/control" <<END
Package: $1
Version: $version
Architecture: $arch
Maintainer: unifi-remote-linux developers <noreply@localhost>
Installed-Size: $(du -sk --apparent-size "$root/usr" | cut -f1)
Depends: $2
$3
Section: net
Priority: optional
Description: $4
END
}
pack() { dpkg-deb --root-owner-group --build "$root" "$DIST/${1}_${version}_$arch.deb"; }

if [ "$part" != desktop ]; then
cargo zigbuild --locked --release --target "$target.2.31" -p unifi-remote-agent
root=$work/server
mkdir -p "$root"
chmod 755 "$root"
doc=usr/share/doc/unifi-remote
put 755 "$targets/$target/release/unifi-remote-agent" usr/bin/unifi-remote-agent
ln -s unifi-remote-agent "$root/usr/bin/unifi-remote"
put 644 packaging/unifi-remote-agent.service usr/lib/systemd/system/unifi-remote-agent.service
put 644 packaging/unifi-remote-connect.service usr/lib/systemd/system/unifi-remote-connect.service
put 644 packaging/unifi-remote-drives.service usr/lib/systemd/system/unifi-remote-drives.service
put 644 packaging/unifi-remote-session.service usr/lib/systemd/user/unifi-remote-session.service
mkdir -p "$root/usr/lib/systemd/user/graphical-session.target.wants"
ln -s ../unifi-remote-session.service "$root/usr/lib/systemd/user/graphical-session.target.wants/"
put 644 packaging/85-unifi-remote-linux.rules usr/lib/udev/rules.d/85-unifi-remote-linux.rules
put 644 packaging/org.unifi-remote-linux.policy usr/share/polkit-1/actions/org.unifi-remote-linux.policy
put 644 packaging/pam-debian etc/pam.d/unifi-remote-agent
put 644 packaging/pam-other $doc/pam-other
put 644 packaging/answers.example $doc/answers.example
put 644 LICENSE $doc/copyright
put 644 crates/console/fonts/LICENSE $doc/DejaVu-LICENSE
put 644 docs/control.md $doc/control.md
tar -C "$root" --owner=0 --group=0 --sort=name -czf "$DIST/unifi-remote-$version-linux-$arch.tar.gz" etc usr
control unifi-remote "libc6 (>= 2.31), login, libpam-runtime, systemd" \
    "Recommends: polkitd | policykit-1, cifs-utils, nftables
Suggests: unifi-remote-desktop, network-manager, systemd-resolved, gvfs-backends" \
    "open this computer from UniFi Site Manager (unofficial)
 An agent for UniFi Remote Desktop on Linux. Alone it shows a text console, so
 it also suits a server. With the package unifi-remote-desktop it shows the
 desktop of the person who is signed in, and has a window for its settings. Not
 made or supported by Ubiquiti.
 Set it up with: sudo unifi-remote setup. The same package signs in to UniFi
 sites for VPN, split VPN, WiFi, wired networks and drives, with: unifi-remote
 login"
echo /etc/pam.d/unifi-remote-agent > "$root/DEBIAN/conffiles"
install -m 755 packaging/postinst packaging/prerm packaging/postrm "$root/DEBIAN/"
pack unifi-remote
fi

if [ "$part" != server ]; then
triplet=$(dpkg-architecture -a "$arch" -q DEB_HOST_MULTIARCH 2> /dev/null)
if PKG_CONFIG_LIBDIR=/usr/lib/$triplet/pkgconfig:/usr/share/pkgconfig pkg-config --exists gstreamer-app-1.0 libadwaita-1; then
    [ "$(dpkg --print-architecture)" = "$arch" ] || export PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_LIBDIR="/usr/lib/$triplet/pkgconfig:/usr/share/pkgconfig" \
        CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
    cargo build --locked --release --target "$target" -p desktop -p question -p window --bins
    root=$work/desktop
    mkdir -p "$root" "$work/shlibs/debian"
    chmod 755 "$root"
    for program in unifi-remote-agent-desktop unifi-remote-agent-question unifi-remote-window; do
        put 755 "$targets/$target/release/$program" usr/bin/$program
    done
    id=org.unifi-remote-linux.Window
    put 644 packaging/window/$id.desktop usr/share/applications/$id.desktop
    put 644 packaging/window/$id.service usr/share/dbus-1/services/$id.service
    put 644 packaging/window/$id.Tray.desktop etc/xdg/autostart/$id.Tray.desktop
    put 644 packaging/window/$id.svg usr/share/icons/hicolor/scalable/apps/$id.svg
    for icon in $id $id-connected $id-off; do
        put 644 "packaging/window/$icon-symbolic.svg" "usr/share/icons/hicolor/symbolic/apps/$icon-symbolic.svg"
    done
    put 644 LICENSE usr/share/doc/unifi-remote-desktop/copyright
    put 644 docs/desktop.md usr/share/doc/unifi-remote-desktop/desktop.md
    : > "$work/shlibs/debian/control"
    libraries=$(cd "$work/shlibs" && DEB_HOST_ARCH=$arch dpkg-shlibdeps -O "$root"/usr/bin/* | sed -n 's/^shlibs:Depends=//p')
    control unifi-remote-desktop "unifi-remote (= $version), $libraries, gstreamer1.0-pipewire, gstreamer1.0-gl, gstreamer1.0-plugins-base, gstreamer1.0-plugins-bad, pkexec, xwayland" \
        "Recommends: gstreamer1.0-plugins-ugly
Suggests: gstreamer1.0-plugins-extra" \
        "settings window for unifi-remote, and the GNOME desktop in it (unofficial)
 The parts of unifi-remote for a computer with a desktop. A window and a tray
 icon set it up, show who is connected, and sign in to UniFi sites for VPN, WiFi
 and drives, all without a terminal. On GNOME with Wayland a viewer also sees and
 controls the desktop of the person who is signed in, and that person is asked
 before a UniFi site may see it. Not made or supported by Ubiquiti."
    echo /etc/xdg/autostart/$id.Tray.desktop > "$root/DEBIAN/conffiles"
    install -m 755 packaging/prerm-desktop "$root/DEBIAN/prerm"
    pack unifi-remote-desktop
else
    echo "no GStreamer and libadwaita headers for $arch here, so no unifi-remote-desktop" >&2
fi
fi
(cd "$DIST" && sha256sum -- unifi-remote*"$version"* > SHA256SUMS && cat SHA256SUMS)
