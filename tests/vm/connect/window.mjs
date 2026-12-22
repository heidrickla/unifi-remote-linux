// The settings window as a person has it who never opens a terminal: installed in a GNOME desktop,
// set up, used for everything a site offers, and with the real questions for a password. Runs as root
// in the machine that run.sh boots; everything in the desktop runs as ada.
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { CONNECT, DIRECT, DRIVE, GATEWAY, PASSWORD, RADIUS, REMOTE, WEB, WORLD, person, prepare, say, seen, sh, signedIn, site_, states } from './machine.mjs';
import { ask, assert, begin, cli, heard, joined, run, same, sleep, status, until } from '../../e2e/harness.mjs';
import { Program, people } from '../../e2e/sharing.mjs';
import { Desk } from '../../window/desk.mjs';

const ID = 'org.unifi-remote-linux.Window';
let desk;
/// How often the desktop asked for a password.
let questions = 0;
const button = (name, what) => desk.press(name, { role: 'button', ...what });
const page = name => desk.press(name, { role: 'page tab' });
const picture = async (name, whole = true) => { await sleep(1500); desk.picture(`/tmp/${name}.png`, whole); sh(`mv '/tmp/${name}.png' /opt/shots/`); };
const asks = () => desk.shell('Main.modalCount > 0').includes("'true'");
const asked = () => until('a question for a password', asks, 30);
/// Gives the administrator's password.
async function agree() {
  await asked();
  questions += 1;
  await sleep(1000);
  await desk.keys(...[...PASSWORD].map(letter => letter.charCodeAt(0)), 'Return');
  await until('the question going', () => !asks(), 30);
}
async function refuse() {
  await asked();
  await sleep(1000);
  await desk.keys('Escape');
  await until('the question going', () => !asks(), 30);
}
/// The administrator's yes lasts some minutes. This ends it.
const forget = () => desk.run('systemd-run', '--user', '--quiet', '--pipe', '--wait', 'busctl', 'call', 'org.freedesktop.PolicyKit1', '/org/freedesktop/PolicyKit1/Authority', 'org.freedesktop.PolicyKit1.Authority', 'RevokeTemporaryAuthorizations', '(sa{sv})', 'unix-session', '1', 'session-id', 's', sh('loginctl show-user ada -p Display --value'));
const open = () => desk.shell(`imports.gi.Shell.AppSystem.get_default().lookup_app('${ID}.desktop').activate(); true`);
const close = async () => { sh(`pkill -u ada -f '^/usr/bin/unifi-remote-window( --gapplication-service)?$' || true`); await until('the window going', async () => !(await desk.ask('there'))); };
/// A link that a browser or a message opens.
const link = address => desk.run('xdg-open', address);
const trusted = () => sh(`openssl verify ${WORLD}/leaf.pem 2>&1 || true`).endsWith('OK');
const enabled = () => sh(`systemctl is-enabled ${REMOTE} || true`);

