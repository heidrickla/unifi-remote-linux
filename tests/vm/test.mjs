// The packages as a person has them: installed, set up with the guided command, run by systemd in
// their sandbox, updated, removed, installed again and purged. Then the same with install.sh. Runs
// as root inside the virtual machine that make-disk.sh makes.
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:https';
import {
  ask, assert, begin, cli, free, heard, joined, leave, record, run, same, sees, sleep, status, type, until,
} from '../e2e/harness.mjs';
import * as desktop from './desktop.mjs';
import { DIST, packages } from './packages.mjs';

const PASSWORD = 'vm-only-password';
const sh = (command, input) => execFileSync('sh', ['-c', command], { encoding: 'utf8', input });
const properties = (unit, ...names) => Object.fromEntries(sh(`systemctl show ${unit} ${names.map(n => `-p ${n}`).join(' ')}`).trim().split('\n').map(l => l.split(/=(.*)/s).slice(0, 2)));
const UNIT = 'unifi-remote-agent.service';
const STATE = '/var/lib/unifi-remote-agent';
const online = seconds => until('online', async () => (await status().catch(() => ({}))).connection === 'online', seconds ?? 30);
const states = () => properties(UNIT, 'ActiveState', 'UnitFileState');
const say = text => console.log(text.trim().split('\n').map(l => `     ${l}`).join('\n'));
/// Every file of ours outside the test's own folder.
const files = () => sh(`find / -xdev \\( -path /proc -o -path /opt -o -path /tmp -o -path /var/lib/dpkg -o -path /var/lib/pacman \\) -prune -o -iname '*unifi?remote*' -print | sort`).trim();

sh(`echo ada:${PASSWORD} | chpasswd`);
say(sh('. /etc/os-release; echo "$PRETTY_NAME"'));
let url;
await begin(async address => {
  url = address;
  // Stands in for UniFi: the service is told another address, and nothing else differs.
  mkdirSync('/run/systemd/system', { recursive: true });
  mkdirSync(`/run/systemd/system/${UNIT}.d`, { recursive: true });
  writeFileSync(`/run/systemd/system/${UNIT}.d/test.conf`, `[Service]\nExecStart=\nExecStart=/usr/bin/unifi-remote-agent run --backend ${url}\n`);
});

/// Signs in on the console as a person does.
async function signIn(page) {
  await sleep(2000);
  await type(page, 'ada\n');
  await sleep(1500);
  await type(page, `${PASSWORD}\n`);
  await sleep(2500);
}
async function says(page, command, name) {
  const path = `/home/ada/${name}`;
  await type(page, `(${command}) > ${path}.new 2>&1; mv ${path}.new ${path}\n`);
  return until(name, () => existsSync(path) && readFileSync(path, 'utf8').trim());
}
const INSTALLER = '/opt/repo/packaging/install.sh';
const installer = (args, { from }) => spawnSync('setsid', ['sh', INSTALLER, ...args], { encoding: 'utf8', env: { ...process.env, UNIFI_REMOTE_FROM: from } });
/// The same while this process goes on, which serves the files. `terminal` gives it one.
async function later(args, { from, env = {}, input, terminal = false }) {
  const command = terminal ? ['script', '-qec', `sh ${INSTALLER}`, '/dev/null'] : ['setsid', '-w', 'sh', INSTALLER, ...args];
  const child = spawn(command[0], command.slice(1), { env: { ...process.env, UNIFI_REMOTE_FROM: from, ...env } });
  let out = '';
  for (const stream of [child.stdout, child.stderr]) stream.on('data', data => { out += data; });
  if (terminal) await until('its question', () => out.includes('Your choice'), 120);
  child.stdin.end(input);
  return { status: await new Promise(done => child.on('close', done)), out };
}
const first = 'installing starts nothing';
const second = 'the setup with an answers file shows, then does, everything';

