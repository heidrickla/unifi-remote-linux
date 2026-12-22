// What the browser tests share: the stand-in backend, the agent, a browser and small helpers.
// PLAYWRIGHT names the playwright-core package, BROWSER the browser's executable, and LOG a file
// for the agent's journal. TIMES repeats each test, to find what fails only now and then.
import { execFileSync, spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, existsSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';

const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT ?? 'playwright-core');
/// Inside the virtual machine the agent is the installed one, which systemd runs.
const installed = existsSync('/opt/dist');
export const bin = installed ? '/opt/bin' : resolve(process.argv[2] ?? 'target/release');
const program = installed ? '/usr/bin/unifi-remote' : join(bin, 'unifi-remote-agent');
const only = process.argv[3];
export const dir = mkdtempSync(join(tmpdir(), 'uur-e2e-'));
export const socket = installed ? '/run/unifi-remote-agent/control' : join(dir, 'control');
export const agentLog = [];
const children = [];
let url;
let browser;

/// How many times longer everything may take, for an emulated processor.
const slow = Number(process.env.SLOW ?? 1);
export const sleep = ms => new Promise(done => setTimeout(done, ms * slow));
export const assert = (truth, what) => { if (!truth) throw new Error(what); };
export const same = (a, b, what) => assert(JSON.stringify(a) === JSON.stringify(b), `${what}: ${JSON.stringify(a)} is not ${JSON.stringify(b)}`);

function start(path, args) {
  const child = spawn(path, args, { stdio: ['ignore', 'pipe', 'pipe'] });
  child.gone = new Promise(done => child.on('exit', code => done(code)));
  children.push(child);
  return child;
}

/// Starts the backend, the service with these further arguments, and the browser. Where systemd runs
/// the service, `more` is told the backend's address instead.
export async function begin(more) {
  const mock = start(join(bin, 'mock'), [process.env.MOCK_PORT ?? '0']);
  url = await new Promise(done => createInterface({ input: mock.stdout }).once('line', done));
  browser = await chromium.launch({
    timeout: 30000 * slow,
    executablePath: process.env.BROWSER,
    args: ['--autoplay-policy=no-user-gesture-required', ...(process.env.BROWSER_ARGS?.split(' ') ?? []), ...(process.getuid() ? [] : ['--no-sandbox'])],
  });
  if (installed) return more(url);
  const agent = start(process.env.AGENT ?? program, ['run', '--state-dir', join(dir, 'state'), '--control', socket, '--backend', url, ...more]);
  createInterface({ input: agent.stderr }).on('line', line => agentLog.push(line));
  await until('the service', () => existsSync(socket));
  return agent;
}

export async function cli(args, { input = '', fails = false } = {}) {
  const child = spawn(program, ['--control', socket, ...args], { stdio: ['pipe', 'pipe', 'pipe'] });
  // A command that needs no input may be gone before it is offered any.
  child.stdin.on('error', () => {});
  child.stdin.end(input);
  let out = '';
  child.stdout.on('data', data => { out += data; });
  child.stderr.on('data', data => { out += data; });
  const code = await new Promise(done => child.on('close', done));
  assert((code !== 0) === fails, `${args.join(' ')} gave ${code}: ${out}`);
  return out;
}

export const status = async () => JSON.parse(await cli(['status', '--json']));

export async function until(what, test, seconds = 15) {
  const end = Date.now() + seconds * slow * 1000;
  while (Date.now() < end) {
    const value = await test();
    if (value) return value;
    await new Promise(done => setTimeout(done, 50));
  }
  throw new Error(`${what} did not happen`);
}

export const ask = async (what, body = '') => (await fetch(`${url}/test/${what}`, { method: 'POST', body })).text();
export const record = async () => JSON.parse(await ask('record'));
export const last = async type => (await record()).record.filter(m => m.type === type).at(-1);

export async function pair() {
  await cli(['pair', await ask('code')]);
  await until('online', async () => (await status()).connection === 'online');
}

