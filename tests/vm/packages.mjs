// The packages on this system's own terms: with dpkg on Debian and Ubuntu, with pacman on Arch.
import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync } from 'node:fs';

const sh = command => execFileSync('sh', ['-c', command], { encoding: 'utf8' });
export const DIST = '/opt/dist';
/// Whether the desktop is tested too, which is where there is one.
export const desktop = existsSync('/usr/bin/gnome-shell');
const names = ['unifi-remote', ...(desktop ? ['unifi-remote-desktop'] : [])];
const pacman = existsSync('/usr/bin/pacman');

const ending = pacman ? /-\d[^-]*-\d+-x86_64\.pkg\.tar\.zst$/ : new RegExp(`_\\d[^_]*_${process.arch === 'x64' ? 'amd64' : 'arm64'}\\.deb$`);
const files = names.map(name => `${DIST}/${readdirSync(DIST).find(file => file.replace(ending, '') === name)}`);

const version = files[0].slice(DIST.length).match(/[-_](\d[\d.]*)[-_]/)[1];
const next = `${version}.1`;
const renumber = `sed -i 's/${version.replaceAll('.', '\\.')}/${next}/'`;

/// Makes the same packages again as the next version in /tmp and gives their paths.
function newer() {
  return files.map((file, i) => {
    const made = `/tmp/${names[i]}-new${pacman ? '.pkg.tar.zst' : '.deb'}`;
    sh(pacman
      ? `mkdir /tmp/new && cd /tmp/new && bsdtar -xpf ${file} && ${renumber} .PKGINFO && bsdtar --zstd -cf ${made} .PKGINFO .MTREE $(ls -A | grep -v '^\\.PKGINFO$\\|^\\.MTREE$') && rm -r /tmp/new`
      : `cd /tmp && dpkg-deb -R ${file} new && ${renumber} new/DEBIAN/control && dpkg-deb --root-owner-group -b new ${made} && rm -r new`);
    return made;
  });
}
const install = files => sh(`${pacman ? 'pacman -U --noconfirm' : 'dpkg -i'} ${files.join(' ')} 2>&1`);
const remove = () => sh(`${pacman ? 'pacman -R --noconfirm' : 'dpkg -r'} ${names.join(' ')} 2>&1`);

export const packages = {
  next,
  install: () => install(files),
  update: () => install(newer()),
  remove,
  /// Removes everything. Pacman leaves the state and says how to delete it.
  purge() {
    if (!pacman) return sh(`dpkg --purge ${names.join(' ')} 2>&1`);
    const said = remove();
    const advice = said.match(/To delete them: sudo (rm -r \S+)/);
    return said + (advice ? sh(advice[1]) : '');
  },
  installed: () => names.concat('unifi-remote-desktop').filter((name, i, all) => all.indexOf(name) === i && sh(`${pacman ? 'pacman -Q' : 'dpkg-query -W -f \'${db:Status-Status}\''} ${name} 2> /dev/null || true`).match(/^(installed|unifi)/)),
  version: () => sh(pacman ? "pacman -Q unifi-remote | sed 's/.* //;s/-.*//'" : "dpkg-query -W -f '${Version}' unifi-remote").trim(),
};