const tests = {
  async 'the installer adds the window where there is a desktop'() {
    const said = sh('cd /opt/dist && UNIFI_REMOTE_FROM=/opt/dist setsid -w sh /opt/repo/packaging/install.sh < /dev/null 2>&1');
    assert(said.includes('unifi-remote and unifi-remote-desktop, because there is a desktop here'), said);
    same(sh("dpkg-query -W -f '${Package} ${db:Status-Status}\\n' 'unifi-remote*' | grep -c ' installed$'"), '2', 'packages');
    same(states(REMOTE), 'inactive disabled', 'the service before the set-up');
  },
  async 'it is in the app menu, and opens without signing in again'() {
    await until('its entry', () => desk.shell(`imports.gi.Shell.AppSystem.get_default().lookup_app('${ID}.desktop')?.get_name()`).includes('Unofficial UniFi Remote'));
    open();
    await desk.reads('Open this computer from anywhere', 40);
    await picture('new');
  },
  async 'the set-up changes nothing without the yes of an administrator'() {
    await button('Set Up');
    await desk.write('Setup code or link', 'invented-code-0000');
    await button('Next');
    await desk.reads('This Will Be Done');
    await button('Go Ahead');
    await asked();
    await picture('question');
    await refuse();
    await desk.reads('no administrator of this computer agreed');
    same(states(REMOTE), 'inactive disabled', 'the service after a no');
  },
  async 'a wrong code leads back, and one password is enough for it all'() {
    await button('Go Ahead');
    await agree();
    await desk.reads('Setup code or link', 40);
    await desk.until('why', async () => (await desk.words()).some(one => /expired|used|unknown/.test(one)));
    await picture('wrong-code');
    await desk.write('Setup code or link', await ask('code'));
    await button('Next');
    await button('Go Ahead');
    await desk.reads('This computer is paired.', 40);
    await button('Close', { within: 'Done', nth: 1 });
    await desk.reads('Ready', 40);
    same(states(REMOTE), 'active enabled', 'the service');
    same(questions, 1, 'questions for a password');
  },
  async 'who is connected shows, can only watch at once, and is stopped'() {
    const viewer = await joined();
    await desk.reads(`${(await status()).session.viewer} is connected`);
    await picture('connected');
    // The two for the README, and the open window follows the desktop to dark.
    const scheme = name => desk.run('gsettings', 'set', 'org.gnome.desktop.interface', 'color-scheme', name);
    await picture('remote-desktop', false);
    scheme('prefer-dark');
    await picture('remote-desktop-dark', false);
    scheme('default');
    await desk.turn('Viewers can only watch');
    await until('only watching', async () => (await status()).viewOnly);
    await desk.turn('Viewers can only watch');
    await until('full control', async () => !(await status()).viewOnly);
    await button('Stop');
    same((await heard(viewer, 'type', 'sessionEnded')).reason, 'localStop', 'reason');
    await viewer.close();
    await button('Let Viewers In');
    await desk.reads('Ready');
    same(questions, 1, 'questions for a password');
  },
  async 'every setting reaches the service'() {
    const real = (await desk.choices('The desktop starts with')).at(-1);
    await desk.choose('The desktop starts with', real);
    const { monitor } = await until('a monitor', async () => { const now = await status(); return now.monitor !== 'primary' && now; });
    say(`${real}: ${monitor}`);
    assert(real.includes(monitor), monitor);
    await desk.choose('The desktop starts with', 'The main monitor');
    await desk.choose('Most video to send', '2 Mb/s');
    await until('the limit', async () => (await status()).maxBitrate === 2000000);
    await desk.choose('Most video to send', 'No limit');
    await desk.choose('Screen', 'Always the desktop');
    await until('the source', async () => (await status()).source === 'desktop');
    await desk.turn('Let viewers connect');
    await until('closed', async () => (await status()).closed);
    await desk.turn('Let viewers connect');
    await until('open', async () => !(await status()).closed);
    await button('Set…');
    await button('Turn On');
    await desk.reads('Write it down now.');
    assert((await status()).password, 'a password');
    await button('Close', { within: 'Done', nth: 1 });
    await button('Remove');
    await until('no password', async () => !(await status()).password);
    await desk.turn('Start with the computer');
    await until('it not starting', () => enabled() === 'disabled');
    await desk.turn('Start with the computer');
    await until('it starting', () => enabled() === 'enabled');
  },
  async 'a no to the question puts the switch back'() {
    forget();
    await desk.turn('Viewers can only watch');
    await refuse();
    await desk.reads('no administrator of this computer agreed');
    await button('Close', { within: 'That did not work' });
    assert(!(await status()).viewOnly, 'the setting');
    assert(!(await desk.tree()).find(it => it.role === 'switch' && it.name === 'Viewers can only watch').checked, 'the switch');
  },
  async 'a service that stopped is started from the window'() {
    sh(`systemctl stop ${REMOTE}`);
    await desk.reads('Remote Desktop is not running');
    await button('Start');
    await agree();
    await desk.reads('Ready', 40);
  },
  async 'an invitation link opens the window and signs in after a yes'() {
    await close();
    link(site_.servers().links.organization);
    await desk.reads('This is an invitation to a UniFi site.', 40);
    same(states(CONNECT), 'inactive disabled', 'the service before the yes');
    await button('Sign In', { within: 'Sign In' });
    await agree();
    await desk.reads('Signed in as', 60);
    await picture('site');
    assert(!sh('ps -eo args').includes('identity-standard'), 'the link is in an argument list');
  },
  async 'the VPN carries everything, or what was chosen'() {
    same(seen(WEB), DIRECT, 'before');
    await desk.turn('Main VPN');
    await until('the VPN', () => seen(WEB) === GATEWAY, 40);
    await desk.reads('The VPN is connected');
    await desk.turn('Main VPN');
    await until('no VPN', () => seen(WEB) === DIRECT, 40);
    await desk.turn('Split VPN');
    await until('the split VPN', () => seen('10.20.0.10') === '10.9.0.2', 40);
    same(seen(WEB), DIRECT, 'the rest');
    await desk.turn('Split VPN');
    await until('no split VPN', () => seen('10.20.0.10') === '', 40);
  },
  async 'WiFi in use is cut only after a yes'() {
    sh('nmcli connection add type wifi con-name Home ssid Home wifi-sec.key-mgmt wpa-psk wifi-sec.psk the-persons-own; nmcli device wifi rescan || true');
    const network = () => sh('nmcli -g GENERAL.CONNECTION device show wlan0');
    await until('Home', () => { sh('nmcli -w 20 connection up Home || true'); return network() === 'Home'; }, 60);
    await desk.turn('WiFi: Acme Office');
    await desk.reads('Cut this connection?');
    await desk.keys('Return');
    await desk.gone('Cut this connection?');
    same(network(), 'Home', 'after a no');
    await desk.turn('WiFi: Acme Office');
    await button('Cut It');
    await until('the site\'s WiFi', () => network().includes('Acme Office'), 60);
    await desk.turn('WiFi: Acme Office');
    await until('Home again', () => network() === 'Home', 60);
    sh('nmcli connection delete Home');
  },
  async 'wired sign-in is turned on and off'() {
    await desk.turn('Wired sign-in');
    await until('its port', async () => (await desk.words()).some(one => one.startsWith('Signed in:')), 60);
    await desk.turn('Wired sign-in');
    await desk.gone('Signed in:');
  },
  async 'a drive is connected and opened'() {
    await desk.turn('Pat');
    const folder = `/run/user/${sh('id -u ada')}/gvfs`;
    await until('a file', () => sh(`runuser -u ada -- bash -c 'cat ${folder}/*share=pat*/note.txt' 2> /dev/null || true`) === 'from the drive', 40);
    await desk.turn('Pat');
    await until('no drive', () => sh(`runuser -u ada -- bash -c 'ls ${folder}'`) === '', 40);
  },
  async 'a certificate is trusted only after both yeses'() {
    await button('Look At It…');
    await desk.reads('SHA-256');
    await picture('certificate');
    await desk.keys('Return');
    await desk.gone('SHA-256');
    await button('Look At It…');
    await button('Install');
    await refuse();
    await desk.reads('no administrator of this computer agreed');
    await button('Close', { within: 'That did not work' });
    assert(!trusted(), 'after a no');
    await button('Look At It…');
    await button('Install');
    await agree();
    await until('trust', trusted);
  },
  async 'who sees the shared screen shows, and is stopped'() {
    const hands = new Program(['systemd-run', '--quiet', '--user', '--machine=ada@.host', '--wait', '--pipe', '--collect', 'gjs', '/opt/repo/tests/e2e/hands.js']);
    const { says, sharing, asks: wants, hears, free } = people({ site: site_, hands, person });
    await desk.turn('Sites may ask to see your screen');
    await until('it can work', async () => { const now = await sharing(); return now.on && !now.problem; }, 60);
    await desk.choose('When you do not answer', 'Refuse it after 30 seconds');
    await until('silence refusing', async () => (await sharing()).silence === 'refuse');
    await desk.choose('When you do not answer', 'Allow it after 30 seconds');
    await until('silence allowing', async () => (await sharing()).silence === 'allow');
    const viewer = await wants();
    await says('wants to see your screen');
    await sleep(800);
    await hands.ask('press Allow');
    same((await hears(viewer, 'sessionResponse')).accepted, true, 'the answer');
    await desk.reads('Sees your screen.', 40);
    // Before it is connected a viewer's request for control is refused without a question.
    await viewer.evaluate(() => viewer.until(m => m.open === 'controlInput', 40));
    await viewer.evaluate(() => tellSite({ type: 'controlRequest' }));
    await says('wants to use your mouse and keyboard');
    await sleep(800);
    await hands.ask('press Allow');
    await desk.reads('Sees your screen and can use the mouse and the keyboard.', 40);
    await picture('sharing');
    await button('Take Control Back');
    await desk.gone('can use the mouse and the keyboard');
    assert((await sharing()).session, 'the session ended with the control');
    await button('Stop');
    await hears(viewer, 'sessionEnd');
    await free();
    await desk.gone('Sees your screen.');
    await viewer.close();
    await desk.turn('Sites may ask to see your screen');
    await until('it off', async () => !(await sharing()).on);
    hands.child.kill();
  },
  async 'a sign-in that has ended says so and is begun again'() {
    same(await site_.tell('expire'), 'expired', 'the site');
    await sleep(11000);
    await close();
    open();
    await page('UniFi Account');
    await desk.reads('Your sign-in has ended', 40);
    await desk.reads('Installed.');
    await picture('ended');
    same(await site_.tell('password'), 'password', 'how the organization signs people in');
    await button('Sign In Again…');
    await button('Sign In', { within: 'Sign In Again' });
    const { username, password } = site_.servers();
    await desk.write('User name', username);
    await desk.write('Password', 'not the password');
    await button('Sign In', { within: 'Sign In', nth: 0 });
    await desk.until('a refusal', async () => (await desk.tree()).some(it => it.role === 'label' && /password/i.test(it.name) && it.name.includes(' ') && it.name.endsWith('.')));
    await desk.write('Password', password);
    await desk.keys('Return');
    await desk.gone('Your sign-in has ended');
  },
  async 'signing out takes everything along'() {
    assert(trusted(), 'before');
    await button('Sign Out…');
    await button('Sign Out', { within: 'Sign out of Acme Test?' });
    await desk.reads('Everything that came from it was removed from this computer.', 40);
    assert(!trusted(), 'the certificate is still trusted');
    await desk.keys('Escape');
    await desk.gone('Everything that came from it');
    await desk.reads('You are not signed in to a UniFi site');
  },
  async 'a sign-in in the browser ends with a link that the window takes'() {
    same(await site_.tell('browser'), 'browser', 'how the organization signs people in');
    await button('Sign In');
    await desk.write('Link or organization', site_.servers().organization);
    await button('Sign In', { within: 'Sign In' });
    await desk.reads('Sign In with Your Browser', 40);
    await picture('browser');
    link(site_.servers().links.return[0]);
    await desk.reads('Signed in as', 40);
    writeFileSync('/opt/secrets', await site_.tell('secrets'));
  },
  async 'the tray icon shows who is connected and stops them'() {
    desk.run('gnome-extensions', 'enable', 'ubuntu-appindicators@ubuntu.com');
    const items = () => desk.run('gdbus', 'call', '--session', '--dest', 'org.kde.StatusNotifierWatcher', '--object-path', '/StatusNotifierWatcher', '--method', 'org.freedesktop.DBus.Properties.Get', 'org.kde.StatusNotifierWatcher', 'RegisteredStatusNotifierItems');
    const name = (await until('the icon', () => { try { return items().match(/org\.kde\.StatusNotifierItem-\d+-\d+|:\d+\.\d+/); } catch { return null; } }, 40))[0];
    const icon = () => desk.run('gdbus', 'call', '--session', '--dest', name, '--object-path', '/StatusNotifierItem', '--method', 'org.freedesktop.DBus.Properties.Get', 'org.kde.StatusNotifierItem', 'IconName');
    const menu = (method, ...args) => desk.run('gdbus', 'call', '--session', '--dest', name, '--object-path', '/MenuBar', '--method', `com.canonical.dbusmenu.${method}`, ...args);
    const click = label => {
      const layout = menu('GetLayout', '0', '--', '-1', '[]');
      const id = layout.match(new RegExp(`\\((\\d+), \\{[^{}]*'label': <'${label}'>`))?.[1];
      assert(id, `no "${label}" in ${layout}`);
      menu('Event', id, 'clicked', "<''>", '0');
    };
    await until('the icon at rest', () => icon().includes(`${ID}-symbolic`));
    const viewer = await joined();
    await until('the icon of a session', () => icon().includes(`${ID}-connected-symbolic`));
    await picture('tray');
    forget();
    // Without a question: whoever sits here can always end it. Letting viewers in takes one.
    click('Stop');
    same((await heard(viewer, 'type', 'sessionEnded')).reason, 'localStop', 'reason');
    await viewer.close();
    await until('the icon after Stop', () => icon().includes(`${ID}-off-symbolic`));
    click('Let Viewers In');
    await agree();
    await until('it ready', async () => !(await status()).stoppedUntil);
    await close();
    click('Open Settings');
    await desk.reads('Ready', 40);
  },
  async 'unpairing asks first'() {
    await page('Remote Desktop');
    await button('Unpair…');
    await button('Unpair', { within: 'Unpair this computer?' });
    const unpaired = async () => (await status()).connection === 'unpaired';
    // The yes for the tray icon need not count for the window.
    await until('an answer', async () => asks() || await unpaired(), 30);
    say(`the window ${asks() ? 'asks for the password too' : 'may do it without another password'}`);
    await picture('unpair');
    if (asks()) await agree();
    await until('no pairing', unpaired, 30);
  },
  async 'no secret is in a log, and removing leaves nothing'() {
    const secrets = [...JSON.parse(readFileSync('/opt/secrets', 'utf8')), DRIVE, RADIUS, PASSWORD].filter(secret => secret.length > 7);
    const journal = execFileSync('journalctl', ['--no-pager', '-o', 'cat'], { encoding: 'utf8', maxBuffer: 1 << 28 });
    for (const secret of secrets) assert(!journal.includes(secret), `a secret of ${secret.length} characters is in the journal`);
    const said = sh(`journalctl --no-pager -o cat _COMM=unifi-remote-wi | sort | uniq -c | sort -rn | head -20`);
    say(said || 'the window wrote nothing to the journal');
    assert(sh('pgrep -f "^/usr/bin/unifi-remote-window --tray" || true'), 'no tray icon to take along');
    sh('dpkg --purge unifi-remote-desktop unifi-remote 2>&1');
    same(sh('pgrep -f "^/usr/bin/unifi-remote" || true'), '', 'programs');
    same(sh("find /usr /etc -xdev -iname '*unifi*' -not -path '*.d*' | sort"), '', 'files left');
  },
};

process.on('exit', code => {
  if (code) say(sh(`journalctl --no-pager -b -o short-monotonic -u ${CONNECT} -u ${REMOTE} _COMM=unifi-remote-wi + _COMM=pkexec -n 60 || true`));
  sh('sync; systemctl --no-block poweroff');
  site_?.child.kill();
  desk?.end();
});
sh(`echo ada:${PASSWORD} | chpasswd`);
say(sh('. /etc/os-release; echo "$PRETTY_NAME"; uname -r'));
sh('/opt/repo/tests/vm/connect/world.sh desktop 2>&1', { DRIVE, RADIUS });
await prepare();
await signedIn();
const id = sh('id -u ada');
const session = [`XDG_RUNTIME_DIR=/run/user/${id}`, `DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${id}/bus`, 'WAYLAND_DISPLAY=wayland-0', 'XDG_CURRENT_DESKTOP=ubuntu:GNOME'];
await sleep(8000);
desk = new Desk(['runuser', '-u', 'ada', '--', 'env', '-C', '/home/ada', ...session]);
desk.shell('Main.overview.hide(); true');
await begin(async () => {});
await run(tests);
