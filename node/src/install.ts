// `relay install` / `uninstall`: data dir, starter files, stdio key,
// autostart at login (no window, restarts on crash), and the Claude Code MCP
// entry + relay-provider skill.
//
// Node runtime differences from install.rs (no relay.exe to copy):
// - the package (dist, package.json, production node_modules) is copied to
//   `<data>\node\`, and `<data>\bin\relay.cmd` runs it with this node.exe;
// - autostart (HKCU Run key, value "Relay") runs
//   `conhost.exe --headless "<node.exe>" "<data>\node\dist\relay.js" relayw`,
//   the supervisor that restarts `serve` on a crash (relayw.exe's job);
// - Claude Code gets a stdio entry (node.exe + relay.js stdio), registered in
//   the default config and in every Claude profile found (~/.claude-<x>).

import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import * as TOML from 'smol-toml';
import { Db } from './db.js';
import { Paths } from './paths.js';
import { resolve as resolveCmd } from './spawn.js';
import { migrate as migrateTasks } from './tasks.js';
import { homeDir, newKey } from './util.js';

const ASSETS = fileURLToPath(new URL('./assets/', import.meta.url));

function asset(rel: string): string {
  return fs.readFileSync(path.join(ASSETS, rel), 'utf8');
}

const STARTER_NAMES = ['claude.toml', 'opencode.toml', 'ori.toml', 'deepcode.toml', 'codex.toml', 'antigravity.toml', 'qwen.toml'];
const TEMPLATE_NAMES = ['ollama.toml', 'claude-ollama.toml', 'opencode-ollama.toml'];

export function starters(): [string, string][] {
  return STARTER_NAMES.map((n) => [n, asset(`starters/${n}`)]);
}
export function templates(): [string, string][] {
  return TEMPLATE_NAMES.map((n) => [n, asset(`starters/templates/${n}`)]);
}
export function relayTomlText(): string {
  return asset('starters/relay.toml');
}
export function routesTomlText(): string {
  return asset('starters/routes.toml');
}
export function skillMd(): string {
  return asset('skills/relay-provider/SKILL.md');
}

export { newKey };

function writeIfMissing(p: string, text: string, report: string[]): void {
  if (fs.existsSync(p)) {
    report.push(`kept   ${p}`);
    return;
  }
  fs.mkdirSync(path.dirname(p), { recursive: true });
  fs.writeFileSync(p, text);
  report.push(`wrote  ${p}`);
}

function rmFile(p: string): void {
  try {
    fs.rmSync(p, { force: true });
  } catch {
    /* ignore */
  }
}

/**
 * Put a starter where it belongs: live in `providers\` when its CLI is on
 * PATH, else in `providers\templates\` with a note saying how to get it.
 * A live file is never touched, nor moved back to the templates. Returns whether it is live.
 */
function placeProvider(paths: Paths, name: string, text: string, cliFound: (c: string) => boolean, report: string[]): boolean {
  const live = path.join(paths.providers(), name);
  const waiting = path.join(paths.templates(), name);
  if (fs.existsSync(live)) {
    report.push(`kept   ${live}`);
    rmFile(waiting);
    return true;
  }
  const cli = providerCli(text) ?? '';
  if (cliFound(cli)) {
    fs.writeFileSync(live, text);
    rmFile(waiting);
    report.push(`wrote  ${live} (\`${cli}\` found)`);
    return true;
  }
  const hint = installHint(cli);
  fs.writeFileSync(waiting, `# Not active: \`${cli}\` was not found on PATH.\n# To use it: ${hint}.\n${text}`);
  report.push(`waits  ${name.replace(/\.toml$/, '')}: \`${cli}\` not found (${hint})`);
  return false;
}