/// The viewer's page, before it does anything.
export async function blank(size = { width: 1280, height: 720 }) {
  const page = await browser.newPage({ viewport: size });
  page.setDefaultTimeout(30000 * slow);
  page.on('pageerror', error => agentLog.push(`page: ${error}`));
  await page.goto(url);
  return page;
}

export async function open(options = {}, size) {
  const page = await blank(size);
  await page.evaluate(options => connect(options), { slow, ...options });
  return page;
}
export const heard = (page, field, value, seconds) => page.evaluate(([field, value, seconds]) =>
  viewer.until(m => m[field] === value, seconds), [field, value, seconds]);
export const tell = (page, channel, message) => page.evaluate(([c, m]) => viewer.send(c, m), [channel, message]);
export const type = (page, text) => page.evaluate(text => viewer.type(text), text);
export const sees = (page, rgb, options) => page.evaluate(([rgb, o]) => viewer.sees(rgb, o), [rgb, options]);

/// A viewer that is connected and whose window size the agent knows.
export async function joined(options, size = { width: 1280, height: 720 }) {
  const page = await open(options, size);
  await heard(page, 'type', 'hello');
  await page.evaluate(() => viewer.until(m => m.open === 'input'));
  await tell(page, 'control', { type: 'viewport', width: size.width, height: size.height });
  await sees(page, null, { width: size.width });
  return page;
}

/// The same with a shell that has a plain prompt and an empty screen.
export async function connected(options, size) {
  const page = await joined(options, size);
  await type(page, "PS1='$ '; clear\n");
  return page;
}
export const paint = (page, r, g, b) => type(page, `printf '\\e[48;2;${r};${g};${b}m\\e[2J\\e[H'\n`);
export const file = name => join(dir, name);
export const content = name => until(name, () => existsSync(file(name)) && readFileSync(file(name), 'utf8') || null);
export const free = seconds => until('the session ending', async () => !(await status()).session, seconds);

/// Ends the page's session and waits until the agent is free again.
export async function leave(page) {
  await page.evaluate(() => viewer.leave());
  await page.close();
  await free();
}

/// Runs the tests in order and ends the process. `then` is what follows when all went well.
export async function run(tests, always = [], then = () => console.log('ALL OK')) {
  let failed = 0;
  try {
    const times = Number(process.env.TIMES ?? 1);
    for (const [name, test] of Object.entries(tests).flatMap(one => Array(always.includes(one[0]) ? 1 : times).fill(one))) {
      if (only && !name.includes(only) && !always.includes(name)) continue;
      const from = agentLog.length;
      try {
        const began = Date.now();
        await test();
        console.log(`ok   ${name} (${((Date.now() - began) / 1000).toFixed(1)} s)`);
      } catch (error) {
        failed += 1;
        const said = installed ? execFileSync('journalctl', ['-u', 'unifi-remote-agent', '-n', '15', '--no-pager', '-o', 'cat'], { encoding: 'utf8' }).trim().split('\n') : agentLog.slice(from).slice(-15);
        console.log(`FAIL ${name}\n     ${error.message}\n     agent: ${said.join('\n            ')}`);
        for (const page of browser.contexts().flatMap(context => context.pages())) {
          if (process.env.SHOTS) await page.screenshot({ path: join(process.env.SHOTS, `${name.replaceAll(/\W/g, '-')}.png`) });
          const seen = await page.evaluate(() => [viewer.pc.connectionState, ...Object.values(viewer.channels).map(c => `${c.label} ${c.readyState}`), ...viewer.log.slice(-12).map(m => JSON.stringify(m).slice(0, 160))]).catch(String);
          console.log(`     page: ${[].concat(seen).join('\n           ')}`);
        }
        for (const context of browser.contexts()) await context.close();
        await cli(['open']).catch(() => {});
      }
    }
    const { faults } = await record();
    if (faults.length) { failed += 1; console.log(`FAIL what the agent sent: ${JSON.stringify(faults)}`); }
  } finally {
    await browser.close();
    for (const child of children) child.kill();
    if (process.env.LOG) writeFileSync(process.env.LOG, agentLog.join('\n'));
    rmSync(dir, { recursive: true, force: true });
  }
  if (!failed) then();
  process.exit(failed ? 1 : 0);
}
