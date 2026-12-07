#!/usr/bin/env node
// Entry point. Kept tiny: `node:sqlite` is experimental on Node 22.5-22.12
// (it needs --experimental-sqlite there), so check for it first and re-run
// with the flag when needed, then hand over to the CLI.

import { spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';

// node:sqlite prints an ExperimentalWarning on every start; it is not for users.
const emit = process.emitWarning;
process.emitWarning = ((w: any, ...rest: any[]) => {
  const name = typeof rest[0] === 'string' ? rest[0] : rest[0]?.type;
  if (name === 'ExperimentalWarning' || (w && w.name === 'ExperimentalWarning')) return;
  return (emit as any).call(process, w, ...rest);
}) as any;

function hasSqlite(): boolean {
  try {
    createRequire(import.meta.url)('node:sqlite');
    return true;
  } catch {
    return false;
  }
}

if (!hasSqlite() && !process.execArgv.includes('--experimental-sqlite')) {
  const r = spawnSync(process.execPath, ['--experimental-sqlite', ...process.execArgv, process.argv[1], ...process.argv.slice(2)], { stdio: 'inherit' });
  process.exit(r.status ?? 1);
}

const { main } = await import('./cli.js');
const code = await main(process.argv.slice(2));
if (process.argv[2] === 'stdio') {
  // The client closed stdin. process.exit() now, with fetch connections to the
  // service still closing, trips a libuv assertion on Windows ("Assertion
  // failed: !(handle->flags & UV_HANDLE_CLOSING), file src\win\async.c") and
  // the shim dies with an error: let the event loop drain instead (a few
  // hundred ms), with a forced exit as a backstop.
  process.exitCode = code;
  setTimeout(() => process.exit(code), 5000).unref();
} else {
  // serve and the others leave handles open on purpose until they are done; exit with the code.
  process.exit(code);
}
