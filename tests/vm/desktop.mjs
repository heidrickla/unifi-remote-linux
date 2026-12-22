// The desktop as a viewer has it: a real GNOME session on the machine's own screen, shown and
// controlled through the installed service and the desktop helper.
import { execFileSync, spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { createInterface } from 'node:readline';
import { assert, cli, free, heard, joined, leave, same, sees, sleep, status, tell, type, until } from '../e2e/harness.mjs';

const sh = command => execFileSync('sh', ['-c', command], { encoding: 'utf8' });
const session = () => sh('loginctl show-seat seat0 -p ActiveSession --value').trim();
const property = name => { const id = session(); return id && sh(`loginctl show-session ${id} -p ${name} --value`).trim(); };
/// Whose process the desktop helper is, if it runs.
const helper = () => sh("pgrep -f '^/usr/bin/unifi-remote-agent-desktop' | xargs -r ps -o user= -p || true").trim();
const PAGE = [18, 22, 28];
export const RED = [255, 0, 0];
/// The target window's first bar is red.
export const BAR = { x: 1 / 16, y: 1 / 16 };
/// Inside its text field.
const FIELD = { x: 0.95, y: 0.95 };

export { desktop as here } from './packages.mjs';

/// A window in ada's session that says what reaches it, one JSON object a line.
class Target {
  said = [];

  async open() {
    await until("ada's session", () => property('Type') === 'wayland' && property('State') === 'active', 90);
    const uid = sh('id -u ada').trim();
    await until('the compositor', () => existsSync(`/run/user/${uid}/wayland-0`), 60);
    await sleep(8000);
    this.child = spawn('runuser', ['-u', 'ada', '--', 'env', `XDG_RUNTIME_DIR=/run/user/${uid}`, `DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${uid}/bus`,
      'WAYLAND_DISPLAY=wayland-0', 'GTK_A11Y=none', 'GSK_RENDERER=cairo', 'gjs', '/opt/target.js'], { stdio: ['pipe', 'pipe', 'inherit'] });
    createInterface({ input: this.child.stdout }).on('line', line => { if (line.startsWith('{')) this.said.push(JSON.parse(line)); });
    await this.hears('its start', m => m.ready, 60);
  }

  tell(line) { this.child.stdin.write(`${line}\n`); }
  hears(what, test, seconds) { return until(what, () => this.said.find(test), seconds); }
}
export const target = new Target();

const move = (page, x, y) => tell(page, 'input', { type: 'pointerMove', x, y });
async function click(page, { x, y }) {
  await move(page, x, y);
  for (const down of [true, false]) await tell(page, 'input', { type: 'pointerButton', x, y, button: 'left', down });
}
/// Types on the lock page.
async function answer(page, password) {
  await sleep(1000);
  await type(page, `${password}\n`);
}

export const tests = password => ({
  async 'the desktop of the person signed in is shown'() {
    await target.open();
    const began = Date.now();
    const page = await joined();
    // GNOME begins with its overview; the key that leaves it comes from the viewer.
    await page.evaluate(() => viewer.press('Escape'));
    await sees(page, RED, BAR);
    console.log(`     picture ${((Date.now() - began) / 1000).toFixed(1)} s after opening the page`);
    const now = await status();
    same(now.session.source, 'desktop', 'source');
    same(helper(), 'ada', "the helper's user");
    same((await page.evaluate(() => viewer.stats())).mime, 'video/H264', 'codec');
    await leave(page);
    await until('the helper leaving', () => !helper());
  },
  async 'typing, the pointer and the clipboard reach the desktop'() {
    const page = await joined();
    await sees(page, RED, BAR);
    await click(page, FIELD);
    await target.hears('a click', m => m.button === 1 && m.down);
    target.tell('clear');
    await page.evaluate(() => { for (const key of ['KeyH', 'KeyI', 'Space']) viewer.press(key); viewer.press('ShiftLeft', 'KeyA'); });
    await type(page, 'nd 42');
    await target.hears('the text', m => m.text === 'hi And 42');
    await move(page, 0.25, 0.5);
    const at = await target.hears('the pointer', m => m.x !== undefined && Math.abs(m.x / 1280 - 0.25) < 0.01);
    assert(at.y > 0, JSON.stringify(at));
    await tell(page, 'clipboard', { type: 'clipboardText', id: 1, part: 0, last: true, text: 'from the viewer: Grüße' });
    await target.hears('the clipboard', m => m.clipboard === 'from the viewer: Grüße');
    await click(page, FIELD);
    target.tell('copy "from the desktop: 漢字"');
    await page.evaluate(() => viewer.until(m => m.type === 'clipboardText' && m.text === 'from the desktop: 漢字'));
    await leave(page);
  },
  async 'the picture follows the window'() {
    const page = await joined();
    const { width, height } = await sees(page, RED, BAR);
    await tell(page, 'control', { type: 'viewport', width: 800, height: 600 });
    const small = await until('a smaller picture', async () => { const seen = await page.evaluate(() => viewer.look()); return seen.width <= 800 && seen; });
    assert(small.height <= 600 && Math.abs(small.width / small.height - width / height) < 0.02, `${JSON.stringify(small)} from ${width}x${height}`);
    await sees(page, RED, BAR);
    await leave(page);
  },
  async 'a screen that locks is opened with the password only'() {
    const page = await joined();
    await sees(page, RED, BAR);
    sh(`loginctl lock-session ${session()}`);
    same((await heard(page, 'type', 'desktopSwitching')).to, 'loginWindow', 'to the page');
    await sees(page, PAGE, { x: 0.9, y: 0.9 });
    same(property('LockedHint'), 'yes', 'locked');
    await answer(page, 'not the password');
    await sleep(4000);
    same(property('LockedHint'), 'yes', 'after a wrong password');
    await answer(page, password);
    await page.evaluate(() => viewer.until(m => m.type === 'desktopSwitching' && m.to === 'account', 20));
    await sees(page, RED, { ...BAR, seconds: 20 });
    same(property('LockedHint'), 'no', 'after the password');
    await leave(page);
    same(property('LockedHint'), 'no', 'it was open when the viewer came');
  },
  async 'a screen that was locked is locked again'() {
    sh(`loginctl lock-session ${session()}`);
    await until('the lock', () => property('LockedHint') === 'yes');
    const page = await joined();
    await sees(page, PAGE, { x: 0.9, y: 0.9 });
    await answer(page, password);
    await sees(page, RED, { ...BAR, seconds: 20 });
    await leave(page);
    await until('locking again', () => property('LockedHint') === 'yes');
    sh(`loginctl unlock-session ${session()}`);
    await until('the end of the test', () => property('LockedHint') === 'no');
  },
  async 'ada ends a session at the desktop without a password'() {
    const page = await joined();
    // As from a terminal on ada's desktop.
    sh('systemd-run --quiet --user --machine=ada@.host --wait --pipe unifi-remote stop');
    same((await heard(page, 'type', 'sessionEnded')).reason, 'localStop', 'reason');
    await page.close();
    await cli(['open']);
    await free();
  },
  async 'the desktop does not lock itself while someone watches, and does afterwards'() {
    const set = (schema, key, value) => sh(`systemd-run --quiet --user --machine=ada@.host --wait gsettings set org.gnome.desktop.${schema} ${key} ${value}`);
    await cli(['mode', 'view']);
    const page = await joined();
    await sees(page, RED, BAR);
    set('session', 'idle-delay', 15);
    await sleep(45_000);
    same(property('LockedHint'), 'no', 'while it is watched');
    await sees(page, RED, BAR);
    await leave(page);
    await until('it locking itself', () => property('LockedHint') === 'yes', 60);
    set('session', 'idle-delay', 0);
    sh(`loginctl unlock-session ${session()}`);
    await until('the end of the test', () => property('LockedHint') === 'no');
    await cli(['mode', 'full']);
  },
  async 'watching leaves the desktop alone'() {
    await cli(['mode', 'view']);
    const page = await joined();
    await sees(page, RED, BAR);
    same((await heard(page, 'type', 'hello')).operations, ['view'], 'hello');
    target.said.length = 0;
    await click(page, FIELD);
    await type(page, 'not wanted');
    await page.evaluate(() => viewer.press('KeyA'));
    await tell(page, 'clipboard', { type: 'clipboardText', id: 1, part: 0, last: true, text: 'not wanted' });
    await sleep(2000);
    same(target.said, [], 'what reached the desktop');
    await cli(['mode', 'full']);
    await page.evaluate(() => viewer.until(m => m.type === 'desktopSwitched'));
    await sees(page, RED, BAR);
    await sleep(500);
    await click(page, FIELD);
    await target.hears('a click', m => m.button === 1 && m.down);
    await leave(page);
  },
  async 'with nobody signed in the console is shown'() {
    sh('systemctl stop gdm3 || systemctl stop gdm');
    await until('the session ending', () => property('Type') !== 'wayland', 60);
    const page = await joined();
    same((await status()).session.source, 'console', 'source');
    await leave(page);
  },
});
