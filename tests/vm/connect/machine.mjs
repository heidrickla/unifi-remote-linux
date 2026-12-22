// The virtual machine that run.sh boots, the person who uses it and the
// invented site with everything it offers, for the tests in this folder.
import { execFileSync, spawn } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { assert, same, until } from '../../e2e/harness.mjs';
import { Site } from '../../e2e/site.mjs';

process.env.MOCK_PORT = '4100';
export const PASSWORD = 'vm-only-password';
export const DRIVE = 'dr,ive pa%ss=w\\ord\'"5512';
export const RADIUS = 'radius-password-5512';
export const REMOTE = 'unifi-remote-agent.service';
export const CONNECT = 'unifi-remote-connect.service';
export const PAIRED = '/var/lib/unifi-remote-agent';
export const ACCOUNTS = '/var/lib/unifi-remote-linux';
export const WORLD = '/opt/world';
export const desktop = existsSync('/opt/dist/desktop.deb');
export const sh = (command, env = {}) => execFileSync('bash', ['-c', command], { encoding: 'utf8', env: { ...process.env, ...env } }).trim();
export const say = text => console.log(text.trim().split('\n').map(line => `     ${line}`).join('\n'));
export const property = (unit, name) => sh(`systemctl show ${unit} -p ${name} --value`);
export const states = unit => `${property(unit, 'ActiveState')} ${property(unit, 'UnitFileState')}`;
/// Whom a server sees, which tells the way there.
export const seen = address => sh(`timeout 4 bash -c 'cat < /dev/tcp/${address}/80' 2> /dev/null || true`);
export const DIRECT = '192.0.2.10';
export const GATEWAY = '198.51.100.5';
export const WEB = '203.0.113.80';
export const LAN = '10.20.0.10';

let count = 0;
/// The command as a person gives it: root on the server, ada in her desktop session. `tty` gives it
/// a terminal, on which `input` is typed.
export async function person(args, { input = '', tty = false, fails = false, quiet = false } = {}) {
  const words = ['unifi-remote', ...args];
  const quoted = words.map(word => `'${word}'`).join(' ');
  const command = tty ? ['script', '-qec', quoted, '/dev/null'] : words;
  const unit = `person-${count += 1}`;
  const user = desktop ? ['systemd-run', '--quiet', `--unit=${unit}`, '--user', '--machine=ada@.host', '--wait', '--pipe', '--collect'] : [];
  const [program, ...rest] = [...user, ...command];
  const child = spawn(program, rest, { stdio: ['pipe', 'pipe', 'pipe'] });
  child.stdin.on('error', () => {});
  if (tty) child.stdin.write(input); else child.stdin.end(input);
  let out = '';
  for (const stream of [child.stdout, child.stderr]) stream.on('data', data => { out += data; });
  const late = setTimeout(() => {
    out += '(it did not end)';
    if (desktop) sh(`systemctl --user --machine=ada@.host kill ${unit}`); else child.kill();
  }, 100000);
  const code = await new Promise(done => child.on('close', done));
  clearTimeout(late);
  assert((code !== 0) === fails, `${args.join(' ')} gave ${code}: ${out}`);
  if (!quiet) say(out || '(nothing)');
  return out;
}

/// Waits for ada's desktop, and opens her keyring as signing in with a password does.
export async function signedIn() {
  const id = sh('id -u ada');
  await until("ada's desktop", () => existsSync(`/run/user/${id}/wayland-0`), 120);
  // What signing in with a password does; this machine signs ada in without one.
  const keyring = 'gnome-keyring-daemon.service';
  mkdirSync(`/etc/systemd/user/${keyring}.d`, { recursive: true });
  writeFileSync(`/etc/systemd/user/${keyring}.d/test.conf`, `[Service]
StandardInput=data
StandardInputData=${Buffer.from(PASSWORD).toString('base64')}
ExecStart=
ExecStart=/usr/bin/gnome-keyring-daemon --foreground --unlock --components=pkcs11,secrets --control-directory=%t/keyring
`);
  sh(`systemctl --user --machine=ada@.host daemon-reload; systemctl --user --machine=ada@.host restart ${keyring}`);
  await until('her keyring is open', () => {
    const args = "org.freedesktop.secrets /org/freedesktop/secrets/collection/login org.freedesktop.Secret.Collection Locked";
    return sh(`busctl --user --machine=ada@.host get-property ${args} 2>&1 || true`).includes('b false');
  }, 30);
}

export let site_;
export async function openSite() {
  site_ = new Site('/opt/bin/mock-console', WORLD);
  await site_.start();
  const key = name => readFileSync(`${WORLD}/${name}`, 'utf8').trim();
  const healthy = { available: true, running: true, configured: true };
  const inspect = sh(`openssl x509 -in ${WORLD}/inspect.pem -outform DER | base64 -w0`);
  const print = sh(`openssl x509 -in ${WORLD}/inspect.pem -outform DER | sha256sum | cut -d' ' -f1`);
  const authority = key('radius-ca.pem');
  const global = {
    '/console': { id: 'console-9001', name: 'Acme Console' },
    '/services/vpn/list': [{ id: 'v1', site_id: 'site-1', site_name: 'Main', name: 'Main VPN', groups: [], enable: true, health: healthy,
      server_endpoint: 'vpn.example:51820', server_public_key: key('server.pub'), gateway_ip: '10.9.0.1', dns: ['10.20.0.53'],
      domain_suffix: ['acme.lan'], subnets: ['10.20.0.0/24', '10.9.0.0/24'] }],
    '/services/vpn/splitting': { enabled: true, type: 'tunnel', revision: '1', tunnel: [
      { id: 'r-acme', type: 'domain', value: 'acme.lan', match_type: 'suffix', vpn_ids: ['v1'] }], bypass: [], site_networks: [{ vpn_id: 'v1', subnets: ['10.20.0.0/24'] }] },
    '/services/wifi/list': [{ id: 'w1', site_id: 'site-1', ssid: 'Acme Office', wpa_type: 'WPA2 Enterprise', groups: [], enable: true, health: healthy, domain: 'radius.example' }],
    '/services/wifi/certificate': { ca: authority },
    '/radius_cert/ca': authority,
    '/services/ssl_inspection/list': [{ site_id: 'site-1', site_name: 'Main', certificate: inspect, fingerprint: `sha256:${print}` }],
  };
  const user = {
    '/token': RADIUS,
    '/services/desktop_vpn/list': [{ id: 'u1', site_id: 'site-1', private_key: key('client'), address: '10.9.0.2/32', is_by_user: true }],
  };
  same(await site_.tell(`places ${JSON.stringify({ global, user })}`), 'changed', 'the offer');
  same(await site_.tell(`drive ${JSON.stringify({ address: '10.73.0.20', password: DRIVE })}`), 'changed', 'the drive');
}

/// Has the installed services talk to the invented servers.
export async function prepare() {
  await openSite();
  for (const [unit, line] of [[REMOTE, 'run --backend http://127.0.0.1:4100'], [CONNECT, `connect --servers ${WORLD}/servers.json`]]) {
    mkdirSync(`/etc/systemd/system/${unit}.d`, { recursive: true });
    writeFileSync(`/etc/systemd/system/${unit}.d/test.conf`, `[Service]\nExecStart=\nExecStart=/usr/bin/unifi-remote-agent ${line}\n`);
  }
}
