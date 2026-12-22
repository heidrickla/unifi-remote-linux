// The tests of screen sharing in the session that sharing-private.sh made.
import { execFileSync } from 'node:child_process';
import { existsSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { begin, cli, run, same, sleep, until } from './harness.mjs';
import { Program, people, tests } from './sharing.mjs';
import { Site } from './site.mjs';

const REPO = '/repo';
const QUESTION = '/opt/app/unifi-remote-agent-question';
const sh = command => execFileSync('sh', ['-c', command], { encoding: 'utf8' });
const site = new Site('/opt/bin/mock-console', '/opt/world');
const target = new Program(['env', 'GTK_A11Y=none', 'gjs', `${REPO}/crates/desktop/examples/private_session/target.js`]);
const hands = new Program(['gjs', `${REPO}/tests/e2e/hands.js`]);
const at = {
  site, hands, target,
  person: async (args, { quiet, ...options } = {}) => {
    const out = await cli(args, options);
    if (!quiet) console.log(out.trim().split('\n').map(line => `     ${line}`).join('\n'));
    return out;
  },
  journal: () => sh('journalctl'),
  question: {
    kill: () => { for (const pid of sh(`pgrep -f '^${QUESTION}'`).trim().split('\n')) process.kill(Number(pid), 'SIGKILL'); },
    hide: away => (away ? renameSync(QUESTION, `${QUESTION}.away`) : renameSync(`${QUESTION}.away`, QUESTION)),
  },
};
const offer = { global: { '/console': { id: 'console-9001', name: 'Acme Console' } } };
await site.start();
await site.tell(`places ${JSON.stringify(offer)}`);
await target.hears('its start', m => m.ready);
await until('the service', () => existsSync('/run/unifi-remote-linux/control'));
await begin(async () => {});

const { says, none, free, asks, hears, sees, leaves, watches } = people(at);
/// Whether somebody else is at the screen instead.
const away = on => (on ? writeFileSync('/run/uur-logind/user', 'root') : rmSync('/run/uur-logind/user'));
const { 'signing out of the site ends what it sees': signOut, ...all } = tests(at);
const signIn = 'a site is signed in to';
await run({
  async [signIn]() {
    await at.person(['login'], { input: `${site.servers().links.organization}\n` });
    await until('the account', async () => people(at).sharing());
  },
  ...all,
  async 'who is not at the screen is not asked, and an open question goes with them'() {
    const page = await asks();
    await says('wants to see your screen');
    away(true);
    const answers = [await hears(page, 'sessionResponse', 10)];
    await none();
    await page.close();
    const other = await asks();
    answers.push(await hears(other, 'sessionResponse', 10));
    await other.close();
    away(false);
    same(answers.map(({ accepted, reason }) => [accepted, reason]), [[false, 'error'], [false, 'error']], 'the answers');
    await until('it works again', async () => { const now = await people(at).sharing(); return !now.problem; }, 40);
  },
  async 'whoever only watches can go to the next monitor'() {
    const page = await watches();
    const [first, next] = [{ width: 1280 }, { width: 800 }];
    await sees(page, null, first);
    await sleep(500);
    await page.evaluate(() => viewer.press('ControlLeft', 'AltLeft', 'ShiftLeft', 'KeyD'));
    await sees(page, null, next);
    await leaves(page);
    await free();
  },
  async 'signing out of the site ends what it sees'() { await signOut(); },
}, [signIn, 'it is off until the person turns it on']);
