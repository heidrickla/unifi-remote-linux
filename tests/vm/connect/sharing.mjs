// Screen sharing as installed, on a real GNOME desktop that GDM signs ada in to: everything that
// tests/e2e/sharing.mjs has, and what needs a lock screen, systemd or Remote Desktop beside it. Runs as
// root in the machine that run.sh boots with TEST=sharing.
import { mkdirSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { ask, assert, begin, cli, joined, leave, run, same, sees as shows, sleep, status, until } from '../../e2e/harness.mjs';
import { BAR, Program, RED, people, tests } from '../../e2e/sharing.mjs';
import { Site } from '../../e2e/site.mjs';
import { PASSWORD, person, property, say, sh, signedIn } from './machine.mjs';

process.env.MOCK_PORT = '4100';
const REMOTE = 'unifi-remote-agent.service';
const CONNECT = 'unifi-remote-connect.service';
const SESSION = 'unifi-remote-session.service';
const QUESTION = '/usr/bin/unifi-remote-agent-question';
const WORLD = '/opt/world';
const PAGE = [18, 22, 28];
const CORNER = { x: 0.9, y: 0.9 };

process.on('exit', code => {
  if (code) say(sh(`journalctl --no-pager -b -o short-monotonic -u ${CONNECT} --user-unit ${SESSION} -n 120 || true`));
  sh('sync; systemctl --no-block poweroff');
  site.child.kill();
});
sh(`echo ada:${PASSWORD} | chpasswd; mkdir -p ${WORLD}`);
// The viewer reaches this computer at an address, and the machine's own cards have none.
sh('ip link add lan0 type dummy; ip addr add 192.168.77.2/24 dev lan0; ip link set lan0 up');
const site = new Site('/opt/bin/mock-console', WORLD);
await site.start();
await site.tell(`places ${JSON.stringify({ global: { '/console': { id: 'console-9001', name: 'Acme Console' } } })}`);
sh('dpkg -i /opt/dist/package.deb /opt/dist/desktop.deb 2>&1');
for (const [unit, line] of [[REMOTE, 'run --backend http://127.0.0.1:4100'], [CONNECT, `connect --servers ${WORLD}/servers.json`]]) {
  mkdirSync(`/etc/systemd/system/${unit}.d`, { recursive: true });
  writeFileSync(`/etc/systemd/system/${unit}.d/test.conf`, `[Service]\nExecStart=\nExecStart=/usr/bin/unifi-remote-agent ${line}\n`);
}
sh('systemctl daemon-reload');
await signedIn();
await sleep(8000);

const session = () => sh('loginctl show-seat seat0 -p ActiveSession --value');
const locked = () => sh(`loginctl show-session ${session()} -p LockedHint --value`) === 'yes';
const lock = async on => {
  sh(`loginctl ${on ? 'lock' : 'unlock'}-session ${session()}`);
  await until(on ? 'the lock' : 'the unlocking', () => locked() === on);
  await sleep(1500);
};
const asAda = (...command) => ['systemd-run', '--quiet', '--user', '--machine=ada@.host', '--wait', '--pipe', '--collect', ...command];
const hands = new Program(asAda('gjs', '/opt/repo/tests/e2e/hands.js'));
const target = new Program(asAda('-E', 'GTK_A11Y=none', '-E', 'GSK_RENDERER=cairo', 'gjs', '/opt/target.js'));
await target.hears('its start', m => m.ready, 60);
await sleep(2000);
// The overview, with which a session begins, goes away.
await hands.ask('keys 1');
const at = {
  site, hands, target, person,
  journal: () => sh(`journalctl --no-pager -b -o cat -u ${CONNECT}`),
  question: {
    kill: () => sh(`kill -KILL $(pgrep -f '^${QUESTION}')`),
    hide: away => (away ? renameSync(QUESTION, `${QUESTION}.away`) : renameSync(`${QUESTION}.away`, QUESTION)),
  },
};
const { says, none, free, sharing, asks, hears, sees, watches } = people(at);
const type = (page, text) => page.evaluate(text => {
  for (const c of text) viewer.press(c === '\n' ? 'Enter' : c === '-' ? 'Minus' : `Key${c.toUpperCase()}`);
}, text);
const page = p => sees(p, PAGE, { ...CORNER, seconds: 20 });
const works = () => until('it can work', async () => { const now = await sharing().catch(() => ({ problem: 'no' })); return !now.problem; }, 60);

const signIn = 'a site is signed in to';
const { 'signing out of the site ends what it sees': signOut, ...shared } = tests(at);
await begin(async () => {});
await run({
  async [signIn]() {
    sh(`systemctl start ${CONNECT}`);
    await person(['login'], { input: `${site.servers().links.organization}\n` });
    await until('the session unit', () => sh(`systemctl --user --machine=ada@.host is-active ${SESSION} || true`) === 'active');
    say(sh(`systemctl show ${CONNECT} -p CapabilityBoundingSet,NoNewPrivileges,PrivateDevices`));
  },
  ...shared,
  async 'behind a locked screen silence gives the password page and nothing more'() {
    await lock(true);
    const p = await asks();
    const began = Date.now();
    same((await hears(p, 'sessionResponse', 45)).accepted, true, 'the answer');
    const took = (Date.now() - began) / 1000;
    assert(took > 28, `${took} s`);
    await page(p);
    assert(locked(), 'it was opened');
    await p.evaluate(() => viewer.until(m => m.open === 'controlInput'));
    await sleep(1000);
    await type(p, 'notthepassword\n');
    await sleep(5000);
    assert(locked(), 'a wrong password opened it');
    await page(p);
    await type(p, `${PASSWORD}\n`);
    await sees(p, RED, { ...BAR, seconds: 25 });
    assert(!locked(), 'it is still locked');
    await says('sees your screen');
    // The password let the viewer look, not work.
    target.said.length = 0;
    await p.evaluate(() => viewer.click(0.9, 0.95));
    await type(p, 'a');
    await sleep(1500);
    same(target.said, [], 'what reached the desktop');
    await p.evaluate(() => tellSite({ type: 'sessionEnd', reason: 'viewer_stopped' }));
    await until('it is locked again', locked);
    await p.close();
    await lock(false);
    await free();
  },
  async 'behind a locked screen silence refuses when the person wants it so'() {
    await person(['sharing', 'silence', 'refuse'], { quiet: true });
    await lock(true);
    const p = await asks();
    same((await hears(p, 'sessionResponse', 45)).accepted, false, 'the answer');
    assert(locked(), 'it was opened');
    await p.close();
    await lock(false);
    await person(['sharing', 'silence', 'allow'], { quiet: true });
    await none();
  },
  async 'a screen that locks while it is shown shows the password page'() {
    const p = await watches();
    await lock(true);
    await page(p);
    await sleep(1000);
    await type(p, `${PASSWORD}\n`);
    await sees(p, RED, { ...BAR, seconds: 25 });
    await p.evaluate(() => tellSite({ type: 'sessionEnd', reason: 'viewer_stopped' }));
    await sleep(3000);
    if (locked()) await lock(false);
    await free();
    await p.close();
  },
  async 'the answers file of the setup turns it on for one person'() {
    await person(['sharing', 'off'], { quiet: true });
    writeFileSync('/root/answers', 'screen-sharing = yes\nscreen-sharing-silence = refuse\nscreen-sharing-person = ada\n');
    say(await cli(['setup', '--answers', '/root/answers'], { input: `${await ask('code')}\n` }));
    same([(await sharing()).on, (await sharing()).silence], [true, 'refuse'], 'the settings');
    await until('Remote Desktop online', async () => (await status()).connection === 'online', 30);
    await person(['sharing', 'silence', 'allow'], { quiet: true });
    await works();
  },
  async 'what an administrator fixed about silence stays'() {
    mkdirSync('/etc/unifi-remote-linux', { recursive: true });
    const file = '/etc/unifi-remote-linux/managed.toml';
    writeFileSync(file, 'RefuseUnansweredScreenSharing = true\nenforce = ["RefuseUnansweredScreenSharing"]\n');
    const said = await person(['sharing', 'silence', 'allow'], { fails: true });
    assert(said.includes('administrator decided'), said);
    await person(['sharing', 'silence', 'refuse'], { quiet: true });
    same([(await sharing()).silence, (await sharing()).silenceFixed], ['refuse', true], 'the settings');
    rmSync(file);
    await person(['sharing', 'silence', 'allow'], { quiet: true });
    same([(await sharing()).silence, (await sharing()).silenceFixed], ['allow', false], 'the settings afterwards');
  },
  async 'while somebody uses Remote Desktop nobody else is shown the screen'() {
    const viewer = await joined();
    await shows(viewer, RED, BAR);
    const p = await asks();
    same((await hears(p, 'sessionResponse')).reason, 'busy', 'the answer');
    await p.close();
    await leave(viewer);
    const next = await watches();
    await next.evaluate(() => tellSite({ type: 'sessionEnd', reason: 'viewer_stopped' }));
    await free();
    await next.close();
  },
  async 'either service that is killed ends the session, and both come back'() {
    let p = await watches();
    sh(`systemctl --user --machine=ada@.host kill -s KILL ${SESSION}`);
    same((await hears(p, 'sessionEnd')).reason, 'error', 'the end');
    await none();
    await p.close();
    await works();
    p = await watches();
    sh(`systemctl kill -s KILL ${CONNECT}`);
    await none();
    await until('the picture stopping', () => p.evaluate(() => viewer.pc.connectionState !== 'connected'), 30);
    await p.close();
    await until('the service', () => property(CONNECT, 'ActiveState') === 'active', 30);
    await works();
    await until('the cloud', async () => JSON.parse(await person(['account', '--json'], { quiet: true })).accounts.find(one => !one.computer).sites[0]?.cloud?.up, 60);
    p = await watches();
    await p.evaluate(() => tellSite({ type: 'sessionEnd', reason: 'viewer_stopped' }));
    await free();
    await p.close();
  },
  async 'signing out of the site ends what it sees'() {
    await signOut();
    await person(['login'], { input: `${await site.tell('link')}\n` });
    await person(['sharing', 'on'], { quiet: true });
    await works();
  },
  async 'signing out of the desktop ends the session, and then nobody can be asked'() {
    const p = await watches();
    sh(`loginctl terminate-session ${session()}`);
    same((await hears(p, 'sessionEnd', 30)).reason, 'error', 'the end');
    await p.close();
    await until('nobody is at the desktop', () => sh('loginctl list-sessions --no-legend | grep ada | grep seat0 || true') === '', 60);
    const other = await asks();
    const answer = await hears(other, 'sessionResponse');
    same([answer.accepted, answer.reason], [false, 'error'], 'the answer');
    await other.close();
    say(sh(`journalctl --no-pager -b -o cat -u ${CONNECT} | tail -n 6`));
  },
}, [signIn, 'it is off until the person turns it on']);
