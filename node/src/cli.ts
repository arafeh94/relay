// The `relay` command line (same subcommands and flags as the Rust runtime).

import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { openApp, setInstallHint } from './app.js';
import { Db } from './db.js';
import { hostMain, ownScript } from './host.js';
import * as install from './install.js';
import { Paths } from './paths.js';
import * as secrets from './secrets.js';
import { register as registerSessions } from './sessions.js';
import * as server from './server.js';
import { VERSION } from './server.js';
import { ensureServiceWith, healthy, port as portOf, runShim } from './shim.js';
import { register as registerTasks } from './taskTools.js';
import { onStart } from './tasks.js';
import { testProvider } from './testprov.js';
import { Tools } from './toolkit.js';
import { register as registerCore, setToolsInstallHint } from './tools.js';
import { register as registerExtras } from './extras.js';
import { newKey, sleep, toJson } from './util.js';
import type { App } from './app.js';

export { VERSION };

const HELP = `Relay: any LLM agent CLI on this PC through one MCP server

Usage: relay <COMMAND>

Commands:
  serve        Run the service (what autostart runs)
  stdio        stdio MCP shim for clients that only spawn stdio servers
  install      Autostart at login, data dir, starter providers, Claude Code entry + skill
  uninstall    Remove autostart and the Claude Code entry (keeps data unless --purge)
  key          Client keys
  secret       Secrets for \`cred:\` env values
  restart      Restart the service. Refuses while tasks are running unless --wait or --force
  test         Check a provider step by step (same as the provider_test tool)
  mcp-config   Print the JSON snippet to add Relay to an MCP client (creates a key)
  help         Print this message or the help of the given subcommand(s)

Options:
  -h, --help     Print help
  -V, --version  Print version
`;

class Usage extends Error {}

function flags(args: string[], allowed: string[]): [Set<string>, Map<string, string>, string[]] {
  const set = new Set<string>();
  const vals = new Map<string, string>();
  const pos: string[] = [];
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a.startsWith('--')) {
      const [k, v] = a.includes('=') ? [a.slice(0, a.indexOf('=')), a.slice(a.indexOf('=') + 1)] : [a, undefined];
      if (!allowed.includes(k)) throw new Usage(`unexpected argument '${k}' found`);
      if (k === '--value' || k === '--name') {
        const val = v ?? args[++i];
        if (val === undefined) throw new Usage(`a value is required for '${k} <${k.slice(2).toUpperCase()}>' but none was supplied`);
        vals.set(k, val);
      } else set.add(k);
    } else pos.push(a);
  }
  return [set, vals, pos];
}

/** Tools wired to an app. */
export function makeTools(app: App): Tools {
  const t = new Tools();
  registerCore(t, app);
  registerTasks(t, app);
  registerSessions(t, app);
  registerExtras(t, app);
  return t;
}

let logFile: string | null = null;

function initLogging(paths: Paths): void {
  try {
    fs.mkdirSync(paths.logs(), { recursive: true });
    const log = path.join(paths.logs(), 'relay.log');
    try {
      if (fs.statSync(log).size > 10 * 1024 * 1024) fs.renameSync(log, path.join(paths.logs(), 'relay.log.1'));
    } catch {
      /* no log yet */
    }
    logFile = log;
    const write = (level: string, args: any[]) => {
      const line = `${new Date().toISOString()}  ${level} relay: ${args.map((a) => (typeof a === 'string' ? a : String(a))).join(' ')}\n`;
      try {
        fs.appendFileSync(logFile!, line);
      } catch {
        /* ignore */
      }
    };
    console.error = (...a: any[]) => write('INFO', a);
    console.warn = (...a: any[]) => write('WARN', a);
  } catch {
    /* ignore */
  }
}

async function serve(paths: Paths): Promise<number> {
  install.initData(paths);
  initLogging(paths);
  const app = await openApp(paths);
  const port = portOf(paths);
  let started: server.Started;
  try {
    started = await server.start(app, port, makeTools(app));
  } catch (e) {
    if (await healthy(`http://127.0.0.1:${port}`)) {
      process.stderr.write(`Relay is already running on port ${port}\n`);
      return 3;
    }
    throw e;
  }
  console.error(`relay ${VERSION} (node) listening on 127.0.0.1:${started.port}`);
  await onStart(app);
  const stop = () => app.shutdown.cancel();
  process.on('SIGINT', stop);
  process.on('SIGTERM', stop);
  process.on('SIGBREAK', stop);
  await started.done;
  if (app.restartRequested) {
    console.error('restart requested');
    return 75;
  }
  return 0;
}