/** Claude Code profiles in the user's home: `.claude-<x>` folders that hold a Claude config. */
export function claudeProfiles(home: string): string[] {
  let names: string[];
  try {
    names = fs.readdirSync(home);
  } catch {
    return [];
  }
  const shipped = [...STARTER_NAMES, ...TEMPLATE_NAMES].map((f) => f.replace(/\.toml$/, ''));
  const out = names
    .filter((n) => {
      try {
        return fs.statSync(path.join(home, n)).isDirectory();
      } catch {
        return false;
      }
    })
    .filter((n) => n.startsWith('.'))
    .map((n) => n.slice(1))
    .filter((n) => n.startsWith('claude-') && n.length > 'claude-'.length)
    .filter((n) => /^[A-Za-z0-9._-]+$/.test(n))
    .filter((n) => !shipped.includes(n))
    .filter((n) =>
      ['.claude.json', '.credentials.json'].some((f) => {
        try {
          return fs.statSync(path.join(home, `.${n}`, f)).isFile();
        } catch {
          return false;
        }
      }),
    );
  return out.sort();
}

/** How to get each starter's CLI, for the note on a starter that waits as a template. */
export const CLI_INSTALL: [string, string][] = [
  ['claude', 'npm install -g @anthropic-ai/claude-code'],
  ['opencode', 'npm install -g opencode-ai'],
  ['ori', "see Ori's documentation"],
  ['deepcode', "see DeepCode's documentation"],
  ['codex', 'npm install -g @openai/codex, then `codex login`'],
  [
    'agy',
    'PowerShell: irm https://antigravity.google/cli/install.ps1 | iex; macOS/Linux: curl -fsSL https://antigravity.google/cli/install.sh | bash; then run `agy` once to sign in',
  ],
  ['qwen', 'npm install -g @qwen-code/qwen-code, then run `qwen` and `/auth` to sign in'],
];

export function installHint(cli: string): string {
  const h = CLI_INSTALL.find(([c]) => c === cli);
  return `install \`${cli}\`${h ? ` (${h[1]})` : ''}, then run \`relay install\` again`;
}

/** The program a provider file runs (first word of `run`), if any. */
export function providerCli(text: string): string | undefined {
  try {
    const t: any = TOML.parse(text);
    const r = t.run;
    return Array.isArray(r) && typeof r[0] === 'string' ? r[0] : undefined;
  } catch {
    return undefined;
  }
}

/** Data dir, starter files and the stdio key. Safe to run again (keeps edits). */
export function initData(paths: Paths): string[] {
  return initDataWith(paths, homeDir(), (cli) => {
    try {
      resolveCmd(cli);
      return true;
    } catch {
      return false;
    }
  });
}

/** `initData` with the home folder and the "is this CLI installed?" check passed in. */
export function initDataWith(paths: Paths, home: string, cliFound: (c: string) => boolean): string[] {
  paths.ensure();
  fs.mkdirSync(paths.templates(), { recursive: true });
  const report: string[] = [];
  writeIfMissing(paths.relayToml(), relayTomlText(), report);
  writeIfMissing(paths.routesToml(), routesTomlText(), report);
  // Templates are ours: refresh them so fixes arrive with updates.
  for (const [name, text] of templates()) fs.writeFileSync(path.join(paths.templates(), name), text);
  report.push(`wrote  ${paths.templates()} (templates)`);
  let claudeLive = false;
  for (const [name, text] of starters()) {
    const live = placeProvider(paths, name, text, cliFound, report);
    if (live && name === 'claude.toml') claudeLive = true;
  }
  for (const profile of claudeProfiles(home)) {
    const name = `${profile}.toml`;
    const text =
      `# Claude Code profile in ~/.${profile}, found by \`relay install\`.\n` +
      `name    = "${profile}"\n` +
      'extends = "claude"\n' +
      `description = "Claude Code, profile .${profile}"\n\n` +
      '[env]\n' +
      `CLAUDE_CONFIG_DIR = "{home}/.${profile}"\n`;
    if (claudeLive) {
      writeIfMissing(path.join(paths.providers(), name), text, report);
      rmFile(path.join(paths.templates(), name));
    } else if (!fs.existsSync(path.join(paths.providers(), name))) {
      fs.writeFileSync(path.join(paths.templates(), name), text);
      report.push(`waits  ${profile}: Claude Code is not installed (${installHint('claude')})`);
    }
  }
  const db = new Db(paths.db());
  try {
    migrateTasks(db);
    if (!fs.existsSync(paths.stdioKey())) {
      const key = newKey();
      db.addKey('stdio', key, 'client', null);
      fs.writeFileSync(paths.stdioKey(), key);
      report.push(`wrote  ${paths.stdioKey()} (key for \`relay stdio\`)`);
    }
  } finally {
    db.close();
  }
  return report;
}

