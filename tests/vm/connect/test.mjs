// The sign-ins as a person has them, on a server and on a GNOME desktop: an older version with a
// paired Remote Desktop is updated, then a site is signed in to and everything it offers is
// connected, used, restarted and removed again. Runs as root in the machine that run.sh boots.
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { assert, begin, cli, free, joined, leave, run, same, sleep, status, type, until, ask } from '../../e2e/harness.mjs';
import { ACCOUNTS, CONNECT, DIRECT, DRIVE, GATEWAY, LAN, PAIRED, PASSWORD, RADIUS, REMOTE, WEB, WORLD, desktop, person, prepare, property, say, seen, sh, signedIn, site_, states } from './machine.mjs';

const PACKAGES = `/opt/dist/package.deb ${desktop ? '/opt/dist/desktop.deb' : ''}`;
const again = existsSync('/opt/restarted');

// ---- The person ----

const account = async () => {
  const { accounts } = JSON.parse(await person(['account', '--json'], { quiet: true }));
  return accounts.find(one => one.computer === !desktop) ?? {};
};
const site = async () => (await account()).sites?.[0] ?? {};

/// What another program could have on this computer and what we must leave as it was.
function everything() {
  return sh(`ip -o addr | grep -v 'wlan\\|dynamic' | sed 's/ valid_lft.*//; s/ *preferred_lft.*//' | sort
    ip rule; ip -6 rule; ip route show table all | grep -v ' dhcp \\|wlan\\|10\\.7[12]\\.' | sort
    nft list ruleset; grep -v '/run/user/\\|/proc/sys/fs/binfmt_misc\\|/run/credentials\\|/var/lib/unifi' /proc/mounts | cut -d' ' -f1-3 | sort
    cat /etc/resolv.conf; ${existsSync('/run/systemd/resolve') ? 'resolvectl dns | grep -v "^Link.*: *$"; resolvectl domain | grep -v "^Link.*: *$"' : 'true'}
    find /etc/ssl /etc/pki /etc/NetworkManager /run/NetworkManager/system-connections /mnt /usr/local/share -not -type d -print 2> /dev/null | sort | xargs -r -d '\\n' sha256sum 2> /dev/null
    ls -d /mnt/* 2> /dev/null || true
    find / -xdev \\( -path /proc -o -path /opt -o -path /tmp -o -path /var/lib/dpkg -o -path /sys -o -path /run -o -path ${PAIRED} -o -path /var/tmp -o -path '/var/lib/systemd' \\) -prune -o -iname '*unifi*' -not -path ${ACCOUNTS} -not -path /etc/pki/unifi-remote-linux -print | sort`);
}
function differs(before, after) {
  const [a, b] = [before, after].map(text => text.split('\n'));
  return [...a.filter(line => !b.includes(line)).map(line => `- ${line}`), ...b.filter(line => !a.includes(line)).map(line => `+ ${line}`)].join('\n');
}
/// What changed since before the first sign-in, besides the service being switched on.
const leftOver = () => differs(clean, everything()).split('\n').filter(line => line && !line.endsWith(`wants/${CONNECT}`));
/// NetworkManager's profiles: Ubuntu's keeps them as netplan's files.
const profiles = () => sh(`ls -d /etc/netplan/* /etc/NetworkManager/system-connections/* /run/NetworkManager/system-connections/* 2> /dev/null; nmcli -g NAME,UUID connection`);
const paired = () => sh(`cat ${PAIRED}/*.json | sha256sum`);
const limits = () => sh(`systemctl show ${REMOTE} -p CapabilityBoundingSet,ProtectSystem,ProtectHome,PrivateTmp,PrivateDevices,NoNewPrivileges,RestrictNamespaces,SystemCallFilter,RestrictAddressFamilies,ReadWritePaths,MemoryDenyWriteExecute,ProtectKernelTunables,ProtectKernelModules`);
const shot = page => page.screenshot({ path: `/opt/shots/${Date.now()}.png` });
const online = () => until('Remote Desktop online', async () => (await status().catch(() => ({}))).connection === 'online', 60);

