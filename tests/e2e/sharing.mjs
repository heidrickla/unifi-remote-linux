// Screen sharing as the two people in it have it: a browser that asks through the invented site, and
// a person at a GNOME desktop with a mouse, a keyboard and a screen reader. The tests here run in a
// session of its own (sharing-private.sh) and in a virtual machine (tests/vm/connect/sharing.mjs).
import { spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createInterface } from 'node:readline';
import { assert, blank, same, sleep, until } from './harness.mjs';

export const RED = [255, 0, 0];
/// The first bar of the target window, and a place in its text field.
export const BAR = { x: 1 / 16, y: 1 / 16 };
const FIELD = [0.9, 0.95];
const WATCHER = readFileSync(new URL('watcher.js', import.meta.url), 'utf8');

/// A program in the person's session that takes a command a line and answers with JSON lines.
export class Program {
  said = [];
  constructor(command) {
    this.child = spawn(command[0], command.slice(1), { stdio: ['pipe', 'pipe', 'inherit'] });
    createInterface({ input: this.child.stdout }).on('line', line => { if (line.startsWith('{')) this.said.push(JSON.parse(line)); });
  }
  tell(line) { this.child.stdin.write(`${line}\n`); }
  hears(what, test, seconds) {
    return until(what, () => this.said.find(test), seconds).catch(error => { throw new Error(`${error.message}, only ${JSON.stringify(this.said.slice(-12))}`); });
  }
  async ask(line) {
    this.said = [];
    this.tell(line);
    const { done, error } = await until(`an answer to ${line}`, () => this.said.find(m => 'done' in m || 'error' in m));
    if (error) throw new Error(`${line}: ${error}`);
    return done;
  }
}

let count = 0;
/// `at` has what differs: `site`, `hands` and `target` (programs), `person(args, options)` for the
/// person's own command, and `journal()` for what the service wrote.
export function people(at) {
  const { site, hands, person } = at;
  const windows = () => hands.ask('windows');
  const says = async (words, seconds) => until(`a window with ${words}`, async () => (await windows()).find(w => w.text.some(t => t.includes(words))), seconds);
  const none = () => until('no window of ours', async () => !(await windows()).length);
  const free = async () => { await none(); await until('nobody watching', async () => !(await sharing()).session); };
  const sharing = async () => JSON.parse(await person(['account', '--json'], { quiet: true })).accounts.find(one => !one.computer).screenSharing;

  /// Somebody new, who has asked for `minutes`.
  async function asks({ name = 'Ann', peer = `peer-${count + 1}`, minutes = 30, reason = 'The printer' } = {}) {
    count += 1;
    const request = `request-${count}`;
    const page = await blank();
    await page.exposeFunction('tellSite', message => site.ask(peer, request, message));
    await page.addScriptTag({ content: WATCHER });
    await page.evaluate(() => watch({}));
    const message = { type: 'sessionRequest', userName: name, userRole: 'Admin', reason, durationMinutes: minutes, requestedAt: new Date().toISOString() };
    await site.ask(peer, request, message, heard => page.evaluate(m => viewer.hear(m), heard).catch(() => {}));
    return page;
  }
  const hears = (page, type, seconds) => page.evaluate(([type, seconds]) => viewer.until(m => m.type === type, seconds), [type, seconds]);
  const heard = (page, type) => page.evaluate(type => viewer.log.filter(m => m.type === type), type);
  const sees = (page, rgb = RED, options = BAR) => page.evaluate(([rgb, o]) => viewer.sees(rgb, o), [rgb, options]);
  const leaves = async page => { await page.evaluate(() => tellSite({ type: 'sessionEnd', reason: 'viewer_stopped' })); await page.close(); await free(); };
  /// Somebody who was allowed to look and sees the desktop.
  async function watches(options) {
    const page = await asks(options);
    await says('wants to see your screen');
    await sleep(800);
    await hands.ask('press Allow');
    same((await hears(page, 'sessionResponse')).accepted, true, 'the answer');
    await sees(page);
    return page;
  }
  return { windows, says, none, free, sharing, asks, hears, heard, sees, leaves, watches };
}