// ---------- the installed copy ----------

/** This package's root (the folder with package.json and dist\). */
export function packageRoot(): string {
  return path.resolve(fileURLToPath(new URL('.', import.meta.url)), '..');
}

/** Production dependency folders (node_modules\<name>) of the package at `root`. */
function prodDeps(root: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  const visit = (fromDir: string, name: string) => {
    // Resolve like Node: node_modules of fromDir, then of its parents up to root.
    let dir = fromDir;
    for (;;) {
      const cand = path.join(dir, 'node_modules', name);
      if (fs.existsSync(path.join(cand, 'package.json'))) {
        const real = fs.realpathSync(cand);
        if (seen.has(real)) return;
        seen.add(real);
        out.push(cand);
        let pj: any = {};
        try {
          pj = JSON.parse(fs.readFileSync(path.join(cand, 'package.json'), 'utf8'));
        } catch {
          pj = {};
        }
        for (const d of Object.keys({ ...(pj.dependencies ?? {}), ...(pj.optionalDependencies ?? {}) })) visit(cand, d);
        return;
      }
      if (path.resolve(dir) === path.resolve(root)) return;
      const up = path.dirname(dir);
      if (up === dir) return;
      dir = up;
    }
  };
  const pj = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8'));
  for (const d of Object.keys(pj.dependencies ?? {})) visit(root, d);
  return out;
}

function sameDir(a: string, b: string): boolean {
  try {
    return fs.realpathSync(a).toLowerCase() === fs.realpathSync(b).toLowerCase();
  } catch {
    return false;
  }
}

/**
 * Copy this package (dist, package.json, production node_modules) into
 * `<data>\node\` and write `<data>\bin\relay.cmd`. Returns the installed relay.js.
 */
export function installPackage(paths: Paths): string {
  const src = packageRoot();
  const dest = paths.nodeDir();
  const script = path.join(dest, 'dist', 'relay.js');
  if (!sameDir(src, dest)) {
    fs.mkdirSync(dest, { recursive: true });
    for (const sub of ['dist', 'node_modules']) fs.rmSync(path.join(dest, sub), { recursive: true, force: true });
    fs.cpSync(path.join(src, 'dist'), path.join(dest, 'dist'), { recursive: true });
    fs.copyFileSync(path.join(src, 'package.json'), path.join(dest, 'package.json'));
    for (const dep of prodDeps(src)) {
      const rel = path.relative(src, dep);
      fs.cpSync(dep, path.join(dest, rel), { recursive: true, dereference: true });
    }
  }
  const bin = path.join(paths.root, 'bin');
  fs.mkdirSync(bin, { recursive: true });
  fs.writeFileSync(path.join(bin, 'relay.cmd'), `@"${process.execPath}" "${script}" %*\r\n`);
  return script;
}

/** Remove `<data>\bin\relay.cmd` if this runtime wrote it (uninstall). */
export function removeRelayCmd(paths: Paths): void {
  const f = path.join(paths.root, 'bin', 'relay.cmd');
  try {
    const mine = path.join(paths.nodeDir(), 'dist', 'relay.js').toLowerCase();
    if (fs.readFileSync(f, 'utf8').toLowerCase().includes(mine)) fs.rmSync(f, { force: true });
  } catch {
    /* missing */
  }
}

