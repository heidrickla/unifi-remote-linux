// Measures the connection over a simulated link, with each performance setting on and off.
// Needs a container of its own with tc and NET_ADMIN: the link is made on its loopback device.
// usage: node link.mjs <directory with the binaries> [rounds [first settings,second settings...]]
import { execFileSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { assert, begin, cli, connected, leave, pair, sleep, type } from './harness.mjs';

assert(existsSync('/.dockerenv'), 'only in a container');
const rounds = Number(process.argv[3] ?? 25);
const wanted = process.argv[4];
process.argv.length = 3;
// 20 ms each way, so 40 ms there and back; the buffer holds what the link carries in 60 ms.
const LINK = ['delay', '20ms', 'loss', '1%', 'rate', '5mbit', 'limit', '64'];
const tc = (...args) => execFileSync('tc', args, { encoding: 'utf8' });
/// Packets that the simulated link has dropped so far, by chance or for want of room.
const dropped = () => Number(tc('-s', 'qdisc', 'show', 'dev', 'lo').match(/dropped (\d+)/)?.[1] ?? 0);

await begin(['--helper', '/nonexistent', '--console-command', 'bash', '--norc', '--noprofile', '-i']);
await pair();

const at = (list, share) => [...list].sort((a, b) => a - b)[Math.min(list.length - 1, Math.floor(list.length * share))];
const show = list => `${at(list, 0.5).toFixed(0)} / ${at(list, 0.95).toFixed(0)}`;

async function measure(name, settings) {
  const switches = ['pacing', 'playout-delay', 'arrival-estimate'];
  await cli(['tune', ...switches.flatMap(name => [`--${name}`, settings.includes(name) ? 'on' : 'off'])]);
  const page = await connected();
  // The viewer looks for a marker colour in the corner, which every full screen of text changes.
  await page.evaluate(() => {
    viewer.swap = async (command, rgb) => {
      const began = performance.now();
      viewer.type(command);
      for (;;) {
        await viewer.frame();
        const seen = viewer.look(0.002, 0.004);
        if (seen && seen.rgb.every((c, i) => Math.abs(c - rgb[i]) < 40)) return performance.now() - began;
      }
    };
  });
  await type(page, `n=0; s() { n=$((1-n)); t=$(head -c 4000 /dev/urandom | base64 -w 127 | head -34); clear; if [ $1 = r ]; then printf '\\e[41m  \\e[0m'; else printf '\\e[44m  \\e[0m'; fi; printf '%s' "$t"; }\n`);
  await sleep(1500);
  const before = dropped();
  const screens = [];
  for (let i = 0; i < rounds; i++) {
    const [letter, rgb] = i % 2 ? ['b', [90, 156, 232]] : ['r', [224, 90, 90]];
    screens.push(await page.evaluate(([c, rgb]) => viewer.swap(c, rgb), [`s ${letter}\n`, rgb]));
    await sleep(400);
  }
  const after = dropped();
  await type(page, 'clear\n');
  await sleep(800);
  const keys = [];
  for (let i = 0; i < rounds * 2; i++) {
    keys.push((await page.evaluate(() => viewer.latency('KeyX'))).total);
    await sleep(150);
  }
  // Text without end for twenty seconds: what rate is found, and how much is lost on the way.
  await type(page, '\u0015while :; do head -c 30000 /dev/urandom | base64 -w 127; done\n');
  await sleep(2000);
  const start = await page.evaluate(() => viewer.stats());
  const startDropped = dropped();
  await sleep(20000);
  const end = await page.evaluate(() => viewer.stats());
  const endDropped = dropped();
  const rates = await page.evaluate(() => viewer.log.filter(m => m.type === 'videoTarget').map(m => m.bitrate));
  await page.evaluate(() => viewer.press('ControlLeft', 'KeyC'));
  await leave(page);
  console.log(`| ${name} | ${show(screens)} | ${show(keys)} | ${after - before} | ${((end.frames - start.frames) / 20).toFixed(1)} | ${((end.bytes - start.bytes) * 8 / 20e6).toFixed(2)} | ${endDropped - startDropped} | ${(end.jitter * 1000).toFixed(0)} | ${rates.map(r => (r / 1e6).toFixed(1)).slice(-6).join(' ')} |`);
}

console.log('| Settings | full screen, ms (median / 95%) | key, ms (median / 95%) | packets dropped in full screens | flood, frames/s | flood, Mb/s | packets dropped in flood | browser buffer, ms | last targets, Mb/s |');
console.log('|---|---|---|---|---|---|---|---|---|');
if (!wanted) await measure('no simulated link, all off', []);
tc('qdisc', 'add', 'dev', 'lo', 'root', 'netem', ...LINK);
const chosen = wanted?.split(',').map(name => [name, name.split('+').filter(part => part !== 'off')]);
for (const [name, settings] of chosen ?? [
  ['all off', []],
  ['pacing', ['pacing']],
  ['playout delay', ['playout-delay']],
  ['arrival estimate', ['arrival-estimate']],
  ['pacing and playout delay', ['pacing', 'playout-delay']],
  ['all three', ['pacing', 'playout-delay', 'arrival-estimate']],
  ['all off, again', []],
]) await measure(name, settings);
process.exit(0);