/** relayw: run `serve` and restart it if it crashes (0 = clean stop, 3 = already running). */
async function relayw(): Promise<number> {
  let backoff = 2000;
  for (;;) {
    const started = Date.now();
    const code = await new Promise<number>((resolve) => {
      const c = spawn(process.execPath, [ownScript(), 'serve'], { stdio: 'ignore', windowsHide: true });
      c.on('error', () => resolve(1));
      c.on('exit', (code) => resolve(code ?? 1));
    });
    if (code === 0 || code === 3) return 0;
    if (Date.now() - started > 300_000) backoff = 2000;
    await sleep(backoff);
    backoff = Math.min(backoff * 2, 60_000);
  }
}

async function restart(paths: Paths, wait: boolean, force: boolean): Promise<number> {
  const port = portOf(paths);
  const base = `http://127.0.0.1:${port}`;
  let key: string;
  try {
    key = fs.readFileSync(paths.stdioKey(), 'utf8');
  } catch (e: any) {
    throw new Error(`no stdio key (run: relay install): ${e.message}`);
  }
  if (!(await healthy(base))) console.log("Relay isn't running; starting it");
  else {
    for (;;) {
      const r = await fetch(`${base}/admin/restart${force ? '?force=1' : ''}`, { method: 'POST', headers: { authorization: `Bearer ${key.trim()}` } });
      const status = r.status;
      let v: any = null;
      try {
        v = await r.json();
      } catch {
        v = null;
      }
      if (r.ok) {
        const killed = Array.isArray(v?.killed_tasks) ? v.killed_tasks.length : 0;
        console.log(`restarting${killed > 0 ? ` (${killed} active task(s): agent tasks keep running and are picked up again)` : ''}`);
        break;
      }
      if (status === 409 && wait) {
        console.log(`waiting for ${Array.isArray(v?.active_tasks) ? v.active_tasks.length : 0} active task(s)...`);
        await sleep(10_000);
        continue;
      }
      if (status === 409) {
        console.log('not restarting: tasks are running:');
        for (const t of Array.isArray(v?.active_tasks) ? v.active_tasks : []) console.log(`  ${typeof t === 'string' ? t : ''}`);
        console.log('use --wait to restart when they finish, or --force to kill them');
        return 1;
      }
      throw new Error(`restart failed: HTTP ${status}: ${v === null ? 'null' : JSON.stringify(v)}`);
    }
    for (let i = 0; i < 50; i++) {
      await sleep(200);
      if (!(await healthy(base))) break;
    }
  }
  // relayw normally brings it back; start it ourselves if nothing does.
  await sleep(3000);
  const installed = path.join(paths.nodeDir(), 'dist', 'relay.js');
  const script = fs.existsSync(installed) ? installed : ownScript();
  await ensureServiceWith(base, process.execPath, [script]);
  console.log(`running on ${base}/mcp`);
  return 0;
}

async function readLine(): Promise<string> {
  return new Promise((resolve) => {
    let buf = '';
    const onData = (d: Buffer) => {
      buf += d.toString('utf8');
      const i = buf.indexOf('\n');
      if (i >= 0) {
        process.stdin.off('data', onData);
        process.stdin.pause();
        resolve(buf.slice(0, i));
      }
    };
    process.stdin.on('data', onData);
    process.stdin.on('end', () => resolve(buf));
  });
}

