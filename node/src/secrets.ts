// `cred:<target>` secrets.
//
// `RELAY_SECRETS_FILE` (a JSON object) works exactly as in the Rust runtime
// (tests use it). DIFFERENCE from Rust: the Rust runtime keeps real secrets in
// Windows Credential Manager (CredReadW/CredWriteW), which Node can only reach
// through native code, and native modules are blocked by Smart App Control.
// The Node runtime keeps them in `<data>\secrets.json` instead, created with an
// ACL that only the current user can read (`icacls /inheritance:r /grant:r`).
// Secrets stored by one runtime are therefore not seen by the other: store
// them again with `relay secret set <target>` after switching.

import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { Paths } from './paths.js';

function fileStore(): string | undefined {
  const f = process.env.RELAY_SECRETS_FILE;
  return f ? f : undefined;
}

function storePath(): string {
  return fileStore() ?? Paths.fromEnv().secretsFile();
}

function readStore(f: string): Record<string, any> {
  let text: string;
  try {
    text = fs.readFileSync(f, 'utf8');
  } catch {
    text = '{}';
  }
  const v = JSON.parse(text);
  return v && typeof v === 'object' && !Array.isArray(v) ? v : {};
}

export function get(target: string): string | undefined {
  const v = readStore(storePath())[target];
  return typeof v === 'string' ? v : undefined;
}

/** Limit a file to the current user (no inherited ACEs). */
export function restrictToUser(f: string): void {
  if (process.platform !== 'win32') {
    try {
      fs.chmodSync(f, 0o600);
    } catch {
      /* ignore */
    }
    return;
  }
  const user = process.env.USERNAME;
  if (!user) return;
  const who = process.env.USERDOMAIN ? `${process.env.USERDOMAIN}\\${user}` : user;
  spawnSync('icacls', [f, '/inheritance:r', '/grant:r', `${who}:F`], { windowsHide: true, stdio: 'ignore' });
}

export function set(target: string, secret: string): void {
  const test = fileStore();
  const f = storePath();
  const v = readStore(f);
  v[target] = secret;
  const text = JSON.stringify(v, null, 2);
  if (test) {
    fs.writeFileSync(f, text);
    return;
  }
  const fresh = !fs.existsSync(f);
  fs.mkdirSync(path.dirname(f), { recursive: true });
  if (fresh) {
    // Create it empty and lock it down before the secret goes in.
    fs.writeFileSync(f, '{}');
    restrictToUser(f);
  }
  fs.writeFileSync(f, text);
}

/** Resolve an env value: `cred:<target>` reads the secret, anything else is literal. */
export function resolve(value: string): string {
  if (!value.startsWith('cred:')) return value;
  const t = value.slice(5);
  const v = get(t);
  if (v === undefined) throw new Error(`secret '${t}' not found in Credential Manager (store it with: relay secret set ${t})`);
  return v;
}
