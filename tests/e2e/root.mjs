// What only root can do: the machine's own login on the console, and opening a locked desktop.
// Needs a container with a user "ada" (see root.sh). Never run it on a computer someone uses.
// usage: node root.mjs <directory with the binaries> [part of a test's name]
import { spawn } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import {
  agentLog, assert, begin, bin, cli, free, heard, joined, leave, open, pair, run, same, sees, sleep, status, tell, type, until,
} from './harness.mjs';

const PASSWORD = readFileSync('/run/uur-ada', 'utf8').trim();
const GREEN = [0, 160, 0];
const LOCK_NOW = '/run/uur-logind/lock-now';
const LOGIND = '/run/uur-logind';
await begin(['--helper', `${bin}/mock-helper`, '--loginctl', new URL('loginctl.sh', import.meta.url).pathname]);

const locked = () => readFileSync(`${LOGIND}/locked`, 'utf8').trim();
const lock = state => writeFileSync(`${LOGIND}/locked`, state);
const calls = () => readFileSync(`${LOGIND}/calls`, 'utf8').trim().split('\n').filter(Boolean);
const forget = () => writeFileSync(`${LOGIND}/calls`, '');
// Of GNOME only its name is there.
const gnome = spawn('runuser', ['-u', 'ada', '--', 'sh', '-c', 'printf gnome-shell > /proc/$$/comm; read _']);

