#!/bin/bash
# Makes the Arch packages from the Debian ones that packaging/build.sh made, next to them in dist/.
# usage: packaging/arch/build.sh      on Arch Linux with base-devel, not as root
set -euo pipefail
cd "$(dirname "$0")/../.."
dist=$(realpath "${DIST:-dist}")
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$dist/unifi-remote_${version}_amd64.deb" "$work/server.deb"
cp "$dist/unifi-remote-desktop_${version}_amd64.deb" "$work/desktop.deb"

# The maintainer scripts are the Debian ones, called with the words that dpkg would use. Pacman has
# no purge, so what removing the package leaves is named instead.
{
    for script in postinst prerm postrm; do
        printf '%s() {\n%s\n}\n' $script "$(sed 1d packaging/$script)"
    done
    cat <<'END'
post_install() { postinst configure ''; }
post_upgrade() { postinst configure "$2"; }
pre_remove() { prerm remove; }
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
} > "$work/unifi-remote.install"
printf 'pre_remove() {\nset -- remove\n%s\n}\n' "$(sed 1d packaging/prerm-desktop)" > "$work/unifi-remote-desktop.install"

cd "$work"
{
    echo "pkgver=$version"
    echo "sha256sums=($(sha256sum server.deb desktop.deb unifi-remote.install unifi-remote-desktop.install | sed "s/ .*//;s/.*/'&'/" | paste -sd' '))"
} | cat - "$OLDPWD/packaging/arch/PKGBUILD" > PKGBUILD
PKGDEST=$dist PKGEXT=.pkg.tar.zst CARCH=x86_64 makepkg --clean --force --nodeps --noconfirm --nosign
cd "$dist"
sha256sum -- unifi-remote*"$version"* > SHA256SUMS
cat SHA256SUMS
