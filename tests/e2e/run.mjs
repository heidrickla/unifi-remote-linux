// Drives the agent, with a shell as its console, against the stand-in backend with a real browser.
// usage: node run.mjs <directory with the binaries> [part of a test's name]
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import {
  agentLog, ask, assert, begin, cli, connected, content, dir, file, free, heard, last, leave, open, paint, record, run, same,
  sees, sleep, socket, status, tell, type, until,
} from './harness.mjs';

const agent = await begin(['--helper', '/nonexistent', '--console-command', 'bash', '--norc', '--noprofile', '-i']);

const tests = {
  async 'an unpaired agent says so, and a bad code is refused'() {
    same((await status()).connection, 'unpaired', 'connection');
    assert((await cli(['pair', 'short'], { fails: true })).includes('not a setup code'), 'words for a bad code');
    assert((await cli(['pair', 'unknown-setup-code'], { fails: true })).includes('expired'), 'words for a used code');
    assert((await cli(['pair', 'wrong-device-code'], { fails: true })).includes('another computer'), 'words for another computer');
  },
  async 'it pairs with a link and comes online'() {
    const code = await ask('code');
    await cli(['pair', `https://unifi.ui.com/s/remote-desktop?code=${code}`]);
    await until('online', async () => (await status()).connection === 'online');
    assert((await record()).record.some(m => m.accessKeyRequired === false), 'the password was not reported');
    same((await last('status')).state, 'ok', 'relay status');
    await cli(['pair', code], { fails: true });
  },
  async 'the picture is decoded and follows what is typed'() {
    const page = await connected();
    const hello = await heard(page, 'type', 'hello');
    same([hello.protocol, hello.operations, hello.ctrlAltDel], [1, ['view', 'control', 'clipboard', 'ctrlAltDel'], 'blockedByPolicy'], 'hello');
    same((await heard(page, 'type', 'videoTarget')).bitrate, 4_000_000, 'first target');
    await paint(page, 255, 0, 0);
    await sees(page, [255, 0, 0]);
    await paint(page, 0, 0, 255);
    await sees(page, [0, 0, 255]);
    await type(page, "printf '\\e[0m\\e[2J\\e[H'\n");
    await sees(page, [18, 22, 28]);
    await type(page, 'echo "Grüße 漢字 ┌─┬─┐ │█▓░" > ');
    for (const c of file('typed')) await type(page, c);
    await page.evaluate(() => viewer.press('Enter'));
    same(await content('typed'), 'Grüße 漢字 ┌─┬─┐ │█▓░\n', 'typed');
    await page.evaluate(() => { for (const k of ['KeyE', 'KeyC', 'KeyH', 'KeyO', 'Space', 'Digit4', 'Digit2', 'Space']) viewer.press(k); viewer.press('ShiftLeft', 'Period'); });
    await type(page, `${file('keys')}\n`);
    same(await content('keys'), '42\n', 'keys');
    if (process.env.SHOT) {
      await type(page, `clear; ls --color=always -la / | head -20; printf '\\e[1mbold\\e[0m \\e[4munderline\\e[0m \\e[7minverse\\e[0m 漢 ┌──┬──┐ │▒▓│ ╔══╗ ✓ → λ é\\n'; for i in $(seq 0 15); do printf "\\e[48;5;\${i}m  "; done; printf '\\e[0m\\n┌──────┬──────┐\\n│ left │ right│\\n├──────┼──────┤\\n└──────┴──────┘\\n'\n`);
      await sleep(1000);
      await page.screenshot({ path: process.env.SHOT });
    }
    same((await page.evaluate(() => viewer.stats())).mime, 'video/H264', 'codec');
    await leave(page);
  },
  async 'the terminal follows the window'() {
    const page = await connected();
    await tell(page, 'control', { type: 'viewport', width: 1920, height: 1080 });
    await sees(page, null, { width: 1920 });
    await type(page, `stty size > ${file('size')}\n`);
    same(await content('size'), '45 160\n', 'size');
    await tell(page, 'control', { type: 'viewport', width: 801, height: 601 });
    same((await sees(page, null, { width: 800 })).height, 600, 'height');
    await leave(page);
  },
  async 'the shortcut for the next monitor does nothing here'() {
    const page = await connected();
    // A program that takes every key as it comes would get Escape and Ctrl+D.
    await type(page, `cat -v > ${file('still')}\n`);
    await sleep(500);
    await page.evaluate(() => { viewer.press('ControlLeft', 'AltLeft', 'ShiftLeft', 'KeyD'); });
    await type(page, 'here\n');
    same(await content('still'), 'here\n', 'what the program got');
    await page.evaluate(() => viewer.press('ControlLeft', 'KeyD'));
    await leave(page);
  },
  async 'text is pasted and copied'() {
    const page = await connected();
    const text = `echo pasted > ${file('pasted')}`;
    await tell(page, 'clipboard', { type: 'clipboardText', id: 1, part: 0, last: false, text: text.slice(0, 9) });
    await tell(page, 'clipboard', { type: 'clipboardText', id: 1, part: 1, last: true, text: text.slice(9) });
    same((await heard(page, 'type', 'clipboardResult')).outcome, 'sent', 'outcome');
    await page.evaluate(() => { viewer.press('ControlLeft', 'ShiftLeft', 'KeyV'); viewer.press('Enter'); });
    same(await content('pasted'), 'pasted\n', 'pasted');
    await type(page, `printf '\\e]52;c;%s\\a' "$(printf 'copied text' | base64)"\n`);
    same((await heard(page, 'type', 'clipboardText')).text, 'copied text', 'copied');
    await leave(page);
  },
  async 'operations that were not granted do nothing'() {
    const page = await connected({ ops: ['view', 'control'] });
    await tell(page, 'control', { type: 'ctrlAltDel' });
    same((await heard(page, 'type', 'ctrlAltDelResult')).outcome, 'notAllowed', 'Ctrl+Alt+Del');
    await tell(page, 'clipboard', { type: 'clipboardText', id: 1, part: 0, last: true, text: 'x' });
    same((await heard(page, 'type', 'clipboardResult')).outcome, 'notAllowed', 'clipboard');
    await leave(page);
    const watcher = await open({ ops: ['view'] });
    await heard(watcher, 'type', 'hello');
    await watcher.evaluate(() => viewer.until(m => m.open === 'input'));
    await type(watcher, `echo no > ${file('forbidden')}\n`);
    await sleep(500);
    assert(!existsSync(file('forbidden')), 'a watcher typed');
    await leave(watcher);
  },
  async 'Ctrl+Alt+Del is unavailable on the console, and quality is followed'() {
    const page = await connected();
    await tell(page, 'control', { type: 'ctrlAltDel' });
    same((await heard(page, 'type', 'ctrlAltDelResult')).outcome, 'unavailable', 'Ctrl+Alt+Del');
    await tell(page, 'control', { type: 'quality', maxBitrate: 900000, maxFrameRate: 60 });
    const target = await page.evaluate(() => viewer.until(m => m.type === 'videoTarget' && m.bitrate <= 900000));
    same([target.bitrate, target.frameRate], [900000, 10], 'target');
    await tell(page, 'control', { type: 'quality', maxBitrate: 1, maxFrameRate: 60 });
    await tell(page, 'control', { type: 'from the future' });
    await paint(page, 0, 255, 0);
    await sees(page, [0, 255, 0]);
    await leave(page);
  },
  async 'the offer works without its format line, as the vendor sends it'() {
    await cli(['tune', '--format-line', 'off']);
    const page = await connected();
    assert(!(await page.evaluate(() => viewer.offer)).includes('a=fmtp:96'), 'the line is there');
    await paint(page, 0, 255, 255);
    await sees(page, [0, 255, 255]);
    await leave(page);
    await cli(['tune', '--format-line', 'on']);
  },
  async 'a second viewer is told the computer is busy'() {
    const page = await connected();
    const session = (await status()).session;
    same([session.viewer, session.address, session.source], ['Test Viewer', '192.0.2.7', 'console'], 'session');
    const second = await open();
    same((await heard(second, 'type', 'declined')).reason, 'busy', 'reason');
    await second.close();
    await paint(page, 255, 0, 255);
    await sees(page, [255, 0, 255]);
    await leave(page);
    await leave(await connected());
  },
  async 'the viewer ends it on the control channel'() {
    const page = await connected();
    await type(page, `trap 'echo gone > ${file('hangup')}' HUP EXIT\n`);
    await sleep(300);
    await tell(page, 'control', { type: 'end' });
    await free();
    same(await content('hangup'), 'gone\n', 'the shell was not hung up');
    await page.close();
  },
  async 'the shell ending ends it'() {
    const page = await connected();
    await type(page, 'exit\n');
    same((await heard(page, 'type', 'sessionEnded')).reason, 'localStop', 'to the viewer');
    same((await heard(page, 'type', 'ended')).reason, 'localStop', 'to the relay');
    await page.close();
  },
  async 'a page that just closes ends it'() {
    const page = await connected();
    await page.close();
    await free(40);
  },
  async 'stop ends it and keeps viewers out for a while'() {
    const page = await connected();
    await cli(['stop']);
    const ended = await heard(page, 'type', 'sessionEnded');
    same([ended.reason, ended.blockedSeconds], ['localStop', 300], 'to the viewer');
    same((await heard(page, 'type', 'ended')).reason, 'localStop', 'to the relay');
    await page.close();
    const turned = await open();
    const declined = await heard(turned, 'type', 'declined');
    assert(declined.reason === 'blocked' && declined.retryAfter > 280 && declined.retryAfter <= 300, JSON.stringify(declined));
    await turned.close();
    await cli(['open']);
    await leave(await connected());
  },
  async 'close keeps viewers out until open'() {
    const page = await connected();
    await cli(['close']);
    same((await heard(page, 'type', 'sessionEnded')).reason, 'localClose', 'to the viewer');
    await page.close();
    const turned = await open();
    same((await heard(turned, 'type', 'declined')).reason, 'notReady', 'reason');
    await turned.close();
    await until('the relay knowing', async () => (await last('status')).detail === 'closedLocally', 15);
    await cli(['open']);
    await until('the relay knowing', async () => (await last('status')).state === 'ok', 15);
    await leave(await connected());
  },
  async 'a lost relay ends it and the agent comes back'() {
    await cli(['tune', '--relay-grace', '0']);
    const page = await connected();
    await ask('drop');
    same((await heard(page, 'type', 'sessionEnded')).reason, 'relayLost', 'to the viewer');
    await page.close();
    await until('online again', async () => (await record()).online);
    await leave(await connected());
  },
  async 'a session outlives a short loss of the relay'() {
    await cli(['tune', '--relay-grace', '4']);
    const page = await connected();
    await ask('drop', 'away');
    await until('offline', async () => (await status()).connection !== 'online');
    await paint(page, 0, 255, 0);
    await sees(page, [0, 255, 0]);
    await ask('back');
    await until('online again', async () => (await record()).online, 30);
    await sleep(5000);
    await paint(page, 255, 0, 0);
    await sees(page, [255, 0, 0]);
    await ask('drop', 'away');
    const from = Date.now();
    same((await heard(page, 'type', 'sessionEnded')).reason, 'relayLost', 'to the viewer');
    const after = (Date.now() - from) / 1000;
    assert(after > 3 && after < 7, `ended after ${after} s`);
    await page.close();
    await ask('back');
    await until('online again', async () => (await record()).online, 30);
    await cli(['tune', '--relay-grace', '120']);
  },
  async 'a still screen keeps sending small frames, and the next change is seen'() {
    const page = await connected();
    await paint(page, 255, 0, 0);
    await sees(page, [255, 0, 0]);
    await sleep(2000);
    const before = await page.evaluate(() => viewer.stats());
    await sleep(15_000);
    const after = await page.evaluate(() => viewer.stats());
    const [frames, bytes] = [after.frames - before.frames, after.bytes - before.bytes];
    assert(frames >= 60 && frames <= 80 && bytes < 60_000, `${frames} frames, ${bytes} bytes in 15 s`);
    await paint(page, 0, 0, 255);
    await sees(page, [0, 0, 255]);
    await leave(page);
  },
  async 'the most video to send counts at once'() {
    const page = await connected();
    await heard(page, 'type', 'videoTarget');
    await cli(['max-bitrate', '1.5']);
    await heard(page, 'bitrate', 1_500_000);
    await leave(page);
    const next = await connected();
    same((await heard(next, 'type', 'videoTarget')).bitrate, 1_500_000, 'the next one');
    await cli(['max-bitrate', 'none']);
    await next.evaluate(() => viewer.until(m => m.bitrate > 1_500_000));
    await leave(next);
  },
  async 'a malformed request is answered and noise is ignored'() {
    await ask('send', JSON.stringify({ type: 'request', session: 'ses_bad', ops: [], viewer: { id: 'x' } }));
    await ask('send', JSON.stringify({ type: 'news' }));
    await ask('send', '{"type":"request","type":"bye"}');
    const declined = await until('an answer', async () => { const d = await last('declined'); return d?.session === 'ses_bad' && d; });
    same(declined.reason, 'notReady', 'reason');
    assert((await record()).online, 'still online');
  },
  async 'the connection password lets in only who knows it'() {
    const key = (await cli(['password', 'generate'])).match(/([0-9A-Z]{4}-){6}[0-9A-Z]{4}/)[0];
    assert((await record()).record.at(-1).accessKeyRequired === true, 'reported');
    const page = await connected({ key });
    assert((await page.evaluate(() => viewer.until(m => 'offerProof' in m))).offerProof, "the agent's own proof");
    await leave(page);
    for (const wrong of ['0000-0000-0000-0000-0000-0000-0000', undefined]) {
      const refused = await open({ key: wrong });
      same((await heard(refused, 'type', 'ended')).reason, 'accessKeyRefused', `key ${wrong}`);
      assert(!(await refused.evaluate(() => viewer.log.some(m => m.connection === 'connected' || m.type === 'hello'))), 'it got in');
      await refused.close();
      await free();
    }
    const typed = (await cli(['password', 'set'], { input: 'Correct horse 1 battery!\n' })).match(/([0-9A-Z]{4}-){6}[0-9A-Z]{4}/)[0];
    await leave(await connected({ password: 'Correct horse 1 battery!' }));
    await leave(await connected({ key: typed }));
    await cli(['password', 'set'], { input: 'short\n', fails: true });
    await cli(['password', 'remove']);
    await leave(await connected());
    assert(!agentLog.some(line => line.includes(key) || line.includes(typed) || line.includes('Correct horse')), 'a password in the log');
  },
  async 'being removed in Site Manager forgets the pairing'() {
    const page = await connected();
    await ask('send', JSON.stringify({ type: 'disconnect', reason: 'removed' }));
    same((await heard(page, 'type', 'sessionEnded')).reason, 'revoked', 'to the viewer');
    await page.close();
    await until('unpaired', async () => (await status()).connection === 'unpaired');
    assert(!existsSync(join(dir, 'state', 'pairing.json')), 'the credential is still there');
  },
  async 'setup asks for the password Site Manager wants'() {
    const code = await ask('code', 'required');
    const tried = await cli(['setup'], { input: `${code}\n3\n\nn\nn\n` });
    assert(tried.includes('Nothing was changed') && (await status()).connection === 'unpaired', tried);
    const out = await cli(['setup'], { input: `${code}\n3\n1\nn\ny\n2\nMy own 1st password!\n` });
    assert(out.includes('Site Manager asked for a connection password'), out);
    await until('online', async () => (await status()).connection === 'online');
    const now = await status();
    same([now.password, now.source], [true, 'console'], 'settings');
    await leave(await connected({ password: 'My own 1st password!' }));
    const answers = file('answers');
    writeFileSync(answers, '# from a test\nshow = auto\npassword = own\npair-again = yes\n');
    const secrets = `${await ask('code', 'required')}\nAnother good 2nd one?\n`;
    const plan = await cli(['setup', '--answers', answers, '--dry-run'], { input: secrets });
    assert(plan.includes('Forget the pairing') && (await status()).source === 'console', plan);
    await cli(['setup', '--answers', answers], { input: secrets });
    await until('online', async () => (await status()).connection === 'online');
    same((await status()).source, 'auto', 'source');
    await leave(await connected({ password: 'Another good 2nd one?' }));
    writeFileSync(answers, 'code = in-the-wrong-place\n');
    const refused = await cli(['setup', '--answers', answers], { fails: true });
    assert(refused.includes('standard input') && !refused.includes('wrong-place'), refused);
    await cli(['password', 'remove']);
    await cli(['source', 'auto']);
  },
  async 'latency and load'() {
    const page = await connected();
    await sleep(1500);
    const rounds = [];
    for (let i = 0; i < 40; i++) {
      rounds.push(await page.evaluate(() => viewer.latency('KeyX')));
      await sleep(120);
    }
    const middle = name => rounds.map(r => r[name]).sort((a, b) => a - b);
    const show = list => `median ${list[20].toFixed(1)} ms, 95% ${list[37].toFixed(1)} ms`;
    console.log(`    key to frame received: ${show(middle('received'))}`);
    console.log(`    key to frame shown:    ${show(middle('total'))}`);
    const ticks = () => readFileSync(`/proc/${agent.pid}/stat`, 'utf8').split(') ')[1].split(' ').slice(11, 13).reduce((a, b) => a + Number(b), 0);
    const load = async seconds => { const before = ticks(); await sleep(seconds * 1000); return (ticks() - before) / seconds; };
    console.log(`    CPU, still screen:     ${(await load(5)).toFixed(1)}% of a core`);
    // The keys of the first part are still on the line: Ctrl+U takes them away.
    await type(page, '\u0015clear; while :; do date +%N; sleep 0.03; done\n');
    await sleep(500);
    const calm = await page.evaluate(() => viewer.stats());
    console.log(`    CPU, line every 30 ms: ${(await load(5)).toFixed(1)}% of a core`);
    const lines = await page.evaluate(() => viewer.stats());
    console.log(`    lines: ${((lines.frames - calm.frames) / 5).toFixed(1)} frames/s, ${((lines.bytes - calm.bytes) * 8 / 5e6).toFixed(2)} Mb/s`);
    assert(lines.frames - calm.frames > 50, 'the lines did not run');
    await page.evaluate(() => viewer.press('ControlLeft', 'KeyC'));
    await type(page, 'while :; do head -c 30000 /dev/urandom | base64 -w 120; done\n');
    await sleep(1000);
    const before = await page.evaluate(() => viewer.stats());
    console.log(`    CPU, flood of text:    ${(await load(5)).toFixed(1)}% of a core`);
    const after = await page.evaluate(() => viewer.stats());
    console.log(`    flood: ${((after.frames - before.frames) / 5).toFixed(1)} frames/s, ${((after.bytes - before.bytes) * 8 / 5e6).toFixed(2)} Mb/s`);
    await page.evaluate(() => viewer.press('ControlLeft', 'KeyC'));
    const memory = readFileSync(`/proc/${agent.pid}/status`, 'utf8').match(/VmRSS:\s+(\d+)/)[1];
    console.log(`    memory: ${(memory / 1024).toFixed(0)} MB`);
    await leave(page);
  },
  async 'the service stopping ends it'() {
    const page = await connected();
    agent.kill('SIGTERM');
    same((await heard(page, 'type', 'sessionEnded')).reason, 'serviceStopping', 'to the viewer');
    same(await agent.gone, 0, 'exit code');
    assert(!existsSync(socket), 'the socket is still there');
    await page.close();
  },
};

await run(tests, ['it pairs with a link and comes online']);