const RUN_KEY = 'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run';

export function autostartCommand(script: string): string {
  return `conhost.exe --headless "${process.execPath}" "${script}" relayw`;
}

export function autostartOn(script: string): string {
  const cmd = autostartCommand(script);
  const r = spawnSync('reg', ['add', RUN_KEY, '/v', 'Relay', '/t', 'REG_SZ', '/d', cmd, '/f'], { windowsHide: true, encoding: 'utf8' });
  if (r.error) throw new Error(`reg.exe: ${r.error.message}`);
  if (r.status !== 0) throw new Error(`reg add failed: ${r.stderr ?? ''}`);
  return cmd;
}

export function autostartOff(): void {
  spawnSync('reg', ['delete', RUN_KEY, '/v', 'Relay', '/f'], { windowsHide: true, stdio: 'ignore' });
}

export function mcpConfigJson(port: number, key: string): any {
  return { mcpServers: { relay: { type: 'http', url: `http://127.0.0.1:${port}/mcp`, headers: { Authorization: `Bearer ${key}` } } } };
}

/** Claude Code's config dir (CLAUDE_CONFIG_DIR or ~/.claude). */
export function claudeDir(): string {
  const v = process.env.CLAUDE_CONFIG_DIR;
  return v ? v : path.join(homeDir(), '.claude');
}

/** Config dirs to register in: the default one plus every profile (null = default). */
function claudeConfigDirs(): (string | null)[] {
  return [null, ...claudeProfiles(homeDir()).map((p) => path.join(homeDir(), `.${p}`))];
}

export function installSkill(): string[] {
  const out: string[] = [];
  for (const d of [claudeDir(), ...claudeProfiles(homeDir()).map((p) => path.join(homeDir(), `.${p}`))]) {
    const dir = path.join(d, 'skills', 'relay-provider');
    fs.mkdirSync(dir, { recursive: true });
    const f = path.join(dir, 'SKILL.md');
    fs.writeFileSync(f, skillMd());
    out.push(f);
  }
  return out;
}

function claudeEnv(dir: string | null): NodeJS.ProcessEnv {
  const env = { ...process.env };
  if (dir !== null) env.CLAUDE_CONFIG_DIR = dir;
  return env;
}

/** Add Relay to Claude Code (user scope, stdio through this node.exe) in every profile. */
export function addToClaude(script: string): string {
  const r = resolveCmd('claude');
  const json = JSON.stringify({ type: 'stdio', command: process.execPath, args: [script, 'stdio'] });
  const done: string[] = [];
  for (const dir of claudeConfigDirs()) {
    const env = claudeEnv(dir);
    spawnSync(r.program, [...r.prefix, 'mcp', 'remove', 'relay', '-s', 'user'], { env, windowsHide: true, stdio: 'ignore' });
    const out = spawnSync(r.program, [...r.prefix, 'mcp', 'add-json', 'relay', json, '-s', 'user'], { env, windowsHide: true, encoding: 'utf8' });
    if (out.error) throw new Error(`running \`claude mcp add-json\`: ${out.error.message}`);
    if (out.status !== 0) throw new Error(`claude mcp add-json failed: ${(out.stderr ?? '').trim()}`);
    done.push(dir === null ? 'default' : path.basename(dir));
  }
  return `added \`relay\` to Claude Code (user scope: ${done.join(', ')})`;
}

export function removeFromClaude(): void {
  let r;
  try {
    r = resolveCmd('claude');
  } catch {
    r = null;
  }
  for (const dir of claudeConfigDirs()) {
    if (r) spawnSync(r.program, [...r.prefix, 'mcp', 'remove', 'relay', '-s', 'user'], { env: claudeEnv(dir), windowsHide: true, stdio: 'ignore' });
    const base = dir ?? claudeDir();
    try {
      fs.rmSync(path.join(base, 'skills', 'relay-provider'), { recursive: true, force: true });
    } catch {
      /* ignore */
    }
  }
}
