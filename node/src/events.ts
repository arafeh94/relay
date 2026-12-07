// Completion notices: `GET /events` (SSE) for apps like Mochi, and a Windows
// toast (click opens the task log). Also POST /admin/restart.

import { spawn } from 'node:child_process';
import type { IncomingMessage, ServerResponse } from 'node:http';
import type { App } from './app.js';
import { taskList } from './tasks.js';
import { compact } from './util.js';

const CAPACITY = 256;

/** A broadcast channel like tokio's: each receiver keeps up to 256 values and reports how many it missed. */
export class Broadcast<T = any> {
  private subs = new Set<Receiver<T>>();
  send(v: T): void {
    for (const s of this.subs) s.put(v);
  }
  subscribe(): Receiver<T> {
    const r = new Receiver<T>(() => this.subs.delete(r));
    this.subs.add(r);
    return r;
  }
}

export class Receiver<T> {
  private q: T[] = [];
  private missed = 0;
  private waiter: (() => void) | null = null;
  closed = false;
  constructor(private onClose: () => void) {}
  put(v: T): void {
    if (this.q.length >= CAPACITY) {
      this.q.shift();
      this.missed++;
    }
    this.q.push(v);
    const w = this.waiter;
    this.waiter = null;
    w?.();
  }
  /** Next value, or {lagged: n} when values were dropped. Resolves undefined once closed. */
  async recv(): Promise<{ value: T } | { lagged: number } | undefined> {
    for (;;) {
      if (this.missed) {
        const n = this.missed;
        this.missed = 0;
        return { lagged: n };
      }
      if (this.q.length) return { value: this.q.shift()! };
      if (this.closed) return undefined;
      await new Promise<void>((r) => (this.waiter = r));
    }
  }
  close(): void {
    this.closed = true;
    this.onClose();
    const w = this.waiter;
    this.waiter = null;
    w?.();
  }
}

/** A counter others can wait on (tokio watch). */
export class Changed {
  value = 0;
  private waiters: (() => void)[] = [];
  bump(): void {
    this.value++;
    for (const w of this.waiters.splice(0)) w();
  }
  /** Wait for the next change, at most until `deadline` (ms since epoch). False on timeout. */
  wait(deadline: number): Promise<boolean> {
    const left = deadline - Date.now();
    if (left <= 0) return Promise.resolve(false);
    return new Promise((res) => {
      const t = setTimeout(() => {
        const i = this.waiters.indexOf(w);
        if (i >= 0) this.waiters.splice(i, 1);
        res(false);
      }, left);
      const w = () => {
        clearTimeout(t);
        res(true);
      };
      this.waiters.push(w);
    });
  }
}

function sseEvent(v: any): string {
  const kind = typeof v?.event === 'string' ? v.event : 'task';
  return `event: ${kind}\ndata: ${compact(v)}\n\n`;
}

/**
 * `GET /events`: task notices for every task. `GET /events?task=<id>`: that
 * task's notices plus its live text (`text` events with `offset`/`next` byte
 * positions in its output.log), and a `lagged` event if some were missed.
 */
export function handleEvents(app: App, req: IncomingMessage, res: ServerResponse, query: URLSearchParams): void {
  const only = query.get('task');
  const rx: Receiver<any> = app.ext.events.subscribe();
  const text: Receiver<any> | null = only !== null ? app.ext.text.subscribe() : null;
  res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
  res.flushHeaders?.();
  let open = true;
  const keep = setInterval(() => {
    if (open) res.write(':\n\n');
  }, 15_000);
  const stop = () => {
    if (!open) return;
    open = false;
    clearInterval(keep);
    rx.close();
    text?.close();
  };
  req.on('close', stop);
  res.on('close', stop);
  app.shutdown.onCancel(() => {
    stop();
    try {
      res.end();
    } catch {
      /* ignore */
    }
  });
  const mine = (v: any) => only === null || v?.task_id === only;
  const pump = async (r: Receiver<any>, fromText: boolean) => {
    while (open) {
      const m = await r.recv();
      if (m === undefined || !open) return;
      if ('lagged' in m) {
        if (only !== null) res.write(sseEvent({ event: 'lagged', task_id: only, missed: m.lagged, text: fromText }));
        continue;
      }
      if (mine(m.value)) res.write(sseEvent(m.value));
    }
  };
  void pump(rx, false);
  if (text) void pump(text, true);
}

/** POST /admin/restart */
export function handleRestart(app: App, caller: { kind: string }, res: ServerResponse, query: URLSearchParams): void {
  if (caller.kind !== 'client') {
    res.writeHead(403, { 'content-type': 'text/plain; charset=utf-8' });
    res.end('only client keys can restart Relay');
    return;
  }
  const active: string[] = [];
  for (const s of ['queued', 'running', 'needs_input']) {
    let rows: any[] = [];
    try {
      rows = taskList(app.db, s, 1000);
    } catch {
      rows = [];
    }
    for (const t of rows) active.push(`${t.id} (${t.state}, ${t.provider ?? ''})`);
  }
  if (active.length && query.get('force') !== '1') {
    res.writeHead(409, { 'content-type': 'application/json' });
    res.end(compact({ restarted: false, active_tasks: active }));
    return;
  }
  app.restartRequested = true;
  setTimeout(() => app.shutdown.cancel(), 300);
  res.writeHead(200, { 'content-type': 'application/json' });
  res.end(compact({ restarted: true, killed_tasks: active }));
}

function xmlEscape(s: string): string {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&apos;');
}

/**
 * Show a Windows toast (fire and forget). Uses PowerShell's registered app id,
 * so no Start-menu shortcut is needed; clicking opens `openPath`.
 */
export function toast(title: string, body: string, openPath: string | null): void {
  if (process.env.RELAY_NO_TOAST !== undefined) return;
  if (process.platform !== 'win32') return;
  const launch = openPath !== null ? ` activationType="protocol" launch="${xmlEscape(`file:///${openPath.replace(/\\/g, '/')}`)}"` : '';
  const xml = `<toast${launch}><visual><binding template="ToastGeneric"><text>${xmlEscape(title)}</text><text>${xmlEscape(body)}</text></binding></visual></toast>`;
  const script =
    '[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null;' +
    '[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null;' +
    `$x = New-Object Windows.Data.Xml.Dom.XmlDocument; $x.LoadXml('${xml.replace(/'/g, "''")}');` +
    '$t = New-Object Windows.UI.Notifications.ToastNotification $x;' +
    "[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe').Show($t)";
  try {
    const c = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-WindowStyle', 'Hidden', '-Command', script], { stdio: 'ignore', windowsHide: true });
    c.on('error', () => {});
    c.unref();
  } catch {
    /* ignore */
  }
}
