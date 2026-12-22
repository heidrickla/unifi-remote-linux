// The settings window in a private GNOME desktop, against stand-in.mjs. run.sh starts it. ONLY picks
// tests about a site that is signed in to, by a pattern for their names.
import { execFileSync, spawn } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { Desk, assert, same, sleep } from './desk.mjs';
import { Remote, SignIns, account, organization, paired, unpaired, watching } from './stand-in.mjs';

const data = process.env.XDG_DATA_HOME;
const PROGRAM = '/usr/bin/unifi-remote-window';
const ID = 'org.unifi-remote-linux.Window';
for (const kind of ['scalable', 'symbolic']) mkdirSync(`${data}/icons/hicolor/${kind}/apps`, { recursive: true });
cpSync(`/packaging/${ID}.svg`, `${data}/icons/hicolor/scalable/apps/${ID}.svg`);
for (const state of ['', '-connected', '-off']) cpSync(`/packaging/${ID}${state}-symbolic.svg`, `${data}/icons/hicolor/symbolic/apps/${ID}${state}-symbolic.svg`);
mkdirSync(`${data}/applications`, { recursive: true });
cpSync(`/packaging/${ID}.desktop`, `${data}/applications/${ID}.desktop`);

// The private bus starts nothing by itself.
const a11y = spawn('/usr/libexec/at-spi-bus-launcher', ['--launch-immediately'], { stdio: 'ignore' });
await sleep(1000);
const remote = new Remote('/tmp/remote', unpaired());
const signIns = new SignIns('/tmp/sign-ins', { accounts: [account()], managed: null });
await remote.open();
await signIns.open();
const desk = new Desk();
let window;
async function start(...more) {
  window = spawn(PROGRAM, ['--control', remote.path, '--connect-control', signIns.path, ...more], { stdio: ['ignore', 'inherit', 'inherit'] });
  await desk.until('the window', async () => await desk.ask('there') && (await desk.tree()).length > 3, 30);
}
async function stop() {
  const gone = new Promise(done => window.on('exit', done));
  window.kill();
  await gone;
}
const picture = async (name, whole = true) => { await sleep(2500); desk.picture(`/pictures/${name}.png`, whole); };
const page = name => desk.press(name, { role: 'page tab' });
const button = (name, what) => desk.press(name, { role: 'button', ...what });
const called = () => { const all = existsSync('/tmp/called') ? readFileSync('/tmp/called', 'utf8') : ''; rmSync('/tmp/called', { force: true }); return all; };
const answers = (name, code) => (code === 0 ? rmSync(`/tmp/${name}.code`, { force: true }) : writeFileSync(`/tmp/${name}.code`, `${code}`));
/// What a socket was asked since the last time.
const asked = async (socket, count = 1) => { await desk.until(`${count} requests`, () => socket.asked.length >= count); return socket.asked.splice(0); };
const PASSWORDS = readFileSync('/repo/crates/agent/src/words.rs', 'utf8').match(/PASSWORDS: \[&str; 2\] = \[([^\]]*)\]/)[1].match(/"[^"]+"/g).map(one => JSON.parse(one));
const CODE = 'invented-code-0001';

