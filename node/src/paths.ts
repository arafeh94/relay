// Data dir layout. `RELAY_HOME` overrides the default `%LOCALAPPDATA%\Relay`
// (tests use it). Same layout as the Rust runtime, so both share one folder.

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

export function dataLocalDir(): string {
  if (process.platform === 'win32') {
    return process.env.LOCALAPPDATA && process.env.LOCALAPPDATA.trim() ? process.env.LOCALAPPDATA : path.join(os.homedir(), 'AppData', 'Local');
  }
  if (process.platform === 'darwin') return path.join(os.homedir(), 'Library', 'Application Support');
  return process.env.XDG_DATA_HOME || path.join(os.homedir(), '.local', 'share');
}

export class Paths {
  constructor(public root: string) {}

  static fromEnv(): Paths {
    const h = process.env.RELAY_HOME;
    if (h && h.trim()) return new Paths(h);
    return new Paths(path.join(dataLocalDir(), 'Relay'));
  }
  static at(root: string): Paths {
    return new Paths(root);
  }
  relayToml(): string {
    return path.join(this.root, 'relay.toml');
  }
  routesToml(): string {
    return path.join(this.root, 'routes.toml');
  }
  providers(): string {
    return path.join(this.root, 'providers');
  }
  templates(): string {
    return path.join(this.root, 'providers', 'templates');
  }
  db(): string {
    return path.join(this.root, 'relay.db');
  }
  logs(): string {
    return path.join(this.root, 'logs');
  }
  tasks(): string {
    return path.join(this.root, 'tasks');
  }
  taskDir(id: string): string {
    return path.join(this.tasks(), id);
  }
  worktrees(): string {
    return path.join(this.root, 'worktrees');
  }
  /** Empty folder `ask` runs in when no cwd is given. */
  scratch(): string {
    return path.join(this.root, 'scratch');
  }
  stdioKey(): string {
    return path.join(this.root, 'stdio.key');
  }
  /** Node runtime only: the installed copy of this package. */
  nodeDir(): string {
    return path.join(this.root, 'node');
  }
  /** Node runtime only: the real secret store (see secrets.ts). */
  secretsFile(): string {
    return path.join(this.root, 'secrets.json');
  }
  ensure(): void {
    for (const d of [this.root, this.providers(), this.logs(), this.tasks(), this.worktrees(), this.scratch()]) {
      fs.mkdirSync(d, { recursive: true });
    }
  }
}
