// Both control sockets as docs/control.md describes them, with an invented computer behind them that
// does what it is told. `refuse` makes the next request of a kind fail.
import { createServer } from 'node:net';
import { createInterface } from 'node:readline';
import { rmSync } from 'node:fs';

const now = () => Math.floor(Date.now() / 1000);
export const unpaired = () => ({
  version: '0.1.0', connection: 'unpaired', password: false, source: 'auto', monitor: 'primary', viewOnly: false, maxBitrate: null, closed: false,
  performance: { codec: 'auto', formatLine: true, pacing: false, playoutDelay: false, arrivalEstimate: false, relayGrace: 120 },
});
export const paired = () => ({ ...unpaired(), connection: 'online', deviceId: '02:00:5e:10:20:30' });
export const watching = () => ({ viewer: 'Ada', address: '192.0.2.7', source: 'desktop', since: now() - 420 });

const inspection = {
  subject: 'Acme Inspection', site: 'Main Office', not_before: '2026-01-01', not_after: '2028-01-01', sha256: 'ab'.repeat(32), installed: false,
  meaning: 'Whoever holds this certificate can read the encrypted web traffic of this computer.', limits: 'Programs with their own list of certificates do not follow it.',
};
export const organization = () => ({
  site: 'std-org-0001', name: 'Acme', kind: 'organization', current: true, person: 'Ada Example', ended: null, trouble: null, services: ['split_vpn'],
  vpns: [{ id: 'v1', name: 'Main Office', place: 'Berlin', usable: true }, { id: 'v2', name: 'Warehouse', place: 'Hamburg', usable: false }],
  resources: [{ title: 'Wiki', name: 'wiki.acme.example' }],
  wifi: [{ name: 'Acme Office', connected: false, chosen: false }],
  wired: { offered: true, chosen: false, ports: [{ name: 'enp1s0', signedIn: false, inUse: true, problem: null }] },
  drives: [{ id: 'd1', share: 'Documents', site_name: 'Main Office', chosen: false, target: null, problem: null, unavailable: null },
    { id: 'd2', share: 'Pictures', site_name: 'Main Office', chosen: true, target: '/run/user/1000/gvfs/pictures', problem: null, unavailable: null }],
  certificates: [inspection], cloud: { up: true, problem: null },
});
export const account = (...sites) => ({
  computer: false, locked: false, unreadable: 0, desktop: true, notices: [], waiting: null, vpn: { phase: 'off', mine: false }, sites,
  screenSharing: { on: false, silence: 'allow', silenceFixed: false },
});

class Socket {
  asked = [];
  watchers = new Set();
  refusals = {};
  constructor(path, status) { this.path = path; this.status = status; }
  async open() {
    rmSync(this.path, { force: true });
    this.server = createServer(stream => {
      stream.on('error', () => {}).on('close', () => this.watchers.delete(stream));
      const answer = more => stream.write(`${JSON.stringify(more)}\n`);
      createInterface({ input: stream }).on('line', async line => {
        const request = JSON.parse(line);
        if (request.command === 'watch') { this.watchers.add(stream); return answer({ ok: true, status: this.status }); }
        if (request.command === 'status') return answer({ ok: true, status: this.status });
        if (request.command === 'refresh') return answer({ ok: true });
        this.asked.push(request);
        const refusal = this.refusals[request.command];
        delete this.refusals[request.command];
        if (refusal) return answer({ ok: false, ...refusal });
        const done = this.carryOut(request) ?? {};
        answer(done.error ? { ok: false, ...done } : { ok: true, ...done });
        this.tell();
      });
    });
    await new Promise(done => this.server.listen(this.path, done));
  }
  close() {
    this.server.close();
    for (const stream of this.watchers) stream.destroy();
    rmSync(this.path, { force: true });
  }
  /// The status to everyone who watches, after a change made here or by a request.
  tell(status = this.status) {
    this.status = status;
    for (const stream of this.watchers) stream.write(`${JSON.stringify({ ok: true, status })}\n`);
  }
  refuse(command, error, message, more = {}) { this.refusals[command] = { error, message, ...more }; }
}

export class Remote extends Socket {
  key = 'ABCD-EFGH-JKLM-NPQR-STUV-WXYZ-2345';
  carryOut({ command, ...more }) {
    const status = this.status;
    switch (command) {
      case 'pair': Object.assign(status, { connection: 'online', deviceId: paired().deviceId }); break;
      case 'unpair': this.status = unpaired(); break;
      case 'passwordSet': case 'passwordGenerate': status.password = true; return { accessKey: this.key };
      case 'passwordRemove': status.password = false; break;
      case 'source': status.source = more.source; break;
      case 'monitor': status.monitor = more.monitor; break;
      case 'viewOnly': status.viewOnly = more.on; break;
      case 'maxBitrate': status.maxBitrate = more.bits ?? null; break;
      case 'stop': delete status.session; status.stoppedUntil = now() + 300; break;
      case 'close': delete status.session; status.closed = true; break;
      case 'open': status.closed = false; delete status.stoppedUntil; break;
    }
  }
}

export class SignIns extends Socket {
  carryOut({ command, ...more }) {
    const own = this.status.accounts[0];
    const site = own.sites[0];
    const drive = site?.drives.find(one => one.id === more.drive);
    const next = step => { own.waiting = step.step === 'done' ? null : step; return { next: step }; };
    const signedIn = () => { own.sites = [organization()]; return next({ step: 'done', site: 'std-org-0001' }); };
    switch (command) {
      case 'login': return more.link ? next({ step: 'code' }) : more.site ? signedIn() : next({ step: 'password', organization: 'Acme' });
      case 'answer': return more.code ? next({ step: 'browser', url: 'https://sign-in.acme.example/start' }) : signedIn();
      case 'return': return signedIn();
      case 'cancelLogin': own.waiting = null; break;
      case 'logout': own.sites = []; return { signedOut: 'everywhere' };
      case 'vpnConnect': own.vpn = { phase: 'connected', mine: true, site: more.site, vpn: more.vpn, split: more.split ?? false, all_traffic: true, name: 'Main Office' }; break;
      case 'vpnDisconnect': own.vpn = { phase: 'off', mine: false }; break;
      case 'wifiJoin':
        if (!more.interrupt) return { error: 'inUse', message: 'This computer is connected to Home on wlp2s0.', interface: 'wlp2s0', connection: 'Home' };
        Object.assign(site.wifi[0], { connected: true, chosen: true }); return { joined: more.name };
      case 'wifiLeave': Object.assign(site.wifi[0], { connected: false, chosen: false }); break;
      case 'wiredOn':
        site.wired.chosen = true;
        if (more.interrupt) Object.assign(site.wired.ports[0], { inUse: false, signedIn: true });
        return { ports: site.wired.ports };
      case 'wiredOff': site.wired = organization().wired; break;
      case 'driveMount': Object.assign(drive, { chosen: true, target: '/run/user/1000/gvfs/documents' }); break;
      case 'driveUnmount': Object.assign(drive, { chosen: false, target: null }); break;
      case 'certificateInstall': site.certificates[0].installed = true; break;
      case 'certificateRemove': site.certificates[0].installed = false; break;
      case 'screenSharing': Object.assign(own.screenSharing, more); if (!own.screenSharing.on) delete own.screenSharing.session; return { screenSharing: own.screenSharing };
      case 'screenSharingStop': delete own.screenSharing.session; break;
      case 'screenSharingControl': own.screenSharing.session.control = false; break;
    }
  }
}