export async function main(argv: string[]): Promise<number> {
  setInstallHint(install.installHint);
  setToolsInstallHint(install.installHint);
  const paths = Paths.fromEnv();
  const [cmd, ...rest] = argv;
  try {
    switch (cmd) {
      case '--version':
      case '-V':
        console.log(`relay ${VERSION} (node)`);
        return 0;
      case undefined:
      case '--help':
      case '-h':
      case 'help':
        process.stdout.write(HELP);
        return cmd === undefined ? 2 : 0;
      case 'serve':
        flags(rest, []);
        return await serve(paths);
      case 'relayw':
        return await relayw();
      case 'stdio':
        flags(rest, []);
        await runShim(paths);
        return 0;
      case 'agent-host': {
        const [, , pos] = flags(rest, []);
        if (pos.length !== 1) throw new Usage('the following required arguments were not provided:\n  <DIR>');
        await hostMain(pos[0]);
        return 0;
      }
      case 'restart': {
        const [f] = flags(rest, ['--wait', '--force']);
        return await restart(paths, f.has('--wait'), f.has('--force'));
      }
      case 'install': {
        const [f] = flags(rest, ['--no-autostart', '--no-claude']);
        for (const line of install.initData(paths)) console.log(line);
        const script = install.installPackage(paths);
        console.log(`binaries: ${paths.nodeDir()} (run with ${process.execPath}; ${path.join(paths.root, 'bin', 'relay.cmd')})`);
        if (!f.has('--no-autostart')) console.log(`autostart: ${install.autostartOn(script)}`);
        const port = portOf(paths);
        if (!f.has('--no-claude')) {
          try {
            console.log(install.addToClaude(script));
          } catch (e: any) {
            console.log(`Claude Code: skipped (${e.message})`);
          }
          try {
            for (const s of install.installSkill()) console.log(`skill: ${s}`);
          } catch (e: any) {
            console.log(`skill: skipped (${e.message})`);
          }
        }
        await ensureServiceWith(`http://127.0.0.1:${port}`, process.execPath, [script]);
        console.log(`service: running on http://127.0.0.1:${port}/mcp`);
        console.log(`stdio clients: "${process.execPath}" "${script}" stdio`);
        return 0;
      }
      case 'uninstall': {
        const [f] = flags(rest, ['--purge']);
        install.autostartOff();
        install.removeFromClaude();
        install.removeRelayCmd(paths);
        console.log('removed autostart, bin\\relay.cmd and the Claude Code entry');
        if (f.has('--purge')) {
          try {
            fs.rmSync(paths.root, { recursive: true, force: true });
          } catch (e: any) {
            throw new Error(`removing ${paths.root}: ${e.message}`);
          }
          console.log(`deleted ${paths.root}`);
        } else console.log(`kept data in ${paths.root}`);
        return 0;
      }
      case 'key': {
        const [sub, ...r2] = rest;
        const [, , pos] = flags(r2, []);
        paths.ensure();
        const db = new Db(paths.db());
        try {
          if (sub === 'add') {
            if (pos.length !== 1) throw new Usage('the following required arguments were not provided:\n  <NAME>');
            const key = newKey();
            db.addKey(pos[0], key, 'client', null);
            console.log(key);
            process.stderr.write('(shown once; use it as: Authorization: Bearer <key>)\n');
          } else if (sub === 'list') {
            for (const [n, , created] of db.listKeys()) console.log(`${n}\t${created}`);
          } else if (sub === 'remove') {
            if (pos.length !== 1) throw new Usage('the following required arguments were not provided:\n  <NAME>');
            console.log(`revoked ${db.revokeClientKey(pos[0])}`);
          } else throw new Usage(sub === undefined ? "'relay key' requires a subcommand: add, list, remove" : `unrecognized subcommand '${sub}'`);
        } finally {
          db.close();
        }
        return 0;
      }
      case 'secret': {
        const [sub, ...r2] = rest;
        if (sub !== 'set') throw new Usage(sub === undefined ? "'relay secret' requires a subcommand: set" : `unrecognized subcommand '${sub}'`);
        const [, vals, pos] = flags(r2, ['--value']);
        if (pos.length !== 1) throw new Usage('the following required arguments were not provided:\n  <TARGET>');
        let v = vals.get('--value');
        if (v === undefined) v = (await readLine()).replace(/[\r\n]+$/, '');
        secrets.set(pos[0], v);
        console.log(`stored ${pos[0]}`);
        return 0;
      }
      case 'test': {
        const [, , pos] = flags(rest, []);
        if (pos.length !== 1) throw new Usage('the following required arguments were not provided:\n  <PROVIDER>');
        install.initData(paths);
        const app = await openApp(paths);
        const r = await testProvider(app, pos[0]);
        console.log(toJson(r));
        app.shutdown.cancel();
        return r.pass === true ? 0 : 1;
      }
      case 'mcp-config': {
        const [, vals] = flags(rest, ['--name']);
        paths.ensure();
        const db = new Db(paths.db());
        const key = newKey();
        try {
          db.addKey(vals.get('--name') ?? 'mcp-client', key, 'client', null);
        } finally {
          db.close();
        }
        console.log(toJson(install.mcpConfigJson(portOf(paths), key)));
        process.stderr.write(`\nstdio clients can instead run: "${process.execPath}" "${ownScript()}" stdio\n`);
        process.stderr.write(`Claude Code: claude mcp add-json relay '<the "relay" object above>' -s user\n`);
        return 0;
      }
      default:
        throw new Usage(`unrecognized subcommand '${cmd}'`);
    }
  } catch (e: any) {
    if (e instanceof Usage) {
      process.stderr.write(`error: ${e.message}\n\nFor more information, try '--help'.\n`);
      return 2;
    }
    process.stderr.write(`Error: ${e?.message ?? e}\n`);
    return 1;
  }
}
