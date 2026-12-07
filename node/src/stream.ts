// Live text streaming: groups the text a run writes into ~100 ms chunks, each
// with its byte position, for `/events?task=` (tasks) and MCP progress (ask).

import { byteLen } from './util.js';

/** How long text is gathered before it is sent (ms). */
export const BATCH = 100;

/**
 * A run of text and where it sits: bytes `offset..next` of the stream
 * (for a task, of its `output.log`, so `task_log since=next` continues it).
 */
export interface Chunk {
  offset: number;
  next: number;
  text: string;
}

/**
 * Push text with its start position; `send` gets each chunk in order. Pieces
 * that don't follow on from the previous one start a new chunk.
 */
export class Batcher {
  private cur: Chunk | null = null;
  private timer: NodeJS.Timeout | null = null;
  private chain: Promise<void> = Promise.resolve();
  private closed = false;

  constructor(private send: (c: Chunk) => void | Promise<void>) {}

  push(offset: number, text: string): void {
    if (!text || this.closed) return;
    const len = byteLen(text);
    if (this.cur && offset === this.cur.next) {
      this.cur.next += len;
      this.cur.text += text;
      return;
    }
    if (this.cur) this.emit();
    this.cur = { offset, next: offset + len, text };
    this.timer = setTimeout(() => this.flush(), BATCH);
  }

  private emit(): void {
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    const c = this.cur;
    this.cur = null;
    if (c) this.chain = this.chain.then(() => this.send(c)).catch(() => {});
  }

  /** Send what is gathered now. */
  flush(): void {
    this.emit();
  }

  /** Send what is left and stop; resolves when everything was sent. */
  close(): Promise<void> {
    this.emit();
    this.closed = true;
    return this.chain;
  }
}

/** A batcher for a stream with no file behind it (ask): positions count the bytes sent so far. */
export class Counter {
  private pos = 0;
  constructor(public b: Batcher) {}
  push(text: string): void {
    this.b.push(this.pos, text);
    this.pos += byteLen(text);
  }
}
