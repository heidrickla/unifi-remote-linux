// The window as somebody has it in front of them: what it shows, pressing, typing and pictures.
import { execFileSync, spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
export const sleep = ms => new Promise(done => setTimeout(done, ms));
export const assert = (truth, what) => { if (!truth) throw new Error(what); };
export const same = (a, b, what) => assert(JSON.stringify(a) === JSON.stringify(b), `${what}: ${JSON.stringify(a)} is not ${JSON.stringify(b)}`);

export class Desk {
  waiting = [];
  /// `as` is the command that runs a program in the person's session.
  constructor(as = []) {
    this.as = as;
    const [program, ...rest] = [...as, 'gjs', join(here, 'hands.js')];
    this.child = spawn(program, rest, { stdio: ['pipe', 'pipe', 'inherit'] });
    createInterface({ input: this.child.stdout }).on('line', line => { if (line.startsWith('{')) this.waiting.shift()?.(JSON.parse(line)); });
  }
  end() { this.child.stdin.end(); }
  /// Runs a program in the person's session.
  run(...command) {
    const [program, ...rest] = [...this.as, ...command];
    return execFileSync(program, rest, { encoding: 'utf8' });
  }

  async try(command, what = {}) {
    const answer = new Promise(done => this.waiting.push(done));
    this.child.stdin.write(`${JSON.stringify({ command, ...what })}\n`);
    return answer;
  }
  async ask(command, what) {
    const { ok, value, error } = await this.try(command, what);
    assert(ok, error);
    return value;
  }
  async until(what, test, seconds = 15) {
    const end = Date.now() + seconds * 1000;
    while (Date.now() < end) {
      const value = await test();
      if (value) return value;
      await sleep(100);
    }
    const tree = await this.words().catch(() => []);
    throw new Error(`${what} did not happen. There is: ${tree.join(' | ')}`);
  }
  tree() { return this.ask('tree'); }
  /// Everything that can be read on the screen.
  async words() {
    const tree = await this.tree();
    return [...new Set(tree.flatMap(it => [it.name, it.description, it.text]).filter(Boolean))];
  }
  reads(text, seconds) { return this.until(`"${text}"`, async () => (await this.words()).some(one => one.includes(text)), seconds); }
  async gone(text) { return this.until(`"${text}" going`, async () => !(await this.words()).some(one => one.includes(text))); }
  /// Sets something off as a screen reader does, once it is there and can be used.
  async press(name, what = {}) {
    await this.until(`pressing "${name}"`, async () => (await this.try('press', { name, ...what })).ok);
  }
  // ---- With a shell that runs what it is told ----

  shell(script) {
    const args = ['call', '--session', '--dest', 'org.gnome.Shell', '--object-path', '/org/gnome/Shell', '--method', 'org.gnome.Shell.Eval', script];
    const said = this.run('gdbus', ...args);
    assert(said.startsWith('(true'), `the shell said ${said} to ${script}`);
    return said;
  }
  async keys(...names) {
    this.shell(`global.testKeys ??= (global.stage.context?.get_backend() ?? imports.gi.Clutter.get_default_backend()).get_default_seat().create_virtual_device(imports.gi.Clutter.InputDeviceType.KEYBOARD_DEVICE); 1`);
    for (const name of names) {
      const all = typeof name === 'number' ? [name] : name.split('+');
      const press = (key, down) => this.shell(`global.testKeys.notify_keyval(global.get_current_time() * 1000, ${typeof key === 'number' ? key : `imports.gi.Clutter.KEY_${key}`}, ${down ? 1 : 0}); 1`);
      for (const key of all) press(key, true);
      for (const key of all.reverse()) press(key, false);
      await sleep(typeof name === 'number' ? 5 : 80);
    }
  }
  /// Goes to a control with the Tab key, as somebody without a pointer does.
  async tabTo(name, back = false, role = '') {
    for (let i = 0; i < 60; i += 1) {
      const focused = (await this.tree()).filter(it => it.focused);
      if (focused.some(it => it.name === name && it.role.includes(role))) return focused.at(-1);
      await this.keys(back ? 'Shift_L+Tab' : 'Tab');
    }
    throw new Error(`"${name}" cannot be reached with the keyboard`);
  }
  /// Types in a field, in place of what is there.
  async write(name, text) {
    await this.until(`"${name}"`, async () => (await this.tree()).some(it => it.role.includes('text') && it.name === name));
    await this.tabTo(name, false, 'text');
    await this.keys('Control_L+a', ...[...text].map(letter => letter.charCodeAt(0)));
  }
  /// Turns a switch with the keyboard.
  async turn(name) { await this.tabTo(name); await this.keys('space'); }
  /// Takes one of a row's choices with the keyboard.
  async choose(row, text) {
    await this.tabTo(row);
    await this.keys('space');
    await this.reads(text);
    await this.keys('Home');
    for (let i = 0; i < 20; i += 1) {
      const tree = await this.tree();
      const at = tree.findLastIndex(it => it.focused);
      if (tree.slice(at, at + 4).some(it => it.name === text)) return this.keys('Return');
      await this.keys('Down');
    }
    throw new Error(`"${text}" cannot be chosen for "${row}"`);
  }
  /// What there is to choose from for a row.
  async choices(row) {
    await this.tabTo(row);
    const before = await this.words();
    await this.keys('space');
    await sleep(500);
    const now = (await this.words()).filter(one => !before.includes(one));
    await this.keys('Escape');
    return now;
  }
  /// A picture of the window alone, or of the whole screen.
  picture(file, whole = false) {
    const [method, ...args] = whole ? ['Screenshot', 'false', 'false', file] : ['ScreenshotWindow', 'true', 'false', 'false', file];
    this.run('gdbus', 'call', '--session', '--dest', 'org.gnome.Shell.Screenshot', '--object-path', '/org/gnome/Shell/Screenshot', '--method', `org.gnome.Shell.Screenshot.${method}`, ...args);
  }
}
