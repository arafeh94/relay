// `task_changes`: snapshot a folder before and after a turn and compare.
// In git: a tree written through a temporary index, so untracked (not
// ignored) files count too. Outside git: a capped file list (size + mtime).

import { execFile } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { cmpStr, uuidSimple } from './util.js';

const MAX_FILES = 20_000;

export type Snapshot =
  | { kind: 'git'; root: string; tree: string }
  | { kind: 'files'; root: string; files: Record<string, [number, number]>; capped: boolean };

export interface Changes {
  added: string[];
  modified: string[];
  deleted: string[];
  diff?: string;
  note?: string;
}

export function git(dir: string, args: string[], env: Record<string, string> = {}): Promise<string> {
  return new Promise((resolve, reject) => {
    execFile(
      'git',
      args,
      { cwd: dir, env: { ...process.env, ...env }, windowsHide: true, maxBuffer: 1024 * 1024 * 1024, encoding: 'buffer' },
      (err, stdout, stderr) => {
        if (err && (err as any).code === 'ENOENT') {
          reject(new Error('running git: program not found'));
          return;
        }
        if (err && typeof (err as any).code !== 'number') {
          reject(new Error(`running git: ${err.message}`));
          return;
        }
        if (err) {
          reject(new Error(`git ${args.join(' ')}: ${Buffer.from(stderr).toString('utf8').trim()}`));
          return;
        }
        resolve(Buffer.from(stdout).toString('utf8'));
      },
    );
  });
}

export async function gitRoot(dir: string): Promise<string | undefined> {
  try {
    // Kept as git prints it (forward slashes), as the Rust runtime stores it.
    return (await git(dir, ['rev-parse', '--show-toplevel'])).trim();
  } catch {
    return undefined;
  }
}

async function gitTree(root: string): Promise<string> {
  const idx = path.join(os.tmpdir(), `relay-index-${uuidSimple()}`);
  const env = { GIT_INDEX_FILE: idx };
  let hasHead = true;
  try {
    await git(root, ['rev-parse', '--verify', '-q', 'HEAD']);
  } catch {
    hasHead = false;
  }
  if (hasHead) {
    try {
      await git(root, ['read-tree', 'HEAD'], env);
    } catch {
      /* ignore */
    }
  }
  try {
    await git(root, ['add', '-A', '.'], env);
    return (await git(root, ['write-tree'], env)).trim();
  } finally {
    try {
      fs.rmSync(idx, { force: true });
    } catch {
      /* ignore */
    }
  }
}

async function walk(root: string, dir: string, out: Map<string, [number, number]>): Promise<boolean> {
  let ents: fs.Dirent[];
  try {
    ents = await fs.promises.readdir(dir, { withFileTypes: true });
  } catch {
    return false;
  }
  for (const e of ents) {
    if (out.size >= MAX_FILES) return true;
    const p = path.join(dir, e.name);
    let st: fs.Stats;
    try {
      st = await fs.promises.stat(p);
    } catch {
      continue;
    }
    if (st.isDirectory()) {
      if (e.name === '.git') continue;
      if (await walk(root, p, out)) return true;
    } else {
      const rel = path.relative(root, p).replace(/\\/g, '/');
      out.set(rel, [st.size, Math.trunc(st.mtimeMs)]);
    }
  }
  return false;
}

export async function snapshot(dir: string): Promise<Snapshot> {
  const root = await gitRoot(dir);
  if (root !== undefined) return { kind: 'git', root, tree: await gitTree(root) };
  const m = new Map<string, [number, number]>();
  const capped = await walk(dir, dir, m);
  const files: Record<string, [number, number]> = {};
  for (const k of [...m.keys()].sort(cmpStr)) files[k] = m.get(k)!;
  return { kind: 'files', root: dir, files, capped };
}

/** Snapshot as it is stored in turns.before/after. */
export function snapshotJson(s: Snapshot): string {
  return s.kind === 'git' ? JSON.stringify({ kind: s.kind, root: s.root, tree: s.tree }) : JSON.stringify({ kind: s.kind, root: s.root, files: s.files, capped: s.capped });
}

export function parseSnapshot(s: string | null | undefined): Snapshot | undefined {
  if (!s) return undefined;
  try {
    const v = JSON.parse(s);
    if (v.kind === 'git' && typeof v.root === 'string' && typeof v.tree === 'string') return v;
    if (v.kind === 'files' && typeof v.root === 'string' && v.files && typeof v.capped === 'boolean') return v;
  } catch {
    /* ignore */
  }
  return undefined;
}