export function tests(at) {
  const { hands, target, person, journal, question } = at;
  const { windows, says, none, free, sharing, asks, hears, heard, sees, leaves, watches } = people(at);
  const click = (page, [x, y]) => page.evaluate(([x, y]) => viewer.click(x, y), [x, y]);
  const press = (page, ...codes) => page.evaluate(codes => viewer.press(...codes), codes);
  const quiet = async (what, work) => {
    await sleep(500);
    target.said.length = 0;
    await work();
    await sleep(1500);
    same(target.said.filter(m => !m.x), [], what);
  };
  /// Clicks until the desktop hears it: with control comes a new start of what shows it.
  const works = async page => {
    target.said.length = 0;
    await until('a click', async () => {
      await click(page, FIELD);
      await sleep(500);
      return target.said.some(m => m.button === 1 && m.down);
    });
    // The person's keyboard. Without one in the session, the viewer's first key would only announce its own.
    await hands.ask('keys 56');
    await sleep(500);
  };
  const controls = async (page, answer) => {
    await page.evaluate(() => tellSite({ type: 'controlRequest' }));
    const window = await says('wants to use your mouse and keyboard');
    await sleep(800);
    if (answer) await hands.ask(`press ${answer}`);
    return window;
  };

  const all = {
    async 'it is off until the person turns it on'() {
      same([(await sharing()).on, (await sharing()).silence], [false, 'allow'], 'at first');
      const page = await asks();
      await sleep(3000);
      same(await windows(), [], 'windows');
      same(await heard(page, 'sessionResponse'), [], 'answers');
      await page.close();
      await person(['sharing', 'on']);
      const now = await until('it can work', async () => { const now = await sharing(); return !now.problem && now; }, 40);
      same(now.on, true, 'on');
      await person(['sharing']);
    },
    async 'the question says who, why and how long, to a screen reader too'() {
      const page = await asks({ name: 'Ann', reason: 'The printer', minutes: 90 });
      const window = await says('“Ann” wants to see your screen');
      const all = window.text.join('\n');
      for (const words of ['Acme', 'Admin', 'Reason: The printer', '1 h 30 min', 'If you do not answer', 'Refuse', 'Allow']) assert(all.includes(words), `${words} is missing: ${all}`);
      assert(!window.focus, 'it took the keyboard');
      const left = () => windows().then(([w]) => Number(w?.text.join(' ').match(/in (\d+) second/)?.[1]));
      const before = await left();
      await sleep(2500);
      const after = await left();
      assert(before <= 30 && after < before && after > 20, `the countdown went from ${before} to ${after}`);
      await hands.ask('press Refuse');
      same((await hears(page, 'sessionResponse')).reason, 'declined', 'the answer');
      await none();
      await page.close();
    },
    async 'a press meant for what was there before does not answer'() {
      const page = await asks();
      await says('wants to see your screen');
      await hands.ask('press Allow');
      await sleep(1500);
      same(await heard(page, 'sessionResponse'), [], 'answers');
      await hands.ask('press Refuse');
      await hears(page, 'sessionResponse');
      await page.close();
    },
    async 'a click on Allow shows the screen, and one on Stop ends it'() {
      const page = await asks();
      await says('wants to see your screen');
      await sleep(1000);
      const began = Date.now();
      await hands.ask('click Allow');
      same((await hears(page, 'sessionResponse')).accepted, true, 'the answer');
      const seen = await sees(page);
      console.log(`     ${seen.width}x${seen.height}, ${Date.now() - began} ms after the click`);
      const start = await hears(page, 'sessionStart');
      same([start.origin, start.endpointUser], ['endpoint', 'ada'], 'the start');
      same((await page.evaluate(() => viewer.stats())).mime, 'video/H264', 'codec');
      await says('“Ann” sees your screen');
      const { session } = await sharing();
      same([session.asker, session.control, session.allowedBy], ['Ann', false, 'person'], 'the status');
      await person(['sharing']);
      // It may still be on its way to its corner.
      await sleep(1000);
      await hands.ask('click Stop sharing');
      same((await hears(page, 'sessionEnd')).reason, 'user_stopped', 'the end');
      await free();
      await page.close();
      const lines = journal();
      for (const words of ['"Ann" at "Acme', 'the person allowed it', 'is connected from']) assert(lines.includes(words), `${words} is not in the journal: ${lines.slice(-1500)}`);
    },
    async 'a key typed into another program answers nothing'() {
      const page = await asks();
      await says('wants to see your screen');
      target.tell('focus');
      target.said.length = 0;
      await sleep(1000);
      await hands.ask('keys 57');
      await hands.ask('keys 28');
      await hands.ask('keys 56 30');
      await target.hears('the keys', m => m.key === 28 && m.down);
      await sleep(500);
      same(await heard(page, 'sessionResponse'), [], 'answers');
      same((await windows()).length, 1, 'windows');
      await hands.ask('click Refuse');
      same((await hears(page, 'sessionResponse')).reason, 'declined', 'the answer');
      await page.close();
      target.tell('clear');
    },
    async 'silence allows, and the journal says so'() {
      const page = await asks({ name: 'Ben' });
      await says('sees your screen in');
      const began = Date.now();
      same((await hears(page, 'sessionResponse', 40)).accepted, true, 'the answer');
      const took = (Date.now() - began) / 1000;
      assert(took > 27 && took < 33, `${took} s`);
      await sees(page);
      same((await sharing()).session.allowedBy, 'countdown', 'the status');
      assert(journal().includes('"Ben" at "Acme') && journal().includes('nobody answered the countdown'), 'the journal');
      await leaves(page);
    },
    async 'silence refuses when the person wants it so'() {
      await person(['sharing', 'silence', 'refuse']);
      const page = await asks();
      await says('this is refused in');
      const answer = await hears(page, 'sessionResponse', 40);
      same(answer.accepted, false, 'the answer');
      console.log(`     reason: ${answer.reason}`);
      await none();
      await page.close();
      await person(['sharing', 'silence', 'allow'], { quiet: true });
    },
    async 'watching disturbs nothing'() {
      const page = await watches();
      await quiet('what reached the desktop', async () => {
        await click(page, FIELD);
        await press(page, 'KeyA');
        await page.evaluate(() => viewer.send('controlInput', { type: 'wheel', dx: 0, dy: 100, deltaMode: 0, x: 0.3, y: 0.6 }));
      });
      same(target.said, [], 'the pointer');
      await leaves(page);
    },
    async 'control is a question of its own: refused, then allowed to another'() {
      let page = await watches();
      const asked = await controls(page, 'Refuse');
      assert(asked.text.join().includes('can use them in'), asked.text.join());
      same((await hears(page, 'controlDenied')).reason, 'user_declined', 'the answer');
      await quiet('what reached the desktop', () => click(page, FIELD));
      await page.evaluate(() => tellSite({ type: 'controlRequest' }));
      await page.evaluate(() => viewer.until(m => m.type === 'controlDenied' && m.reason === 'busy'));
      await leaves(page);

      page = await watches();
      await controls(page, 'Allow');
      await hears(page, 'controlGranted');
      await says('can use your mouse and keyboard');
      await sees(page);
      await works(page);
      await target.ask('clear');
      await press(page, 'KeyH');
      await press(page, 'ShiftLeft', 'KeyI');
      await target.hears('the text', m => m.text === 'hI');
      await page.evaluate(() => viewer.key('KeyX', true));
      await target.hears('a key going down', m => m.key === 45 && m.down);
      // A click would take the keyboard from the target, which then hears of no key.
      await hands.ask('press Take control back');
      await hears(page, 'controlRevoked');
      await target.hears('the key going up', m => m.key === 45 && !m.down);
      await until('only watching', async () => !(await sharing()).session.control);
      await sees(page);
      await quiet('what reached the desktop afterwards', () => press(page, 'KeyA'));
      await leaves(page);
      target.tell('clear');
    },
    async 'silence gives control too'() {
      const page = await watches();
      await controls(page);
      await hears(page, 'controlGranted', 40);
      await until('control', async () => (await sharing()).session.control);
      await works(page);
      await person(['sharing', 'take-back']);
      await hears(page, 'controlRevoked');
      await leaves(page);
    },
    async 'a viewer that is gone without a word ends the session'() {
      const page = await watches();
      await page.close();
      await free();
    },
    async 'more time is asked for'() {
      const page = await watches({ minutes: 1 });
      await page.evaluate(() => tellSite({ type: 'sessionExtend', durationMinutes: 5 }));
      await says('for 5 minutes more');
      await sleep(800);
      await hands.ask('press Allow');
      await page.evaluate(() => viewer.until(m => m.type === 'sessionResponse' && m !== viewer.log.find(n => n.type === 'sessionResponse')));
      await sleep(62_000);
      await sees(page);
      await leaves(page);
    },
    async 'two ask at once, and one is told to wait'() {
      const [page, other] = [await asks({ name: 'Ann' }), await asks({ name: 'Ben' })];
      same((await hears(other, 'sessionResponse')).reason, 'busy', 'the second');
      await says('“Ann” wants to see your screen');
      same((await windows()).length, 1, 'windows');
      await sleep(800);
      await hands.ask('press Allow');
      await sees(page);
      const third = await asks({ name: 'Cem' });
      same((await hears(third, 'sessionResponse')).reason, 'busy', 'while it is shared');
      for (const one of [other, third]) await one.close();
      await leaves(page);
    },
    async 'who takes the request back leaves no window'() {
      const page = await asks();
      await says('wants to see your screen');
      await page.evaluate(() => tellSite({ type: 'sessionRequestCancel' }));
      await none();
      await page.close();
    },
    async 'a question that is killed refuses'() {
      const page = await asks();
      await says('wants to see your screen');
      question.kill();
      const answer = await hears(page, 'sessionResponse');
      same([answer.accepted, answer.reason], [false, 'error'], 'the answer');
      await sleep(1000);
      same(await windows(), [], 'windows');
      await page.close();
    },
    async 'a question that cannot open refuses, however long nobody answers'() {
      question.hide(true);
      try {
        const page = await asks();
        const answer = await hears(page, 'sessionResponse', 10);
        same([answer.accepted, answer.reason], [false, 'error'], 'the answer');
        await page.close();
      } finally {
        question.hide(false);
      }
    },
    async 'the window that says who watches comes back once, then the session ends'() {
      const page = await watches();
      await says('sees your screen');
      question.kill();
      await sleep(500);
      await says('sees your screen');
      await sees(page);
      question.kill();
      same((await hears(page, 'sessionEnd')).reason, 'error', 'the end');
      await free();
      await page.close();
    },
    async 'the picture gets smaller steps when the viewer cannot follow'() {
      const page = await watches();
      const first = await hears(page, 'qualityChange');
      same([first.tier, first.fps, first.bitrate], ['1080p30', 30, 5000000], 'at first');
      await page.evaluate(() => viewer.feedback({ decodeQueueSize: 40 }));
      await page.evaluate(() => viewer.until(m => m.tier === '1080p15'));
      await sees(page);
      await leaves(page);
    },
    async 'a session that runs ends when it is turned off'() {
      const page = await watches();
      await person(['sharing', 'off']);
      same((await hears(page, 'sessionEnd')).reason, 'user_stopped', 'the end');
      await free();
      await page.close();
      const other = await asks();
      await sleep(2000);
      same(await heard(other, 'sessionResponse'), [], 'answers');
      await other.close();
      await person(['sharing', 'on'], { quiet: true });
      await until('it can work', async () => !(await sharing()).problem, 40);
    },
    async 'signing out of the site ends what it sees'() {
      const page = await watches();
      await person(['logout']);
      same((await hears(page, 'sessionEnd')).reason, 'credential_removed', 'the end');
      await none();
      await page.close();
    },
  };
  // What a failed test leaves running would make the next one fail too.
  return Object.fromEntries(Object.entries(all).map(([name, test]) => [name, () => test().catch(async error => {
    await person(['sharing', 'stop'], { quiet: true }).catch(() => {});
    throw error;
  })]));
}
