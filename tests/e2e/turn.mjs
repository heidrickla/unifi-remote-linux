// Two computers that reach each other through a TURN server only, one that refuses private addresses
// as public ones do: over UDP, and where the network lets only TCP out, on port 443 with and without
// TLS. And what a break in the network does to an open session.
// usage: turn.sh <directory with the binaries> [part of a test's name]
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { agentLog, assert, begin, connected, heard, leave, open, pair, paint, run, same, sees, sleep, status, until } from './harness.mjs';

/// Runs these firewall rules here or in the server's network.
const nft = (rules, where) => execFileSync(...(where ? ['ip', ['netns', 'exec', where, 'nft', '-f', '-']] : ['nft', ['-f', '-']]), { input: rules });
const table = (name, ...chains) => [`table inet ${name}`, `delete table inet ${name}`, `table inet ${name} {`, ...chains, '}'].join('\n');
/// What each group may not send: nothing directly to the other one, no UDP at all, or no UDP because
/// the network is gone. A firewall on the way swallows packets silently, and a packet that is dropped
/// where it is sent would be an error instead. So it is marked there and dropped where it arrives.
function firewall({ relayOnly = [], tcpOnly = [], cut = [] }) {
  const swallow = 'ip dscp set cs1 counter';
  const swallow6 = 'ip6 dscp set cs1 counter';
  const rules = [
    ...relayOnly.flatMap(group => [`meta skgid ${group} udp dport != 53 ip daddr != 203.0.113.1 ${swallow}`, `meta skgid ${group} udp dport != 53 ip6 daddr != 2001:db8::1 ${swallow6}`]),
    ...[...tcpOnly, ...cut].flatMap(group => [`meta skgid ${group} meta nfproto ipv4 meta l4proto udp ${swallow}`, `meta skgid ${group} meta nfproto ipv6 meta l4proto udp ${swallow6}`]),
    ...tcpOnly.map(group => `meta skgid ${group} oifname != "lo" tcp dport != 443 counter drop`),
  ];
  const arriving = ['chain in {', 'type filter hook input priority 0;', 'ip dscp cs1 drop', 'ip6 dscp cs1 drop', '}'];
  nft(table('test', 'chain out {', 'type route hook output priority 0;', ...rules, '}', ...arriving));
  nft(table('test', ...arriving), 'relay');
}
const [BROWSER, AGENT] = [7001, 7002];
const server = (...urls) => ({ iceServers: [{ urls, username: 'test', credential: 'test' }] });
// Chrome does not look in /etc/hosts for a server it reaches over UDP. The name has an IPv6 address too.
const UDP = server('turn:turn.test:443', 'turn:203.0.113.1:443');
const TCP = server('turn:turn.test:443?transport=tcp');
const TLS = server('turns:turn.test:443?transport=tcp');

await begin(['--trust', '/tmp/turn/ca.pem', '--console-command', '/bin/bash', '--norc', '--noprofile']);

const relayLog = () => readFileSync('/tmp/turn/log', 'utf8');
const refused = () => relayLog().split('error 403').length - 1;

/// What the service has written since then that is a warning or worse.
const troubles = from => agentLog.slice(from).filter(line => /^<[0-4]>/.test(line));

/// The longest time between two pictures in these seconds. Site Manager's page takes a few seconds
/// without one for a lost connection.
const longestGap = (page, seconds) => page.evaluate(async seconds => {
  const end = performance.now() + seconds * 1000;
  let [longest, last] = [0, performance.now()];
  while (last < end) {
    await Promise.race([viewer.frame(), new Promise(done => setTimeout(done, end - last + 1))]);
    longest = Math.max(longest, performance.now() - last);
    last = performance.now();
  }
  return longest;
}, seconds);

async function works(rtc, route) {
  const from = Date.now();
  const before = [refused(), agentLog.length];
  const page = await connected({ rtc });
  await paint(page, 255, 0, 0);
  await sees(page, [255, 0, 0]);
  await paint(page, 0, 0, 255);
  await sees(page, [0, 0, 255]);
  const used = await page.evaluate(() => viewer.route());
  console.log(`     ${JSON.stringify(used)}, two pictures after ${Date.now() - from} ms`);
  same([used.candidateType, used.relayProtocol], route, 'route');
  const gap = await longestGap(page, 60);
  console.log(`     a still screen for 60 s: at most ${Math.round(gap)} ms between pictures`);
  assert(gap < 2000, `${gap} ms without a picture`);
  await paint(page, 0, 255, 0);
  await sees(page, [0, 255, 0], { seconds: 2 });
  // Refusals are normal and nothing a person has to know about.
  assert(refused() > before[0], 'the server refused nothing, so this shows nothing');
  same(troubles(before[1]), [], 'the journal');
  await leave(page);
}