const tests = {
  async [first]() {
    say(packages.install());
    same(states(), { ActiveState: 'inactive', UnitFileState: 'disabled' }, 'unit');
    assert(spawnSync('unifi-remote', ['status'], { encoding: 'utf8' }).stderr.includes('not running'), 'words');
    assert(!existsSync(STATE), 'state before setup');
  },
  async [second]() {
    writeFileSync('/root/answers', 'password = own\n');
    const secrets = `${await ask('code', 'required')}\nA password for 1 test?\n`;
    say(await cli(['setup', '--answers', '/root/answers', '--dry-run'], { input: secrets }));
    assert(!existsSync(STATE) && states().ActiveState === 'inactive', 'a dry run changed something');
    // Without the password that Site Manager wants, the pairing waits for a second run.
    writeFileSync('/root/no-password', '');
    const wants = await cli(['setup', '--answers', '/root/no-password'], { input: secrets, fails: true });
    assert(wants.includes('resume-pairing') && states().ActiveState === 'active', wants);
    writeFileSync('/root/answers', 'password = own\nresume-pairing = yes\n');
    say(await cli(['setup', '--answers', '/root/answers'], { input: secrets.split('\n')[1] }));
    writeFileSync('/root/answers', 'password = own\n');
    await online();
    same(states(), { ActiveState: 'active', UnitFileState: 'enabled' }, 'unit');
    same(sh(`stat -c "%a %U" ${STATE} ${STATE}/*.json | sort`).trim().split('\n').at(-1), '700 root', 'folder');
    same([...new Set(sh(`stat -c "%a %U" ${STATE}/*.json`).trim().split('\n'))], ['600 root'], 'files');
    await leave(await joined({ password: 'A password for 1 test?' }));
    const again = await cli(['setup', '--answers', '/root/answers'], { input: 'A password for 1 test?\n' });
    assert(again.includes('Turn the connection password on') && !again.includes('Pair this'), again);
    const others = spawnSync('runuser', ['-u', 'ada', '--', 'unifi-remote', 'setup'], { encoding: 'utf8' });
    assert(others.status !== 0 && others.stderr.includes('sudo'), 'setup without root');
  },
  async 'the guided setup changes one thing and leaves the rest'() {
    const out = await cli(['setup'], { input: '4\nn\ny\n' });
    assert(out.includes('Turn the connection password off') && out.includes('Done.'), out);
    const now = await status();
    same([now.password, now.source, now.connection], [false, 'auto', 'online'], 'status');
    assert((await cli(['setup'], { input: '1\n' })).includes('Nothing was changed'), 'nothing picked');
    await cli(['setup', '--answers', '/root/generate'], { fails: true });
    writeFileSync('/root/generate', 'password = generate\nkey-file = /root/key\n');
    await cli(['setup', '--answers', '/root/generate']);
    same(sh('stat -c "%a %U" /root/key').trim(), '600 root', 'key file');
    await leave(await joined({ key: readFileSync('/root/key', 'utf8').trim() }));
    await cli(['password', 'remove']);
  },
  ...(desktop.here ? desktop.tests(PASSWORD) : {}),
  async 'a person signs in, outside the sandbox, and is hung up'() {
    await cli(['source', 'console']);
    const page = await joined();
    await signIn(page);
    same(await says(page, 'id -un', 'who'), 'ada', 'user');
    same(await says(page, 'grep NoNewPrivs /proc/self/status | tr -d "[:space:]"', 'limits'), 'NoNewPrivs:0', 'limits');
    same(await says(page, `echo ${PASSWORD} | sudo -S -p '' id -un`, 'sudo'), 'root', 'sudo');
    same(await says(page, 'touch /tmp/x && echo $XDG_RUNTIME_DIR', 'runtime'), `/run/user/${sh('id -u ada').trim()}`, 'runtime directory');
    assert(sh('systemctl list-units --no-legend "unifi-remote-console-*"').includes('Login on the UniFi remote console'), 'no unit for the login');
    await type(page, 'exec sleep 1000\n');
    await sleep(500);
    await leave(page);
    await until('the login leaving', () => !sh('pgrep -x -u ada sleep || true').trim());
    same(sh('systemctl list-units --no-legend "unifi-remote-console-*"').trim(), '', 'units left');
  },
  async 'signing out ends the session'() {
    const page = await joined();
    await signIn(page);
    await type(page, 'exit\n');
    same((await heard(page, 'type', 'sessionEnded')).reason, 'localStop', 'reason');
    await page.close();
    await free();
  },
  async 'the control socket knows who asks'() {
    const as = (user, ...args) => spawnSync('runuser', ['-u', user, '--', 'unifi-remote', ...args], { encoding: 'utf8' });
    const ada = as('ada', 'status');
    assert(ada.status === 0 && ada.stdout.includes('connected to UniFi'), `status for an administrator: ${ada.stderr}`);
    const open = as('ada', 'open');
    assert(open.status !== 0 && open.stderr.includes('sudo'), `open without a confirmation: ${open.stdout}`);
    const other = as('nobody', 'status');
    assert(other.status !== 0 && other.stderr.includes('Only an administrator'), `status for anyone: ${other.stdout}`);
    mkdirSync('/etc/polkit-1/rules.d', { recursive: true });
    writeFileSync('/etc/polkit-1/rules.d/50-test.rules', 'polkit.addRule(function(a, s) { if (a.id.indexOf("org.unifi-remote-linux.") == 0 && s.user == "ada") return polkit.Result.YES; });\n');
    chmodSync('/etc/polkit-1/rules.d/50-test.rules', 0o644);
    await until('polkit agreeing', () => as('ada', 'stop').status === 0);
    assert(as('ada', 'open').status === 0, 'open');
  },
  async 'an update keeps everything and restarts only what runs'() {
    const before = [properties(UNIT, 'MainPID').MainPID, sh(`cat ${STATE}/pairing.json ${STATE}/settings.json | sha256sum`)];
    packages.update();
    await online();
    const after = [properties(UNIT, 'MainPID').MainPID, sh(`cat ${STATE}/pairing.json ${STATE}/settings.json | sha256sum`)];
    assert(before[0] !== after[0] && before[1] === after[1], `${before} ${after}`);
    same(packages.version(), packages.next, 'version');
    sh(`systemctl stop ${UNIT}`);
    packages.update();
    same(states(), { ActiveState: 'inactive', UnitFileState: 'enabled' }, 'a stopped service');
    sh(`systemctl start ${UNIT}`);
    await online();
  },
  async 'removing it stops it, installing it again goes on, purging leaves nothing'() {
    packages.remove();
    assert(!sh('pgrep -x unifi-remote-ag || true').trim(), 'still running');
    assert(existsSync(`${STATE}/pairing.json`) && !existsSync('/usr/bin/unifi-remote'), 'after removing');
    const uses = (await record()).record.length;
    packages.install();
    await online();
    assert((await record()).record.length > uses, 'it came back without the relay');
    same(states(), { ActiveState: 'active', UnitFileState: 'enabled' }, 'installed again');
    packages.purge();
    sh(`rm -r /run/systemd/system/${UNIT}.d; systemctl daemon-reload`);
    assert(!sh('pgrep -x unifi-remote-ag || true').trim(), 'still running');
    same(files(), '', 'files left');
    same(sh('systemctl list-unit-files --no-legend "*unifi*"; systemctl list-units --all --no-legend "*unifi*"').trim(), '', 'units left');
    // And once more from nothing.
    say(packages.install());
    same(states(), { ActiveState: 'inactive', UnitFileState: 'disabled' }, 'unit');
    packages.purge();
  },
  async 'install.sh says so when there is nothing to install, and changes nothing'() {
    const says = (from, words) => {
      const ran = installer([], { from });
      assert(ran.status !== 0 && ran.stderr.includes(words), `${from}: ${ran.status} ${ran.stdout}${ran.stderr}`);
      say(ran.stderr);
      same(packages.installed(), [], 'installed');
    };
    says('', 'has not been published');
    says('/opt/nowhere', 'nothing to install at');
    says('http://127.0.0.1/', 'https://');
    says('https://127.0.0.1:9', 'nothing to install at');
    // A package that is not the one in the list, and a list without one.
    sh(`cp -r ${DIST} /tmp/wrong; for file in /tmp/wrong/unifi*; do printf x >> $file; done; mkdir /tmp/empty; echo > /tmp/empty/SHA256SUMS`);
    says('/tmp/wrong', 'is not the file that the list of checksums names');
    says('/tmp/empty', 'has no unifi-remote for this computer');
    const other = spawnSync('runuser', ['-u', 'ada', '--', 'env', `UNIFI_REMOTE_FROM=${DIST}`, 'sh', INSTALLER], { encoding: 'utf8' });
    assert(other.status !== 0 && other.stderr.includes('sudo'), other.stderr);
  },
  async 'install.sh installs what fits from a server, sets it up, and can run again'() {
    // The service of the test talks to the stand-in, as before.
    mkdirSync(`/run/systemd/system/${UNIT}.d`, { recursive: true });
    writeFileSync(`/run/systemd/system/${UNIT}.d/test.conf`, `[Service]\nExecStart=\nExecStart=/usr/bin/unifi-remote-agent run --backend ${url}\n`);
    const make = 'openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2';
    sh(`cd /tmp && ${make} -keyout ca.key -out ca -subj '/CN=Test CA' 2>&1 && ${make} -CA ca -CAkey ca.key -keyout key -out cert -subj /CN=localhost -addext basicConstraints=critical,CA:FALSE -addext subjectAltName=DNS:localhost 2>&1`);
    const asked = [];
    const server = createServer({ key: readFileSync('/tmp/key'), cert: readFileSync('/tmp/cert') }, (request, response) => {
      asked.push(request.url);
      const file = `${DIST}${request.url}`;
      if (existsSync(file)) response.end(readFileSync(file)); else response.writeHead(404).end();
    });
    await new Promise(done => server.listen(8443, done));
    const from = 'https://localhost:8443';
    const env = { CURL_CA_BUNDLE: '/tmp/ca' };
    writeFileSync('/root/answers', 'password = none\n');
    const ran = await later(['--answers', '/root/answers'], { from, env, input: `${await ask('code')}\n` });
    say(ran.out);
    same(ran.status, 0, 'status');
    same(packages.installed(), desktop.here ? ['unifi-remote', 'unifi-remote-desktop'] : ['unifi-remote'], 'installed');
    same(asked.length, desktop.here ? 3 : 2, 'files fetched');
    await online();
    const before = sh(`cat ${STATE}/pairing.json | sha256sum`);
    // Again, from a folder and with a terminal for the questions, which picks nothing.
    const again = await later([], { from: DIST, terminal: true, input: '1\n' });
    assert(again.status === 0 && again.out.includes('Nothing was changed'), again.out);
    same(sh(`cat ${STATE}/pairing.json | sha256sum`), before, 'pairing');
    await online();
    await leave(await joined());
    // Without a terminal and without answers it installs, and says what comes next.
    const quiet = await later([], { from: DIST, input: '' });
    assert(quiet.status === 0 && quiet.out.includes('sudo unifi-remote setup'), quiet.out);
    server.close();
    packages.purge();
    same(sh('ls -d /tmp/tmp.* 2> /dev/null || true'), '', 'left in /tmp');
  },
};

// Taking a part of the tests still needs the first two; the ones about removing purge.
await run(tests, [first, second]);
