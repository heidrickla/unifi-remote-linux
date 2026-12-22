// The invented UniFi site of crates/mock-console as a program of its own.
import { spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createInterface } from 'node:readline';
import { until } from './harness.mjs';

export class Site {
  answers = [];
  /// Who hears what comes back to somebody who asks for a screen, by request.
  viewers = new Map();

  constructor(program, folder) { Object.assign(this, { program, folder }); }

  async start() {
    this.child = spawn(this.program, [this.folder], { stdio: ['pipe', 'pipe', 'inherit'] });
    createInterface({ input: this.child.stdout }).on('line', line => {
      const heard = line.startsWith('{"message"') && JSON.parse(line);
      if (heard) this.viewers.get(heard.request)(heard.message); else this.answers.push(line);
    });
    await until('the invented servers', () => this.answers.length);
    this.answers = [];
  }

  /// Gives a command, which is answered with a line.
  tell(line) {
    this.last = (this.last ?? Promise.resolve()).catch(() => {}).then(async () => {
      this.child.stdin.write(`${line}\n`);
      await until('an answer', () => this.answers.length);
      return this.answers.shift();
    });
    return this.last;
  }

  /// Sends as somebody who asks for a screen. `heard` gets what comes back from then on.
  ask(peer, request, message, heard) {
    if (heard) this.viewers.set(request, heard);
    return this.tell(`viewer ${JSON.stringify({ peer, request, message, first: !!heard })}`);
  }

  servers() { return JSON.parse(readFileSync(`${this.folder}/servers.json`, 'utf8')); }
}