const tests = {
  async 'it pairs'() { await pair(); },
  async 'without a server a network that blocks UDP stops it, which shows that the firewall works'() {
    firewall({ tcpOnly: [BROWSER] });
    const page = await open();
    same((await heard(page, 'type', 'ended', 45)).reason, 'agentError', 'reason');
    await page.close();
  },
  async 'TURN over UDP, with nothing direct'() {
    firewall({ relayOnly: [BROWSER, AGENT] });
    await works(UDP, ['relay', 'udp']);
  },
  async 'TURN over TCP on port 443, with UDP blocked for the viewer'() {
    firewall({ tcpOnly: [BROWSER] });
    await works(TCP, ['relay', 'tcp']);
  },
  async 'TURN over TLS on port 443, with UDP blocked for the viewer'() {
    firewall({ tcpOnly: [BROWSER] });
    await works(TLS, ['relay', 'tls']);
  },
  async 'TURN over TCP on port 443, with UDP blocked for both'() {
    firewall({ tcpOnly: [BROWSER, AGENT] });
    await works(TCP, ['relay', 'tcp']);
  },
  async 'TURN over TLS on port 443, with UDP blocked for both'() {
    firewall({ tcpOnly: [BROWSER, AGENT] });
    await works(TLS, ['relay', 'tls']);
  },
  async 'a relayed session goes on after packets could not even be sent'() {
    firewall({ relayOnly: [BROWSER, AGENT] });
    // Only one address of this computer reaches the server, so there is no other way to go on.
    const others = ['172.16.0.0/12', '100.64.0.0/10'].map(range => `ip saddr ${range} meta l4proto udp drop`);
    nft(table('others', 'chain in {', 'type filter hook input priority 0;', ...others, 'ip6 saddr fd00:77::2 meta l4proto udp drop', '}'), 'relay');
    for (const seconds of [2, 10]) {
      const page = await connected({ rtc: UDP });
      await paint(page, 255, 0, 0);
      await sees(page, [255, 0, 0]);
      execFileSync('ip', ['route', 'add', 'unreachable', '203.0.113.1/32']);
      await sleep(seconds * 1000);
      execFileSync('ip', ['route', 'del', 'unreachable', '203.0.113.1/32']);
      const from = Date.now();
      await paint(page, 0, 0, 255);
      await sees(page, [0, 0, 255]);
      console.log(`     ${seconds} s: the picture is back after ${Date.now() - from} ms`);
      await leave(page);
    }
    nft('delete table inet others', 'relay');
  },
  async 'a server that cannot be reached is one line in the journal, and no loss where a direct way exists'() {
    firewall({});
    const from = agentLog.length;
    const page = await connected({ rtc: server('turn:203.0.113.9:443', 'turn:203.0.113.9:443?transport=tcp') });
    await paint(page, 255, 0, 0);
    await sees(page, [255, 0, 0]);
    await until('the line', () => troubles(from).length, 60);
    same(troubles(from), ['<4>no relay server can be reached, so only a direct connection can work'], 'the journal');
    await leave(page);
  },
  async 'a break in the network'() {
    firewall({});
    for (const seconds of [5, 10, 20, 60]) {
      const page = await connected();
      await paint(page, 255, 0, 0);
      await sees(page, [255, 0, 0]);
      firewall({ cut: [BROWSER, AGENT] });
      await sleep(seconds * 1000);
      const cut = [await page.evaluate(() => viewer.pc.connectionState), Boolean((await status()).session)];
      firewall({});
      const from = Date.now();
      let after = 'the session is over';
      if (cut[1]) {
        await paint(page, 0, 0, 255);
        after = await sees(page, [0, 0, 255], { seconds: 30 }).then(() => `the picture is back after ${Date.now() - from} ms`, () => `no picture, ${JSON.stringify([...cut])}`);
      }
      console.log(`     ${seconds} s: the browser says ${cut[0]}; ${after}`);
      if (seconds <= 10) assert(after.includes('back'), after);
      if ((await status()).session) await leave(page); else await page.close();
    }
  },
};
await run(tests, ['it pairs']);