const tests = {
  async 'it pairs'() { await pair(); },

  async 'the console asks who is there, as the machine does'() {
    await cli(['source', 'console']);
    const page = await joined();
    await sleep(1500);
    if (process.env.SHOT) await page.screenshot({ path: `${process.env.SHOT}-login.png` });
    await type(page, 'ada\n');
    await sleep(1500);
    await type(page, `${PASSWORD}\n`);
    await sleep(1500);
    await type(page, `echo "$(id -un) $(tty) $TERM" > /tmp/uur-login\n`);
    const said = await until('the login', () => existsSync('/tmp/uur-login') && readFileSync('/tmp/uur-login', 'utf8').trim());
    assert(/^ada \/dev\/pts\/\d+ xterm-256color$/.test(said), said);
    await type(page, 'exit\n');
    same((await heard(page, 'type', 'sessionEnded')).reason, 'localStop', 'reason');
    await page.close();
    await free();
  },

  async 'a wrong password at the console lets nobody in'() {
    const page = await joined();
    await sleep(1000);
    await type(page, 'ada\n');
    await sleep(1000);
    await type(page, 'not the password\n');
    await sleep(4000);
    await type(page, 'touch /tmp/uur-broken-in\n');
    await sleep(1000);
    assert(!existsSync('/tmp/uur-broken-in'), 'it got in');
    await leave(page);
  },

  async 'the desktop is shown when someone is signed in to it'() {
    await cli(['source', 'auto']);
    lock('no');
    const page = await joined();
    await sees(page, GREEN);
    same((await status()).session.source, 'desktop', 'source');
    await leave(page);
  },

  async 'another codec is used when the browser has it, and plain H.264 when not'() {
    for (const [codec, mime] of [['av1', 'video/AV1'], ['h265', 'video/H264']]) {
      await cli(['tune', '--codec', codec]);
      const page = await joined(undefined, codec === 'av1' ? { width: 640, height: 400 } : undefined);
      await sees(page, GREEN);
      same((await page.evaluate(() => viewer.stats())).mime, mime, `codec for ${codec}`);
      await leave(page);
    }
    await cli(['tune', '--codec', 'auto']);
  },

  async 'a screen that locks is opened with the password, and left as it was found'() {
    forget();
    const page = await joined();
    await sees(page, GREEN);
    lock('yes');
    writeFileSync(LOCK_NOW, '');
    same((await heard(page, 'type', 'desktopSwitching')).to, 'loginWindow', 'to the page');
    await heard(page, 'type', 'desktopSwitched');
    await sees(page, [18, 22, 28], { x: 0.9, y: 0.9 });
    await sleep(500);
    if (process.env.SHOT) await page.screenshot({ path: `${process.env.SHOT}-lock.png` });
    await type(page, 'wrong one\n');
    await sleep(4000);
    same(locked(), 'yes', 'after a wrong password');
    same(calls(), [], 'calls after a wrong password');
    await type(page, `${PASSWORD}\n`);
    await page.evaluate(() => viewer.until(m => m.type === 'desktopSwitching' && m.to === 'account'));
    await sees(page, GREEN);
    same(locked(), 'no', 'after the right one');
    await leave(page);
    await sleep(300);
    same(calls(), ['unlock-session c1'], 'it was open when the viewer came');
  },

  async 'a screen locked before the viewer came is locked again'() {
    forget();
    lock('yes');
    const page = await joined();
    await sleep(500);
    await type(page, `${PASSWORD}\n`);
    await sees(page, GREEN);
    await leave(page);
    await until('locking again', () => locked() === 'yes');
    same(calls(), ['unlock-session c1', 'lock-session c1'], 'calls');
  },

  async 'a viewer that only watches never reaches the desktop'() {
    const got = () => readFileSync(`${LOGIND}/commands`, 'utf8').trim().split('\n').map(line => line.split(' ')[0]);
    const inputs = () => got().filter(name => /^(Pointer|Wheel|Key$|Text|SetClipboard|CtrlAltDel)/.test(name));
    const empty = () => writeFileSync(`${LOGIND}/commands`, '');
    const everything = async page => {
      const at = { x: 0.5, y: 0.5 };
      await page.evaluate(() => viewer.press('KeyA'));
      await type(page, 'typed');
      await tell(page, 'input', { type: 'pointerMove', ...at });
      for (const down of [true, false]) await tell(page, 'input', { type: 'pointerButton', ...at, button: 'left', down });
      await tell(page, 'input', { type: 'wheel', ...at, dx: 0, dy: 120 });
      await tell(page, 'clipboard', { type: 'clipboardText', id: 1, part: 0, last: true, text: 'pasted' });
      await tell(page, 'control', { type: 'ctrlAltDel' });
      await heard(page, 'type', 'ctrlAltDelResult');
      await sleep(300);
    };
    lock('no');
    empty();
    await cli(['mode', 'view']);
    let page = await joined();
    await sees(page, GREEN);
    const hello = await heard(page, 'type', 'hello');
    same([hello.operations, hello.ctrlAltDel], [['view'], 'blockedByPolicy'], 'hello');
    await everything(page);
    same([(await heard(page, 'type', 'ctrlAltDelResult')).outcome, (await heard(page, 'type', 'clipboardResult')).outcome], ['notAllowed', 'notAllowed'], 'answers');
    assert(got().includes('Start') && readFileSync(`${LOGIND}/commands`, 'utf8').includes('control: false'), 'how it was started');
    same(inputs(), [], 'input that reached the desktop');
    // The page that opens a locked screen still takes the password, and the desktop after it nothing.
    empty();
    lock('yes');
    writeFileSync(LOCK_NOW, '');
    await heard(page, 'type', 'desktopSwitched');
    await sleep(500);
    await type(page, `${PASSWORD}\n`);
    await sees(page, GREEN);
    await everything(page);
    same([locked(), inputs()], ['no', []], 'after unlocking');
    // Full control in the open session, and watching again.
    await cli(['mode', 'full']);
    await until('a helper that takes input', () => readFileSync(`${LOGIND}/commands`, 'utf8').includes('control: true'));
    await sees(page, GREEN);
    await sleep(500);
    await everything(page);
    assert(['PointerMove', 'PointerButton', 'Wheel', 'Key', 'Text', 'SetClipboard'].every(name => inputs().includes(name)), inputs().join());
    await cli(['mode', 'view']);
    empty();
    await everything(page);
    same(inputs(), [], 'after changing back');
    await leave(page);
    // A session that begins on the page may type there, and says so.
    lock('yes');
    page = await joined();
    same((await heard(page, 'type', 'hello')).operations, ['view', 'control'], 'hello on the page');
    await sleep(500);
    await type(page, `${PASSWORD}\n`);
    await sees(page, GREEN);
    await everything(page);
    same(inputs(), [], 'after opening it');
    await leave(page);
    // At the console nothing is typed either.
    await cli(['source', 'console']);
    page = await joined();
    await sleep(1500);
    // Where the name appears when it is typed. A still picture is sent again and again, so frames say nothing.
    const lit = () => page.evaluate(() => {
      const video = document.getElementById('video');
      const canvas = Object.assign(document.createElement('canvas'), { width: video.videoWidth, height: video.videoHeight });
      const context = canvas.getContext('2d');
      context.drawImage(video, 0, 0);
      return context.getImageData(0, 0, canvas.width, canvas.height).data.filter((value, i) => i % 4 === 1 && value > 120).length;
    });
    const before = await lit();
    assert(before > 0, 'no login to be seen');
    await type(page, 'ada\n');
    await sleep(1500);
    const after = await lit();
    assert(Math.abs(after - before) < 60, `the login changed: ${before} and ${after} bright points`);
    await leave(page);
    await cli(['source', 'auto']);
    await cli(['mode', 'full']);
  },

  async 'the shortcut goes to the next monitor, which stays the one after a locked screen'() {
    const got = () => readFileSync(`${LOGIND}/commands`, 'utf8').trim().split('\n');
    const names = () => got().map(line => line.split(' ')[0]).filter(name => /^(Key|NextView)$/.test(name));
    const shortcut = page => page.evaluate(() => viewer.press('ControlLeft', 'AltLeft', 'ShiftLeft', 'KeyD'));
    lock('no');
    writeFileSync(`${LOGIND}/commands`, '');
    await cli(['monitor', 'all']);
    same((await status()).monitor, 'all', 'the setting');
    let page = await joined();
    await sees(page, GREEN);
    assert(got().includes('["--monitor", "all"]'), `started with ${got()[0]}`);
    await shortcut(page);
    await until('the next view', () => names().length);
    await page.evaluate(() => viewer.press('KeyA'));
    await until('a key', () => names().length > 2);
    same(names(), ['NextView', 'Key', 'Key'], 'what reached the desktop');
    // The page that asks for the password takes no notice of it.
    writeFileSync(`${LOGIND}/commands`, '');
    lock('yes');
    writeFileSync(LOCK_NOW, '');
    await heard(page, 'type', 'desktopSwitched');
    await sleep(500);
    await type(page, PASSWORD.slice(0, 5));
    await shortcut(page);
    await type(page, `${PASSWORD.slice(5)}\n`);
    await sees(page, GREEN);
    assert(got().includes('["--monitor", "DP-2"]'), `after the locked screen: ${got()[0]}`);
    await leave(page);
    // Who only watches may look at another monitor. The next session begins as the setting says.
    await cli(['mode', 'view']);
    writeFileSync(`${LOGIND}/commands`, '');
    page = await joined();
    await sees(page, GREEN);
    assert(got().includes('["--monitor", "all"]'), `the next session: ${got()[0]}`);
    await shortcut(page);
    await page.evaluate(() => viewer.press('KeyA'));
    await until('the next view', () => names().length);
    await sleep(1000);
    same(names(), ['NextView'], 'what reached the watched desktop');
    await leave(page);
    await cli(['mode', 'full']);
    await cli(['monitor', 'primary']);
    await cli(['monitor', 'the left one'], { fails: true });
  },

  async 'an empty password opens nothing, and three wrong ones shut the page'() {
    forget();
    lock('yes');
    const page = await joined();
    await sleep(500);
    for (const wrong of ['', 'wrong', "ada'; true"]) {
      await type(page, `${wrong}\n`);
      await sleep(4000);
    }
    same((await heard(page, 'type', 'sessionEnded')).reason, 'localStop', 'reason');
    await page.close();
    await free();
    const again = await open();
    await heard(again, 'type', 'ended');
    await again.close();
    same([locked(), calls()], ['yes', []], 'still locked');
  },

  async 'nothing typed is in the journal'() {
    for (const word of [PASSWORD, 'not the password', 'wrong one']) {
      assert(!agentLog.some(line => line.includes(word)), `"${word.length} characters" in the journal`);
    }
  },

  async 'a desktop that is not GNOME leaves the console'() {
    await cli(['source', 'auto']);
    lock('no');
    gnome.stdin.end();
    await new Promise(done => gnome.on('exit', done));
    const page = await joined();
    same((await status()).session.source, 'console', 'source');
    await leave(page);
  },
};

await run(tests, ['it pairs']);
