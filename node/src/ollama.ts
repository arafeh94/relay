// Built-in `ollama-api` runner: plain chat against any Ollama-compatible
// endpoint (`POST {endpoint}/api/chat`, streamed). No tools, so it fits every mode.

import { describeConnError, httpStatus } from './models.js';
import { emptyOutcome, failOutcome, Outcome, RunControl, RunRequest } from './run.js';
import { netFetch } from './util.js';

export async function runOllama(req: RunRequest, ctl: RunControl): Promise<Outcome> {
  const started = Date.now();
  const p = req.provider;
  if (p.endpoint === null) return failOutcome('config', `${p.name} has no endpoint set`);
  const endpoint = p.endpoint.replace(/\/+$/, '');
  const model = req.model ?? p.model?.default ?? null;
  if (model === null) return failOutcome('config', `${p.name}: no model given and no [model] default`);
  let messages: any[] = [];
  const hist = req.vars.find(([k]) => k === 'history_json');
  if (hist) {
    try {
      const v = JSON.parse(hist[1]);
      if (Array.isArray(v)) messages = v;
    } catch {
      /* ignore */
    }
  }
  const user: any = { role: 'user', content: req.prompt };
  const images = req.extra_blocks.map((b) => b?.source?.data).filter((x) => x !== undefined);
  if (images.length) user.images = images;
  messages.push(user);
  const body: any = { model, messages, stream: true };
  const sj = req.vars.find(([k]) => k === 'schema_json');
  if (sj) {
    try {
      body.format = JSON.parse(sj[1]);
    } catch {
      /* ignore */
    }
  }
  const abort = new AbortController();
  let why: 'cancelled' | 'timeout' | null = null;
  const timer = setTimeout(() => {
    why = 'timeout';
    abort.abort();
  }, req.timeout_ms);
  ctl.cancel.onCancel(() => {
    if (why === null) why = 'cancelled';
    abort.abort();
  });
  try {
    let resp: Response;
    try {
      resp = await netFetch(`${endpoint}/api/chat`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(body),
        signal: abort.signal,
      });
    } catch (e) {
      if (why === 'cancelled') return failOutcome('cancelled', 'cancelled');
      if (why === 'timeout') return failOutcome('timeout', 'timed out');
      return failOutcome('unreachable', describeConnError(endpoint, e));
    }
    if (!resp.ok) {
      const text = await resp.text().catch(() => '');
      let msg = text;
      try {
        const v = JSON.parse(text);
        if (typeof v?.error === 'string') msg = v.error;
      } catch {
        /* keep text */
      }
      return failOutcome('error', `HTTP ${httpStatus(resp)}: ${msg}`);
    }
    const out: Outcome = { ...emptyOutcome(), model };
    let answer = '';
    let buf = Buffer.alloc(0);
    const reader = resp.body!.getReader();
    for (;;) {
      let r;
      try {
        r = await reader.read();
      } catch (e: any) {
        if (why === 'timeout') out.failure = { kind: 'timeout', message: 'timed out' };
        else if (why === 'cancelled') out.failure = { kind: 'cancelled', message: 'cancelled' };
        else out.failure = { kind: 'error', message: `stream broke: ${e?.message ?? e}` };
        break;
      }
      if (r.done) break;
      buf = Buffer.concat([buf, Buffer.from(r.value)]);
      let pos: number;
      while ((pos = buf.indexOf(0x0a)) >= 0) {
        const line = buf.subarray(0, pos + 1).toString('utf8');
        buf = buf.subarray(pos + 1);
        let ev: any;
        try {
          ev = JSON.parse(line);
        } catch {
          continue;
        }
        out.any_output = true;
        if (typeof ev?.error === 'string') out.failure = { kind: 'error', message: ev.error };
        const t = ev?.message?.content;
        if (typeof t === 'string' && t) {
          answer += t;
          ctl.log?.('text', t);
        }
        if (ev?.done === true) {
          out.tokens_in = Number.isInteger(ev.prompt_eval_count) && ev.prompt_eval_count >= 0 ? ev.prompt_eval_count : 0;
          out.tokens_out = Number.isInteger(ev.eval_count) && ev.eval_count >= 0 ? ev.eval_count : 0;
          out.context = out.tokens_in + out.tokens_out;
        }
      }
    }
    out.answer = answer.trim();
    out.duration_ms = Date.now() - started;
    if (out.failure === null && !out.answer) out.failure = { kind: 'error', message: 'empty answer' };
    return out;
  } finally {
    clearTimeout(timer);
  }
}