export async function compare(before: Snapshot, after: Snapshot, wantDiff: boolean): Promise<Changes> {
  if (before.kind === 'git' && after.kind === 'git') {
    const ch: Changes = { added: [], modified: [], deleted: [] };
    const out = await git(before.root, ['diff', '--name-status', '--no-renames', before.tree, after.tree]);
    for (const line of out.split('\n')) {
      if (!line) continue;
      const tab = line.indexOf('\t');
      const st = tab >= 0 ? line.slice(0, tab) : line;
      const p = tab >= 0 ? line.slice(tab + 1) : '';
      if (st[0] === 'A') ch.added.push(p);
      else if (st[0] === 'D') ch.deleted.push(p);
      else ch.modified.push(p);
    }
    if (wantDiff) {
      const d = await git(before.root, ['diff', '--no-renames', before.tree, after.tree]);
      const b = Buffer.from(d, 'utf8');
      ch.diff = b.length > 200_000 ? `${b.subarray(0, 200_000).toString('utf8')}\n... (diff truncated)` : d;
    }
    return ch;
  }
  if (before.kind === 'files' && after.kind === 'files') {
    const ch: Changes = { added: [], modified: [], deleted: [] };
    const a = before.files;
    const b = after.files;
    for (const k of Object.keys(b).sort(cmpStr)) {
      const old = a[k];
      if (old === undefined) ch.added.push(k);
      else if (old[0] !== b[k][0] || old[1] !== b[k][1]) ch.modified.push(k);
    }
    for (const k of Object.keys(a).sort(cmpStr)) if (!(k in b)) ch.deleted.push(k);
    const notes: string[] = [];
    if (before.capped || after.capped) notes.push(`file list capped at ${MAX_FILES} files`);
    if (wantDiff) notes.push('no diff outside git (file list only)');
    if (notes.length) ch.note = notes.join('; ');
    return ch;
  }
  throw new Error('snapshots are of different kinds (the folder became or stopped being a git repo)');
}

// ---------- worktrees ----------

export interface Worktree {
  path: string;
  branch: string;
  base_branch: string;
  repo: string;
}

/**
 * `git worktree add <dir> -b relay/<id>` off the current HEAD. The task runs
 * in the same sub-folder of the worktree as `cwd` is in the repo.
 */
export async function worktreeAdd(cwd: string, dest: string, id: string): Promise<[Worktree, string]> {
  const root = await gitRoot(cwd);
  if (root === undefined) throw new Error(`isolate needs cwd in a git repo: ${cwd} is not`);
  try {
    await git(root, ['rev-parse', '--verify', '-q', 'HEAD']);
  } catch {
    throw new Error('isolate needs a repo with at least one commit');
  }
  const base_branch = (await git(root, ['rev-parse', '--abbrev-ref', 'HEAD'])).trim();
  const branch = `relay/${id}`;
  await git(root, ['worktree', 'add', dest, '-b', branch]);
  let canonRoot = root;
  let canonCwd = cwd;
  try {
    canonRoot = fs.realpathSync.native(root);
  } catch {
    /* keep */
  }
  try {
    canonCwd = fs.realpathSync.native(cwd);
  } catch {
    /* keep */
  }
  let rel = path.relative(canonRoot, canonCwd);
  if (rel.startsWith('..') || path.isAbsolute(rel)) rel = '';
  const runDir = rel ? path.join(dest, rel) : dest;
  try {
    fs.mkdirSync(runDir, { recursive: true });
  } catch {
    /* ignore */
  }
  return [{ path: dest, branch, base_branch, repo: root }, runDir];
}

/**
 * Commit the worktree's changes and merge its branch into the base branch.
 * Never forces: fails on conflicts, a dirty main tree, or another branch checked out.
 */
export async function worktreeMerge(repo: string, wt: string, branch: string, base: string, id: string): Promise<string> {
  if (fs.existsSync(wt)) {
    await git(wt, ['add', '-A']);
    if ((await git(wt, ['status', '--porcelain'])).trim())
      await git(wt, ['-c', 'user.name=Relay', '-c', 'user.email=relay@localhost', 'commit', '-q', '-m', `relay task ${id}`]);
  }
  const current = (await git(repo, ['rev-parse', '--abbrev-ref', 'HEAD'])).trim();
  if (current !== base) throw new Error(`the repo has '${current}' checked out, not '${base}'; switch to ${base} and merge again`);
  const dirty = (await git(repo, ['status', '--porcelain', '--untracked-files=no'])).split('\n').filter((l, i, a) => !(i === a.length - 1 && l === ''));
  if (dirty.length) throw new Error(`the repo has uncommitted changes; commit or stash them first:\n${dirty.join('\n')}`);
  const ahead = (await git(repo, ['rev-list', '--count', `${base}..${branch}`])).trim();
  if (ahead === '0') return `nothing to merge: ${branch} has no new commits`;
  try {
    await git(repo, ['-c', 'user.name=Relay', '-c', 'user.email=relay@localhost', 'merge', '--no-ff', '--no-edit', branch]);
    return `merged ${branch} into ${base} (${ahead} commit(s))`;
  } catch (e: any) {
    try {
      await git(repo, ['merge', '--abort']);
    } catch {
      /* ignore */
    }
    throw new Error(`merge conflict, nothing changed (merge aborted): ${e.message}`);
  }
}

export async function worktreeDiscard(repo: string, wt: string, branch: string): Promise<void> {
  if (fs.existsSync(wt)) await git(repo, ['worktree', 'remove', '--force', wt]);
  else {
    try {
      await git(repo, ['worktree', 'prune']);
    } catch {
      /* ignore */
    }
  }
  try {
    await git(repo, ['branch', '-D', branch]);
  } catch {
    /* ignore */
  }
}