const tests = {
  async 'a new computer says what it can do and shows no empty lists'() {
    remote.tell(unpaired());
    await desk.reads('Open this computer from anywhere');
    await page('UniFi Account');
    await desk.reads('You are not signed in to a UniFi site');
    await desk.reads('Remote Desktop works without this.');
    await page('Remote Desktop');
  },
  async 'something that is no code is refused without asking anybody'() {
    await button('Set Up');
    await desk.write('Setup code or link', 'not a code');
    await button('Next');
    await desk.reads('That is not a setup code or a setup link from Site Manager.');
    same(remote.asked, [], 'asked');
  },
  async 'a code that UniFi refuses leads back to the question'() {
    await desk.write('Setup code or link', CODE);
    await button('Next');
    await desk.reads('This Will Be Done');
    same(remote.asked, [], 'asked before the yes');
    remote.refuse('pair', 'codeRefused', 'This setup code has expired or was used. Make a new one in Site Manager.');
    await button('Go Ahead');
    await desk.reads('Make a new one in Site Manager.');
    await desk.reads('Setup code or link');
    same((await asked(remote)).map(one => one.command), ['pair'], 'asked');
  },
  async 'without the yes of an administrator nothing is changed'() {
    answers('pkexec', 126);
    await button('Next');
    await desk.reads('This Will Be Done');
    remote.refuse('pair', 'notConfirmed', 'words for a terminal');
    await button('Go Ahead');
    await desk.reads('no administrator of this computer agreed');
    assert(!(await desk.words()).join().includes('terminal'), 'the words for a terminal');
    same(remote.status.connection, 'unpaired', 'connection');
    remote.asked.length = 0;
    answers('pkexec', 0);
    called();
  },
  async 'the set-up pairs, and shows the key of a new password once'() {
    remote.refuse('pair', 'passwordRequired', 'Site Manager asked for a connection password.');
    await button('Go Ahead');
    await desk.reads('Turn On');
    await desk.choose('Password', PASSWORDS[1]);
    await desk.write('New password', 'Str0ng-enough!');
    await desk.write('The same again', 'something else');
    await button('Turn On');
    await desk.reads('The two passwords are not the same.');
    await desk.write('The same again', 'Str0ng-enough!');
    await button('Turn On');
    await desk.reads(remote.key);
    await button('Copy');
    await desk.reads('Copied');
    await button('Close', { within: 'Done', nth: 1 });
    await desk.reads('Ready');
    const all = await asked(remote, 3);
    same(all.map(one => one.command), ['pair', 'passwordSet', 'pair'], 'asked');
    same([all[1].password, all[2].code], ['Str0ng-enough!', undefined], 'the password and the second pairing');
    assert(called().includes('pkexec /usr/bin/unifi-remote-agent service --at-boot on'), 'starting with the computer');
    assert(!(await desk.words()).join().includes(remote.key), 'the key is still there');
  },
  async 'who is connected can be stopped and let in again'() {
    remote.tell({ ...remote.status, session: watching() });
    await desk.reads('Ada is connected');
    await desk.reads('From 192.0.2.7. Sees the desktop, for 7 minutes now.');
    // GTK acts on a press a moment later. It counts too when another row changes in between.
    await button('Stop');
    remote.tell({ ...remote.status, stoppedUntil: Math.floor(Date.now() / 1000) + 300 });
    await desk.reads('Nobody can connect until');
    await desk.reads('Nobody is connected');
    await button('Let Viewers In');
    await desk.reads('Ready');
    same((await asked(remote, 2)).map(one => one.command), ['stop', 'open'], 'asked');
  },
  async 'every setting is one request'() {
    await desk.turn('Let viewers connect');
    await desk.reads('Nobody can connect until you turn it on again.');
    await desk.turn('Let viewers connect');
    await desk.reads('Ready');
    await desk.turn('Viewers can only watch');
    same(await asked(remote, 3), [{ command: 'close' }, { command: 'open' }, { command: 'viewOnly', on: true }], 'switches');
    await desk.choose('The desktop starts with', 'All monitors in one picture');
    same(await asked(remote), [{ command: 'monitor', monitor: 'all' }], 'all monitors');
    const real = (await desk.choices('The desktop starts with')).at(-1);
    await desk.choose('The desktop starts with', real);
    const [{ monitor }] = await asked(remote);
    assert(real.includes(monitor), `${monitor} for "${real}"`);
    await desk.choose('Most video to send', '4 Mb/s');
    await desk.choose('Most video to send', 'No limit');
    same(await asked(remote, 2), [{ command: 'maxBitrate', bits: 4000000 }, { command: 'maxBitrate' }], 'the limit');
    await desk.choose('Screen', 'Always the desktop');
    same(await asked(remote), [{ command: 'source', source: 'desktop' }], 'the source');
    await desk.turn('Start with the computer');
    await desk.until('pkexec', () => existsSync('/tmp/called') && readFileSync('/tmp/called', 'utf8').includes('--at-boot off'));
    called();
  },
  async 'a refused change is put back and explained'() {
    remote.refuse('viewOnly', 'notConfirmed', 'words for a terminal');
    await desk.turn('Viewers can only watch');
    await desk.reads('no administrator of this computer agreed');
    await button('Close', { within: 'That did not work' });
    const row = await desk.until('the switch', async () => (await desk.tree()).find(it => it.role === 'switch' && it.name === 'Viewers can only watch'));
    assert(row.checked, 'the switch shows what was refused');
    await asked(remote);
  },
  async 'a password is set, changed and removed here too'() {
    await button('Change…');
    await button('Turn On');
    await desk.reads(remote.key);
    await button('Close', { within: 'Done', nth: 1 });
    await button('Remove');
    await desk.reads('Connection password: off');
    same((await asked(remote, 2)).map(one => one.command), ['passwordGenerate', 'passwordRemove'], 'asked');
  },
  async 'a change that somebody makes elsewhere shows at once'() {
    remote.tell({ ...remote.status, viewOnly: false, monitor: 'DP-9' });
    await desk.reads('which is not there now');
    remote.tell({ ...remote.status, monitor: 'primary' });
  },
  async 'a service that stops is said, and started again'() {
    remote.close();
    await desk.reads('Open this computer from anywhere');
    await remote.open();
    await desk.reads('Ready');
  },
  async 'unpairing asks first, and no is the usual answer'() {
    await button('Unpair…');
    await desk.reads('Unpair this computer?');
    await desk.keys('Return');
    await desk.gone('Unpair this computer?');
    same(remote.asked, [], 'asked after a no');
    await button('Unpair…');
    await button('Unpair');
    await desk.reads('This computer is no longer paired.');
    same(await asked(remote), [{ command: 'unpair' }], 'asked');
    await desk.keys('Return');
    await desk.gone('This computer is no longer paired.');
    await desk.reads('Set Up');
  },
  async 'a sign-in goes from a link through a code and the browser'() {
    await page('UniFi Account');
    await button('Sign In');
    await desk.write('Link or organization', 'https://acme.example/invite');
    await button('Sign In', { within: 'Sign In' });
    signIns.refuse('answer', 'badAnswer', 'That is not the code of this invitation.');
    await desk.write('The four digits that came with your invitation', '1234');
    await button('Next');
    await desk.reads('That is not the code of this invitation.');
    await button('Next');
    await desk.reads('Sign In with Your Browser');
    await desk.until('the browser', () => existsSync('/tmp/called') && readFileSync('/tmp/called', 'utf8').includes('xdg-open https://sign-in.acme.example/start'));
    signIns.asked.length = 0;
    // Another program takes the link that the browser ends with.
    signIns.status.accounts = [account(organization())];
    signIns.tell();
    await desk.reads('Signed in as Ada Example');
    await desk.gone('Sign In with Your Browser');
  },
  async 'the VPN is one at a time'() {
    await desk.turn('Main Office');
    await desk.turn('Main Office');
    await desk.turn('Split VPN');
    await desk.turn('Split VPN');
    same((await asked(signIns, 4)).map(({ command, vpn, split }) => [command, vpn, split]),
      [['vpnConnect', 'v1', undefined], ['vpnDisconnect', null, null], ['vpnConnect', undefined, true], ['vpnDisconnect', null, null]].map(one => one.map(x => x ?? undefined)), 'asked');
    signIns.status.accounts[0].vpn = { phase: 'sign_in', mine: true, site: 'std-org-0001', vpn: 'v1', signInUrl: 'https://sign-in.acme.example/vpn' };
    signIns.tell();
    called();
    await button('Open the Browser');
    await desk.until('the browser', () => existsSync('/tmp/called') && readFileSync('/tmp/called', 'utf8').includes('xdg-open https://sign-in.acme.example/vpn'));
    signIns.status.accounts[0].vpn = { phase: 'off', mine: false };
    signIns.tell();
  },
  async 'a connection in use is cut only after a yes'() {
    await desk.turn('WiFi: Acme Office');
    await desk.reads('This computer is connected to Home');
    await desk.keys('Return');
    await desk.gone('This computer is connected to Home');
    same((await asked(signIns)).map(one => one.interrupt), [false], 'after a no');
    await desk.turn('WiFi: Acme Office');
    await button('Cut It');
    await desk.reads('Connected');
    same((await asked(signIns, 2)).map(one => one.interrupt), [false, true], 'after a yes');
    await desk.turn('Wired sign-in');
    await desk.reads('enp1s0 is in use');
    await button('Cancel');
    same((await asked(signIns)).map(one => one.interrupt), [false], 'the port after a no');
  },
  async 'drives connect and open'() {
    await desk.turn('Documents');
    same((await asked(signIns)).map(one => [one.command, one.drive]), [['driveMount', 'd1']], 'asked');
    await desk.turn('Pictures');
    same((await asked(signIns)).map(one => [one.command, one.drive]), [['driveUnmount', 'd2']], 'asked');
  },
  async 'a certificate shows every fact, and no is the usual answer'() {
    // A press counts too when other rows come or go right after it, before GTK acts on it.
    await button('Look At It…');
    const { drives } = signIns.status.accounts[0].sites[0];
    drives.pop();
    signIns.tell();
    for (const fact of ['Acme Inspection', '2026-01-01', '2028-01-01', 'Whoever holds this certificate', 'Programs with their own list']) await desk.reads(fact);
    assert((await desk.words()).some(one => one.replace(/[^a-f0-9]/gi, '').toLowerCase().includes('ab'.repeat(32))), 'the fingerprint');
    await desk.keys('Return');
    await desk.gone('Whoever holds');
    same(signIns.asked, [], 'asked after a no');
    await button('Look At It…');
    await button('Install');
    await desk.reads('Installed. It goes when you sign out.');
    same((await asked(signIns)).map(one => [one.command, one.sha256]), [['certificateInstall', 'ab'.repeat(32)]], 'asked');
  },
  async 'screen sharing has its settings, and who sees the screen'() {
    await desk.turn('Sites may ask to see your screen');
    await desk.choose('When you do not answer', 'Refuse it after 30 seconds');
    same(await asked(signIns, 2), [{ command: 'screenSharing', on: true }, { command: 'screenSharing', silence: 'refuse' }], 'asked');
    const sharing = signIns.status.accounts[0].screenSharing;
    sharing.session = { asker: 'Ann', site: 'std-org-0001', control: true, allowedBy: 'person', since: 1797900000 };
    signIns.tell();
    await button('Take Control Back');
    await desk.gone('Take Control Back');
    await button('Stop');
    await desk.gone('Sees your screen.');
    same(await asked(signIns, 2), [{ command: 'screenSharingControl', on: false }, { command: 'screenSharingStop' }], 'asked');
    signIns.refuse('screenSharing', 'managed', 'Your organization decides this.');
    await desk.choose('When you do not answer', 'Allow it after 30 seconds');
    await desk.reads('Your organization decides this.');
    await button('Close', { within: 'That did not work' });
    sharing.silenceFixed = true;
    signIns.tell();
    await desk.reads('An administrator decided this.');
    signIns.asked.length = 0;
  },
  async 'a sign-in that has ended is begun again'() {
    signIns.status.accounts[0].sites[0].ended = 'expired';
    signIns.tell();
    await desk.reads('Your sign-in has ended');
    assert(!(await desk.words()).includes('Drives'), 'things that do not work now');
    await button('Sign In Again…');
    await button('Sign In', { within: 'Sign In Again' });
    await desk.gone('Your sign-in has ended');
    same((await asked(signIns)).map(one => [one.command, one.site]), [['login', 'std-org-0001']], 'asked');
  },
  async 'an account that is locked says how it opens'() {
    signIns.tell({ accounts: [{ ...account(), locked: true }], managed: null });
    await desk.reads('Your sign-ins are locked');
    signIns.tell({ accounts: [account(organization())], managed: null });
  },
  async 'a link that a program opens is used only after a yes'() {
    signIns.asked.length = 0;
    execFileSync(PROGRAM, [`identity-standard://identity-standard/setup?url=${encodeURIComponent('https://acme-test.ui.direct/invite?a=acme-test.ui.direct&src=ucs&v=4.1&id=olink-0001&code=4001')}`]);
    await desk.reads('This is an invitation to a UniFi site.');
    same(signIns.asked, [], 'asked before a yes');
    await desk.keys('Escape');
    await desk.gone('This is an invitation');
  },
  async 'signing out asks first'() {
    await button('Sign Out…');
    await desk.reads('Sign out of Acme?');
    await button('Sign Out');
    await desk.reads('You are not signed in to a UniFi site');
    same((await asked(signIns)).map(one => one.command), ['logout'], 'asked');
  },
};
/// Pictures of everything in light and dark, for a person to look at and for the README.
async function pictures() {
  const large = process.env.SIZE.startsWith('2732');
  const all = async mode => {
    signIns.tell({ accounts: [account()], managed: null });
    remote.tell(unpaired());
    await page('Remote Desktop');
    await picture(`${mode}-new`, false);
    await button('Set Up');
    await picture(`${mode}-set-up`);
    await desk.write('Setup code or link', CODE);
    await button('Next');
    await desk.reads('This Will Be Done');
    await picture(`${mode}-plan`);
    await desk.keys('Escape', 'Escape');
    await page('UniFi Account');
    await picture(`${mode}-signed-out`, false);
    await page('Remote Desktop');
    remote.tell({ ...paired(), password: true, session: watching() });
    await picture(`${mode}-remote-desktop`, false);
    await desk.tabTo('Unpair…');
    await picture(`${mode}-remote-desktop-end`, false);
    const site = organization();
    Object.assign(site.wifi[0], { connected: true, chosen: true });
    const own = account(site);
    own.vpn = { phase: 'connected', mine: true, site: site.site, vpn: 'v1', name: 'Main Office', all_traffic: true };
    own.screenSharing = { on: true, silence: 'allow', silenceFixed: false, session: { asker: 'Ann', control: true } };
    own.notices = [{ at: 1797900000, kind: 'certificateChanged', address: '192.0.2.1', message: 'The certificate of the console at 192.0.2.1 changed. Nothing was sent to it.' }];
    signIns.tell({ accounts: [own], managed: null });
    await page('UniFi Account');
    await picture(`${mode}-account`, false);
    await desk.tabTo('Look At It…');
    await picture(`${mode}-account-middle`, false);
    await desk.tabTo('Decide…');
    await picture(`${mode}-account-end`, false);
    await button('Look At It…');
    await picture(`${mode}-certificate`);
    await desk.keys('Escape');
    await desk.gone('Install this certificate?');
  };
  // This desktop has no portal that would tell programs about dark, or the font.
  for (const mode of ['light', 'dark']) {
    process.env.ADW_DEBUG_COLOR_SCHEME = `prefer-${mode}`;
    await start();
    if (large) desk.run('gdctl', 'set', '--logical-monitor', '--primary', '--scale', '2', '--monitor', 'Meta-0');
    await all(mode);
    if (mode === 'light') await stop();
  }
  desk.shell('global.display.focus_window.move_resize_frame(true, 400, 60, 380, 640); true');
  await picture('narrow', false);
}

async function test() {
  await start();
  const only = process.env.ONLY;
  if (only) {
    remote.tell(paired());
    signIns.tell({ accounts: [account(organization())], managed: null });
    await page('UniFi Account');
  }
  for (const [name, one] of Object.entries(tests).filter(([name]) => new RegExp(only).test(name))) {
    await one();
    console.log(`ok   ${name}`);
  }
  console.log('ALL OK');
}

let failed = 0;
try {
  await (process.env.SCENE === 'pictures' ? pictures : test)();
} catch (error) {
  console.log(`FAIL ${error.stack}\n${called()}`);
  desk.picture('/pictures/failed.png', true);
  failed = 1;
}
await stop().catch(() => {});
desk.end();
remote.close();
signIns.close();
a11y.kill();
process.exit(failed);