/// Does something while somebody watches this computer, which must not notice.
async function watched(work) {
  const page = await joined();
  const pid = property(REMOTE, 'MainPID');
  await work(page);
  const now = await status();
  assert(now.session && property(REMOTE, 'MainPID') === pid, 'the Remote Desktop session ended');
  await leave(page);
}
/// Answers the questions for a password that the desktop shows over everything else, until the work
/// that they hold up is done.
async function confirmed(page, work) {
  let done = false;
  const working = work.finally(() => { done = true; });
  working.catch(() => {});
  while (!done) {
    await sleep(4000);
    await shot(page);
    if (!done) await type(page, `${PASSWORD}\n`);
  }
  return working;
}
/// Names inside the site need systemd-resolved, which the server has not.
const named = () => same(sh('getent ahostsv4 inside.acme.lan | cut -d" " -f1 | sort -u || true'), desktop ? LAN : '', 'a name of the site');

let clean;
const first = {
  async 'the older version is paired'() {
    sh(`dpkg -i /opt/old/*.deb 2>&1`);
    writeFileSync('/root/answers', '');
    await cli(['setup', '--answers', '/root/answers'], { input: `${await ask('code')}\n` });
    await online();
    say(`version ${sh("dpkg-query -W -f '${Version}' unifi-remote")}, ${states(REMOTE)}`);
  },
  async 'the update keeps the pairing and changes nothing else'() {
    const before = [paired(), limits(), sh('systemctl list-units --no-legend --plain "unifi*" | cut -d" " -f1')];
    const all = everything();
    sh(`dpkg -i ${PACKAGES} 2>&1`);
    await online();
    same([paired(), limits(), sh('systemctl list-units --no-legend --plain "unifi*" | cut -d" " -f1')], before, 'pairing, limits, units');
    same(states(CONNECT), 'inactive disabled', 'the service for sign-ins');
    assert(!existsSync(ACCOUNTS) && !existsSync('/etc/pki/unifi-remote-linux'), 'folders before anybody signed in');
    const more = differs(all, everything()).split('\n').filter(line => line && !/ \/(usr|etc\/xdg\/autostart)\//.test(line));
    same(more, [], 'what the update changed');
    await leave(await joined());
  },
  async 'without a sign-in every command says what to do'() {
    for (const args of [['vpn', 'connect'], ['wifi', 'join'], ['drives', 'mount'], ['logout']]) {
      const said = await person(args, { fails: true, quiet: true });
      assert(said.includes('Sign in with: unifi-remote login'), said);
    }
    clean = everything();
  },
  async 'a site is signed in to by link'() {
    const link = site_.servers().links.organization;
    if (desktop) {
      await watched(async page => {
        const said = await confirmed(page, person(['login'], { input: `${link}\n` }));
        assert(said.includes('Signed in to Acme Test'), said);
      });
      await until('the session unit', async () => (await account()).desktop);
    } else {
      assert((await person(['login'], { input: `${link}\n` })).includes('Signed in to Acme Test'), 'words');
    }
    same(states(CONNECT), 'active enabled', 'the service for sign-ins');
    await person(['account']);
    same(leftOver(), [], 'what a sign-in alone changes');
  },
  async 'the site is reachable over the cloud and by its console'() {
    const cloud = await until('the cloud', async () => { const { cloud } = await site(); return cloud?.up && cloud; }, 30);
    say(JSON.stringify(cloud));
  },
  async 'the service rests when nothing happens'() {
    const used = () => Number(property(CONNECT, 'CPUUsageNSec')) / 1e9;
    await sleep(5000);
    const before = used();
    await sleep(20000);
    const seconds = used() - before;
    say(`${(seconds * 1000).toFixed(0)} ms of processor time in 20 s, ${(property(CONNECT, 'MemoryCurrent') / 1e6).toFixed(0)} MB`);
    assert(seconds < 1, `${seconds} s of processor time`);
  },
  async 'one VPN carries everything'() {
    same([seen(WEB), seen(LAN)], [DIRECT, ''], 'before');
    await watched(async () => {
      await person(['vpn', 'connect', '--everything']);
      same([seen(WEB), seen(LAN)], [GATEWAY, '10.9.0.2'], 'through it');
      // GNOME says that a connection failed when one that NetworkManager took for its own goes.
      if (desktop) same(sh('nmcli -g GENERAL.STATE,GENERAL.CONNECTION device show uur-vpn'), '10 (unmanaged)', 'the VPN to NetworkManager');
      named();
    });
    assert(desktop || (await person(['vpn'])).includes('does not use systemd-resolved'), 'nothing said about names');
  },
  async 'the split VPN takes its place, never both'() {
    await person(['vpn', 'connect', '--split']);
    same([seen(WEB), seen(LAN)], [DIRECT, '10.9.0.2'], 'only what was chosen');
    named();
    assert(sh('cat /proc/sys/net/ipv4/conf/uur*/src_valid_mark').includes('1'), 'the setting of its tunnel');
    await person(['vpn', 'connect', '--everything'], { quiet: true });
    same(seen(WEB), GATEWAY, 'back to one VPN');
  },
  async 'a killed service ends no Remote Desktop session, and comes back with its VPN'() {
    await watched(async () => {
      sh(`systemctl kill -s KILL ${CONNECT}`);
      await until('its VPN gone', () => seen(WEB) === DIRECT, 10);
      await until('its VPN back', () => seen(WEB) === GATEWAY, 60);
    });
  },
  async 'disconnecting leaves the network as it was'() {
    await person(['vpn', 'disconnect']);
    same(leftOver(), [], 'left');
    same(seen(WEB), DIRECT, 'the way out');
  },
  ...(desktop ? {
    async 'WiFi is joined only after a yes when another network is in use'() {
      sh('nmcli connection add type wifi con-name Home ssid Home wifi-sec.key-mgmt wpa-psk wifi-sec.psk the-persons-own; nmcli device wifi rescan || true');
      const network = () => sh('nmcli -g GENERAL.CONNECTION device show wlan0');
      await until('Home', () => { sh('nmcli -w 20 connection up Home || true'); return network() === 'Home'; }, 60);
      const refused = await person(['wifi', 'join'], { fails: true });
      assert(refused.includes('--interrupt') && network() === 'Home', refused);
      await person(['wifi', 'join'], { tty: true, input: 'n\n' });
      same(network(), 'Home', 'after a no');
      const own = profiles();
      await person(['wifi', 'join'], { tty: true, input: 'y\n' });
      assert(network().includes('Acme Office'), network());
      assert(sh('ip -4 addr show wlan0').includes('10.71.1.'), 'an address there');
      await person(['wifi']);
      await person(['wifi', 'leave']);
      same(differs(own, profiles()), '', 'profiles');
      await until('Home again', () => network() === 'Home', 60);
    },
    async 'a wired port signs in only after a yes when it is in use'() {
      const card = readFileSync(`${WORLD}/own`, 'utf8').trim();
      const network = () => sh(`nmcli -g GENERAL.CONNECTION device show ${card}`);
      sh(`nmcli connection add type ethernet con-name Desk ifname ${card} ipv4.method manual ipv4.addresses 10.72.0.9/24; nmcli -w 20 connection up Desk`);
      const own = profiles();
      await person(['wired', 'on'], { tty: true, input: 'n\n' });
      same(network(), 'Desk', 'after a no');
      await person(['wired', 'off']);
      await person(['wired', 'on'], { tty: true, input: 'y\n' });
      assert(network().includes('unifi-remote-linux'), network());
      await person(['wired']);
      await person(['wired', 'off']);
      same(differs(own, profiles()), '', 'profiles');
      await until('Desk again', () => network() === 'Desk', 60);
      sh('nmcli connection delete Desk Home');
    },
  } : {
    async 'without NetworkManager WiFi says so'() {
      const said = await person(['wifi', 'join'], { fails: true });
      assert(said.includes('NetworkManager'), said);
    },
  }),
  async 'a drive is connected'() {
    await person(['drives']);
    if (desktop) {
      await person(['drives', 'mount', 'Pat']);
      const folder = `/run/user/${sh('id -u ada')}/gvfs`;
      same(sh(`runuser -u ada -- bash -c 'cat ${folder}/*share=pat*/note.txt'`), 'from the drive', 'a file');
      same(sh('systemctl is-active unifi-remote-drives.service || true'), 'inactive', "the computer's own drives");
    } else {
      sh('useradd --create-home sam');
      await person(['drives', 'mount', 'Pat', '--for-user', 'ada']);
      same(sh('runuser -u ada -- cat /mnt/unifi/Main/Pat/note.txt'), 'from the drive', 'a file');
      assert(!sh('runuser -u sam -- cat /mnt/unifi/Main/Pat/note.txt 2> /dev/null || true'), 'somebody else reads it');
      sh('runuser -u ada -- touch /mnt/unifi/Main/Pat/by-ada');
      const there = () => existsSync('/mnt/unifi/Main/Pat/by-ada');
      sh(`systemctl stop ${CONNECT} unifi-remote-drives.service`);
      assert(there(), 'a service that stops cuts a drive');
      sh('umount /mnt/unifi/Main/Pat');
      sh(`systemctl start ${CONNECT}`);
      await until('the drive after a restart of the service', there, 90);
      say(sh('systemctl show unifi-remote-drives.service -p CapabilityBoundingSet; systemctl show unifi-remote-connect.service -p CapabilityBoundingSet'));
    }
    await person(['drives']);
  },
  async 'a certificate is trusted only after a yes'() {
    const trusted = () => sh(`openssl verify ${WORLD}/leaf.pem 2>&1 || true`).endsWith('OK');
    assert(!trusted(), 'before');
    await person(['certificate', 'install'], { fails: true, quiet: true });
    await person(['certificate', 'install'], { tty: true, input: '\n' });
    assert(!trusted(), 'after a no');
    if (desktop) {
      await watched(async page => {
        // The person's yes is not the administrator's.
        const refused = person(['certificate', 'install'], { tty: true, input: 'y\n', quiet: true }).catch(error => error.message);
        await sleep(8000);
        await page.evaluate(() => viewer.press('Escape'));
        assert((await refused).includes('confirmation') && !trusted(), await refused);
        await confirmed(page, person(['certificate', 'install'], { tty: true, input: 'y\n' }));
      });
    } else {
      await person(['certificate', 'install'], { tty: true, input: 'y\n', quiet: true });
    }
    assert(trusted(), 'after a yes');
    await person(['certificate']);
    const told = await until('the console told', async () => { const all = JSON.parse(await site_.tell('seen installed_certificates')); return all.length && all; }, 120);
    say(JSON.stringify(told.at(-1)));
  },
  async 'signing out takes everything along'() {
    await person(['vpn', 'connect', '--everything'], { quiet: true });
    same(seen(WEB), GATEWAY, 'the VPN');
    await watched(async () => { await person(['logout']); });
    same(seen(WEB), DIRECT, 'the way out');
    await until('the service ends', () => states(CONNECT) === 'inactive disabled', 150).catch(error => {
      throw new Error(`${error.message}\n${sh(`ls -lnR ${ACCOUNTS}; ss -xp | grep -F unifi-remote-linux/control || true`)}`);
    });
    same(differs(clean, everything()), '', 'left');
    same(sh(`find ${ACCOUNTS} -type f 2> /dev/null || true`), '', 'files of the service');
    same(sh('systemctl is-active unifi-remote-drives.service || true'), 'inactive', 'the drives');
    if (desktop) same(sh('runuser -u ada -- ls /home/ada/.local/share/unifi* 2> /dev/null || true'), '', "ada's files");
  },
  async 'a sign-in with a password'() {
    same(await site_.tell('password'), 'password', 'how the organization signs people in');
    const { organization, username, password } = site_.servers();
    const words = { input: `${username}\n${password}\n` };
    const signIn = () => person(['login', organization], words);
    if (desktop) await watched(async page => { await confirmed(page, signIn()); });
    else await signIn();
    await person(['vpn', 'connect', '--everything'], { quiet: true });
    await person(['drives', 'mount', 'Pat'], { quiet: true });
    if (!desktop) await person(['certificate', 'install'], { tty: true, input: 'y\n', quiet: true });
    writeFileSync('/opt/secrets', await site_.tell('secrets'));
  },
  async 'no secret is in a log or a file that others read'() {
    noSecrets();
  },
};

/// Only the lengths are ever shown.
function noSecrets() {
  const secrets = [...JSON.parse(readFileSync('/opt/secrets', 'utf8')), DRIVE, RADIUS].filter(secret => secret.length > 7);
  const journal = execFileSync('journalctl', ['--no-pager', '-o', 'cat'], { encoding: 'utf8', maxBuffer: 1 << 28 });
  for (const secret of secrets) {
    assert(!journal.includes(secret), `a secret of ${secret.length} characters is in the journal`);
    writeFileSync('/root/pattern', secret, { mode: 0o600 });
    same(sh('grep -rlF -f /root/pattern /etc /var/lib/unifi-remote-linux /run/unifi-remote-linux /run/systemd/units /mnt 2> /dev/null | grep -v shadow || true'), '', `files with a secret of ${secret.length} characters`);
  }
  say(`${secrets.length} secrets looked for`);
}

const second = {
  async 'after a restart it is all back before anybody signs in'() {
    await online();
    same(states(CONNECT), 'active enabled', 'the service for sign-ins');
    await until('the VPN', () => seen(WEB) === GATEWAY, 90);
    say(`${sh('cut -d" " -f1 /proc/uptime')} s after the start`);
    await person(['vpn']);
    await person(['account']);
    await person(['drives']);
  },
  async 'without the cloud, signing out still leaves nothing'() {
    await person(['logout']);
    same(seen(WEB), DIRECT, 'the way out');
    assert(!sh(`openssl verify ${WORLD}/leaf.pem 2>&1 || true`).endsWith('OK'), 'the certificate is still trusted');
    same(sh('grep -c " cifs " /proc/mounts || true'), '0', 'drives');
    same(sh('ls /etc/pki/unifi-remote-linux 2> /dev/null || true'), '', 'certificates of networks');
  },
  async 'removing the packages takes everything along'() {
    noSecrets();
    await watched(async () => {});
    sh(`dpkg -r unifi-remote ${desktop ? 'unifi-remote-desktop' : ''}`);
    same(sh('pgrep -f "^/usr/bin/unifi-remote" || true'), '', 'programs');
    assert(!sh('ip -o link').includes('uur') && !sh('grep cifs /proc/mounts || true'), 'left connected');
    sh(`dpkg -i ${PACKAGES} 2>&1`);
    await online();
    sh(`rm -r /etc/systemd/system/${REMOTE}.d /etc/systemd/system/${CONNECT}.d; dpkg --purge unifi-remote ${desktop ? 'unifi-remote-desktop' : ''} 2>&1`);
    same(sh("find / -xdev \\( -path /proc -o -path /opt -o -path /tmp -o -path /var/lib/dpkg \\) -prune -o -iname '*unifi*' -print | sort"), '', 'files left');
    same(sh('systemctl list-unit-files --no-legend "*unifi*"; systemctl list-units --all --no-legend "*unifi*"'), '', 'units left');
  },
};

// ---- The start ----

process.on('exit', code => {
  if (code || again) {
    if (code) say(sh(`journalctl --no-pager -b -o short-monotonic -u ${CONNECT} -u unifi-remote-drives.service -u unifi-remote-session.service --user-unit unifi-remote-session.service -n 60 || true`));
    sh('sync; systemctl --no-block poweroff');
  } else sh('sync; systemctl --no-block reboot');
  site_?.child.kill();
});
if (!again) sh(`echo ada:${PASSWORD} | chpasswd`);
console.log(again ? '== after the restart' : '== first start');
say(sh('. /etc/os-release; echo "$PRETTY_NAME"; uname -r'));
sh(`/opt/repo/tests/vm/connect/world.sh ${desktop ? 'desktop' : 'server'} 2>&1`, { DRIVE, RADIUS });
if (!again) await prepare();
if (desktop) await signedIn();
await begin(async () => {});
await run(again ? second : first, Object.keys(again ? second : first), again ? undefined : () => writeFileSync('/opt/restarted', ''));
