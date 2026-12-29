#!/bin/bash
# Builds one Arch package for Omarchy, in dist/: the service, the desktop helper for Hyprland and
# GNOME, the settings window and the bar widget. It needs no Debian tools.
# usage: packaging/omarchy/build.sh      on Arch Linux with base-devel and rust, not as root
set -euo pipefail
cd "$(dirname "$0")/../.."
repo=$PWD
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$repo/target/omarchy}
cargo build --locked --release -p unifi-remote-agent -p desktop -p question -p window --bins

mkdir -p dist
dist=$repo/dist
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/root
put() { install -D -m "$1" "$2" "$root/$3"; }

for program in unifi-remote-agent unifi-remote-agent-desktop unifi-remote-agent-question unifi-remote-window; do
    put 755 "$CARGO_TARGET_DIR/release/$program" usr/bin/$program
done
ln -s unifi-remote-agent "$root/usr/bin/unifi-remote"
for unit in agent connect drives; do
    put 644 packaging/unifi-remote-$unit.service usr/lib/systemd/system/unifi-remote-$unit.service
done
put 644 packaging/unifi-remote-session.service usr/lib/systemd/user/unifi-remote-session.service
mkdir -p "$root/usr/lib/systemd/user/graphical-session.target.wants"
ln -s ../unifi-remote-session.service "$root/usr/lib/systemd/user/graphical-session.target.wants/"
put 644 packaging/85-unifi-remote-linux.rules usr/lib/udev/rules.d/85-unifi-remote-linux.rules
put 644 packaging/org.unifi-remote-linux.policy usr/share/polkit-1/actions/org.unifi-remote-linux.policy
put 644 packaging/pam-other etc/pam.d/unifi-remote-agent
id=org.unifi-remote-linux.Window
put 644 packaging/window/$id.desktop usr/share/applications/$id.desktop
put 644 packaging/window/$id.service usr/share/dbus-1/services/$id.service
put 644 packaging/window/$id.svg usr/share/icons/hicolor/scalable/apps/$id.svg
for icon in $id $id-connected $id-off; do
    put 644 "packaging/window/$icon-symbolic.svg" "usr/share/icons/hicolor/symbolic/apps/$icon-symbolic.svg"
done
# The bar widget stands in for the tray icon, so the tray does not start by itself.
widget=io.github.mattvv.unifi-remote
for file in omarchy/$widget/*; do
    put 644 "$file" usr/share/unifi-remote/omarchy/$widget/"${file##*/}"
done
put 755 omarchy/unifi-remote-bar usr/bin/unifi-remote-bar
doc=usr/share/doc/unifi-remote
put 644 docs/control.md $doc/control.md
put 644 docs/desktop.md $doc/desktop.md
put 644 packaging/answers.example $doc/answers.example
put 644 LICENSE usr/share/licenses/unifi-remote-omarchy/LICENSE
put 644 crates/console/fonts/LICENSE usr/share/licenses/unifi-remote-omarchy/DejaVu-LICENSE

# The same maintainer scripts as the other Arch packages.
{
    for script in postinst prerm postrm; do
        printf '%s() {\n%s\n}\n' $script "$(sed 1d packaging/$script)"
    done
    cat <<'END'
post_install() { postinst configure ''; echo 'Put the widget on the Omarchy bar with: unifi-remote-bar'; }
post_upgrade() { postinst configure "$2"; }
pre_remove() { pkill -f '^/usr/bin/unifi-remote-window' || true; prerm remove; }
post_remove() {
    postrm remove
    if [ -d /var/lib/unifi-remote-agent ]; then
        echo 'The pairing and the settings are kept. To delete them: sudo rm -r /var/lib/unifi-remote-agent'
    fi
    if [ -d /var/lib/unifi-remote-linux ]; then
        echo 'The sign-ins to sites are kept. To delete them: sudo rm -r /var/lib/unifi-remote-linux'
    fi
}
END
} > "$work/unifi-remote-omarchy.install"
# Whoever builds this must not own what it installs.
tar -C "$root" --owner=0 --group=0 --numeric-owner -cf "$work/files.tar" .
{
    echo "pkgver=$version"
    echo "sha256sums=($(cd "$work" && sha256sum files.tar unifi-remote-omarchy.install | sed "s/ .*//;s/.*/'&'/" | paste -sd' '))"
    cat packaging/omarchy/PKGBUILD
} > "$work/PKGBUILD"
cd "$work"
PKGDEST=$dist PKGEXT=.pkg.tar.zst CARCH=x86_64 makepkg --clean --force --nodeps --noconfirm --nosign
cd "$dist"
if bsdtar -tvf "unifi-remote-omarchy-$version-${PKGREL:-1}-x86_64.pkg.tar.zst" | awk '{ print $3, $4 }' | grep -qv '^root root$'; then
    echo "the package holds files that root does not own" >&2
    exit 1
fi
