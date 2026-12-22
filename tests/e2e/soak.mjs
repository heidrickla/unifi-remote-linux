// One long session at the console: five minutes of a line every 30 ms, five of a still screen, over
// and over. Prints what the service uses and fails when its memory or open files grow.
// usage: MINUTES=120 node soak.mjs <directory with the binaries>
import { readFileSync, readdirSync } from 'node:fs';
import { assert, begin, connected, leave, pair, run, same, sleep, type } from './harness.mjs';

const agent = await begin(['--console-command', '/bin/bash', '--norc', '--noprofile']);

function uses() {
  const read = name => readFileSync(`/proc/${agent.pid}/${name}`, 'utf8');
  return {
    memory: Number(read('status').match(/VmRSS:\s+(\d+)/)[1]) / 1024,
    files: readdirSync(`/proc/${agent.pid}/fd`).length,
    ticks: read('stat').split(') ')[1].split(' ').slice(11, 13).reduce((a, b) => a + Number(b), 0),
  };
}

await run({
  async 'a long session at the console'() {
    await pair();
    const page = await connected();
    const began = Date.now();
    const still = [];
    console.log('| Minute | Screen | MB | Files | CPU | Frames/s |');
    console.log('|---|---|---|---|---|---|');
    for (let round = 0; Date.now() - began < Number(process.env.MINUTES) * 60_000; round += 1) {
      const moving = round % 2 === 0;
      // Without the trap bash goes on after about one Ctrl+C in ten, when `date` or `sleep` just ended.
      if (moving) await type(page, `bash -c 'trap exit INT; while :; do date +%N; sleep 0.03; done'\n`);
      else await page.evaluate(() => viewer.press('ControlLeft', 'KeyC'));
      const [before, from, seen] = [uses(), Date.now(), await page.evaluate(() => viewer.stats())];
      await sleep(300_000);
      const [after, seconds, now] = [uses(), (Date.now() - from) / 1000, await page.evaluate(() => viewer.stats())];
      const frames = (now.frames - seen.frames) / seconds;
      console.log(`| ${((Date.now() - began) / 60_000).toFixed(0)} | ${moving ? 'lines' : 'still'} | ${after.memory.toFixed(1)} | ${after.files} | ${((after.ticks - before.ticks) / seconds).toFixed(1)}% | ${frames.toFixed(1)} |`);
      same(await page.evaluate(() => viewer.pc.connectionState), 'connected', 'connection');
      assert(!moving || frames > 10, 'the picture stood still');
      assert(moving || (frames > 4 && frames < 6), 'a still screen goes out five times a second');
      if (!moving) still.push(after);
    }
    const [first, last] = [still[0], still.at(-1)];
    assert(last.files <= first.files + 2 && last.memory < first.memory * 1.2 + 5, 'it grew');
    await leave(page);
  },
});
