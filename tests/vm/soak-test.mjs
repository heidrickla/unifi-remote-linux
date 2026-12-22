// One session that is only watched, for SOAK minutes: five minutes of a picture that changes sixty
// times a second, ten of one that is still, over and over. The relay goes away now and then. Prints
// what the service, the desktop helper and GNOME use, and fails when memory or open files grow.
import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { ask, assert, begin, cli, joined, leave, record, run, same, sees, sleep, status, until } from '../e2e/harness.mjs';
import { BAR, RED, target } from './desktop.mjs';
import { packages } from './packages.mjs';

const sh = command => execFileSync('sh', ['-c', command], { encoding: 'utf8' });
const minutes = Number(process.env.SOAK);

await begin(async address => {
  const drop = '/run/systemd/system/unifi-remote-agent.service.d';
  mkdirSync(drop, { recursive: true });
  writeFileSync(`${drop}/test.conf`, `[Service]\nExecStart=\nExecStart=/usr/bin/unifi-remote-agent run --backend ${address}\n`);
});

/// The oldest process whose program is this one.
function pid(program) {
  const found = sh(`pgrep -f '^${program}'`).trim().split('\n').map(Number);
  return Math.min(...found);
}

function uses(pid) {
  const read = name => readFileSync(`/proc/${pid}/${name}`, 'utf8');
  const about = read('status');
  return {
    memory: Number(about.match(/VmRSS:\s+(\d+)/)[1]) / 1024,
    files: readdirSync(`/proc/${pid}/fd`).length,
    threads: Number(about.match(/Threads:\s+(\d+)/)[1]),
    ticks: read('stat').split(') ')[1].split(' ').slice(11, 13).reduce((a, b) => a + Number(b), 0),
  };
}

await run({
  async 'a session that is watched all day'() {
    packages.install();
    writeFileSync('/tmp/answers', 'mode = view\n');
    await cli(['setup', '--answers', '/tmp/answers'], { input: `${await ask('code')}\n` });
    await until('online', async () => (await status()).connection === 'online', 30);
    await target.open();
    // The overview that GNOME begins with has to go, and a viewer that watches cannot type.
    await cli(['mode', 'full']);
    const page = await joined();
    await page.evaluate(() => viewer.press('Escape'));
    await sees(page, RED, BAR);
    await cli(['mode', 'view']);
    await sleep(5000);
    await sees(page, RED, BAR);
    const processes = {
      service: pid('/usr/bin/unifi-remote-agent run'),
      helper: pid('/usr/bin/unifi-remote-agent-desktop'),
      GNOME: Number(sh('pgrep -o -x -u ada gnome-shell')),
    };
    const all = () => Object.fromEntries(Object.entries(processes).map(([name, id]) => [name, uses(id)]));
    const rows = [];
    console.log('| Minute | Picture | Service: MB, files, threads, CPU | Helper: MB, files, threads, CPU | GNOME: MB, files, threads, CPU | Frames/s | Mb/s |');
    console.log('|---|---|---|---|---|---|---|');
    const began = Date.now();
    const passed = () => (Date.now() - began) / 60_000;
    for (let round = 0; passed() < minutes; round += 1) {
      const moving = round % 2 === 0;
      target.tell(`mode ${moving ? 'clock' : 'still'}`);
      // The first minute settles and does not count.
      await sleep(60_000);
      const [before, from, seen] = [all(), Date.now(), await page.evaluate(() => viewer.stats())];
      await sleep(Math.min(moving ? 4 : 9, Math.max(1, minutes - passed())) * 60_000);
      const [after, seconds, now] = [all(), (Date.now() - from) / 1000, await page.evaluate(() => viewer.stats())];
      const row = name => {
        const { memory, files, threads, ticks } = after[name];
        return `${memory.toFixed(1)}, ${files}, ${threads}, ${((ticks - before[name].ticks) / seconds).toFixed(1)}%`;
      };
      rows.push({ moving, ...after });
      const frames = ((now.frames - seen.frames) / seconds).toFixed(1);
      const bits = ((now.bytes - seen.bytes) * 8 / 1e6 / seconds).toFixed(2);
      console.log(`| ${passed().toFixed(0)} | ${moving ? 'changing' : 'still'} | ${row('service')} | ${row('helper')} | ${row('GNOME')} | ${frames} | ${bits} |`);
      await sees(page, RED, BAR);
      same(await page.evaluate(() => viewer.pc.connectionState), 'connected', 'connection');
      target.said.length = 0;
      if (round % 3 === 1) {
        await ask('drop', 'away');
        await sleep(20_000);
        await ask('back');
        await until('the relay again', async () => (await record()).online, 90);
        assert((await status()).session, 'the session ended with the relay');
        console.log('     the relay was away for 20 s; the session goes on');
      }
    }
    same(await page.evaluate(() => viewer.log.filter(m => m.type === 'hello').length), 1, 'sessions');
    const still = rows.filter(row => !row.moving);
    for (const name of ['service', 'helper']) {
      const [first, last] = [still[0][name], still.at(-1)[name]];
      console.log(`     ${name}: ${first.memory.toFixed(1)} MB and ${first.files} files at first, ${last.memory.toFixed(1)} MB and ${last.files} files at the end`);
      assert(last.files <= first.files + 2 && last.memory < first.memory * 1.2 + 5, `the ${name} grew`);
    }
    await leave(page);
  },
});
