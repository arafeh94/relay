// Attachments (images and files by path) and structured output (JSON Schema).
//
// JSON Schema checks use Ajv (the Rust runtime uses the `jsonschema` crate).
// Error texts are rewritten into the crate's wording for the common keywords
// (type, required, enum, const, bounds, lengths, pattern, additionalProperties);
// rarer keywords keep Ajv's wording.

import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import type { Provider } from './provider.js';
import type { Outcome } from './run.js';
import { hasPlaceholder } from './template.js';
import { compact, ioErr } from './util.js';

const require = createRequire(import.meta.url);

const MAX_INLINE = 256 * 1024;
const MAX_IMAGE = 20 * 1024 * 1024;
export const SCHEMA_RETRIES = 2;
/**
 * Claude Code takes a schema'd answer through its StructuredOutput tool. Asked to "answer as JSON", a model often
 * writes the JSON as text first and is then told to call the tool: the whole conversation sent a second time.
 */
export const STRUCTURED_NOTE =
  '\n\nGive the answer by calling the StructuredOutput tool, once, as your last step. Never write the JSON as text.';

export interface Attachment {
  path: string;
}

function mediaType(p: string): string | undefined {
  const e = path.extname(p).slice(1).toLowerCase();
  return { png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif', webp: 'image/webp' }[e];
}

// ---------- JSON Schema ----------

type Validator = ((v: any) => boolean) & { errors?: any[] | null };

function ajvFor(schema: any): any {
  const s = typeof schema?.$schema === 'string' ? schema.$schema : '';
  let Cls: any;
  if (/draft-0[467]/.test(s)) Cls = require('ajv').default;
  else if (/2019-09/.test(s)) Cls = require('ajv/dist/2019').default;
  else Cls = require('ajv/dist/2020').default;
  return new Cls({ strict: false, logger: false, allErrors: true, validateFormats: false, validateSchema: true });
}

/** Compile a schema; throws the reason it is not a valid JSON Schema. */
export function compileSchema(schema: any): Validator {
  if (typeof schema === 'boolean') return ((v: any) => schema) as Validator;
  if (schema === null || typeof schema !== 'object' || Array.isArray(schema)) throw new Error(`${compact(schema)} is not of types "boolean", "object"`);
  const copy = { ...schema };
  delete copy.$schema;
  const ajv = ajvFor(schema);
  return ajv.compile(copy);
}

function plural(n: number, w: string): string {
  return `${n} ${w}${n === 1 ? '' : 's'}`;
}

/** One Ajv error in the jsonschema crate's words: "<message> at <instance path>". */
function errText(e: any, root: any): string {
  const inst = instanceAt(root, e.instancePath);
  const j = (x: any) => compact(x);
  let msg: string;
  const p = e.params ?? {};
  switch (e.keyword) {
    case 'type': {
      const ts = String(p.type).split(',');
      msg = ts.length > 1 ? `${j(inst)} is not of types ${ts.map((t) => `"${t}"`).join(', ')}` : `${j(inst)} is not of type "${ts[0]}"`;
      break;
    }
    case 'required':
      msg = `"${p.missingProperty}" is a required property`;
      break;
    case 'enum':
      msg = `${j(inst)} is not one of ${j(p.allowedValues)}`;
      break;
    case 'const':
      msg = `${j(p.allowedValue)} was expected`;
      break;
    case 'additionalProperties':
      msg = `Additional properties are not allowed ('${p.additionalProperty}' was unexpected)`;
      break;
    case 'minimum':
      msg = `${j(inst)} is less than the minimum of ${p.limit}`;
      break;
    case 'maximum':
      msg = `${j(inst)} is greater than the maximum of ${p.limit}`;
      break;
    case 'exclusiveMinimum':
      msg = `${j(inst)} is less than or equal to the minimum of ${p.limit}`;
      break;
    case 'exclusiveMaximum':
      msg = `${j(inst)} is greater than or equal to the maximum of ${p.limit}`;
      break;
    case 'minLength':
      msg = `${j(inst)} is shorter than ${plural(p.limit, 'character')}`;
      break;
    case 'maxLength':
      msg = `${j(inst)} is longer than ${plural(p.limit, 'character')}`;
      break;
    case 'minItems':
      msg = `${j(inst)} has less than ${plural(p.limit, 'item')}`;
      break;
    case 'maxItems':
      msg = `${j(inst)} has more than ${plural(p.limit, 'item')}`;
      break;
    case 'pattern':
      msg = `${j(inst)} does not match "${p.pattern}"`;
      break;
    default:
      msg = e.message ?? e.keyword;
  }
  return `${msg} at ${e.instancePath ?? ''}`;
}

function instanceAt(root: any, ptr: string): any {
  if (!ptr) return root;
  let cur = root;
  for (const raw of ptr.split('/').slice(1)) {
    const k = raw.replace(/~1/g, '/').replace(/~0/g, '~');
    if (cur === null || typeof cur !== 'object') return undefined;
    cur = cur[k];
  }
  return cur;
}

export function validate(schema: any, v: any): void {
  let val: Validator;
  try {
    val = compileSchema(schema);
  } catch (e: any) {
    throw new Error(e.message);
  }
  if (val(v)) return;
  const texts = (val.errors ?? []).slice(0, 5).map((e: any) => errText(e, v));
  if (!texts.length) throw new Error('the value does not match the schema');
  throw new Error(texts.join('; '));
}

// ---------- prepared attachments and schema ----------

export class Prepared {
  constructor(
    public images: string[],
    public files: string[],
    public schema: any | null,
  ) {}

  static none(): Prepared {
    return new Prepared([], [], null);
  }

  /** Check attachments and schema; throws the error text. */
  static make(attachments: Attachment[], schema: any | null): Prepared {
    const images: string[] = [];
    const files: string[] = [];
    for (const a of attachments) {
      let st: fs.Stats;
      try {
        st = fs.statSync(a.path);
      } catch (e) {
        throw new Error(`attachment ${a.path}: ${ioErr(e)}`);
      }
      if (!st.isFile()) throw new Error(`attachment ${a.path} is not a file`);
      if (mediaType(a.path) !== undefined) {
        if (st.size > MAX_IMAGE) throw new Error(`image ${a.path} is over 20 MB`);
        images.push(a.path);
      } else files.push(a.path);
    }
    if (schema !== null && schema !== undefined) {
      try {
        compileSchema(schema);
      } catch (e: any) {
        throw new Error(`schema is not a valid JSON Schema: ${e.message}`);
      }
    }
    return new Prepared(images, files, schema ?? null);
  }

  private static imageMode(p: Provider): string | null {
    if (p.runner === 'ollama-api') return 'ollama';
    return p.attach?.images ?? null;
  }

  /** Can this provider take these attachments? (Routes skip it if not.) Throws the reason. */
  supports(p: Provider): void {
    if (this.images.length) {
      const m = Prepared.imageMode(p);
      const ok = (m === 'stdin-jsonl' && p.prompt === 'stdin-jsonl') || m === 'args' || m === 'ollama';
      if (!ok) throw new Error(`images are not supported by ${p.name}`);
    }
    if (this.files.length && p.attach && p.attach.files === 'args' && !p.attach.file_args.length) {
      throw new Error(`${p.name}: [attach] files = "args" but no file_args`);
    }
  }

  structuredSpec(p: Provider): string | null {
    if (this.schema === null) return null;
    return p.schema?.result ?? null;
  }

  private nativeSchema(p: Provider): boolean {
    return this.schema !== null && (p.runner === 'ollama-api' || (p.schema !== null && p.schema.args.length > 0));
  }

  /** Adjust prompt, args and vars for this provider. Returns [prompt, stdin blocks]; throws the error text. */
  apply(p: Provider, prompt0: string, work: string, section: string[], vars: [string, string][]): [string, any[]] {
    let prompt = prompt0;
    const blocks: any[] = [];
    const fileMode = p.attach?.files ?? 'inline';
    for (const f of this.files) {
      if (fileMode === 'args') {
        for (const x of p.attach!.file_args) section.push(x.split('{path}').join(f));
        continue;
      }
      let st: fs.Stats;
      try {
        st = fs.statSync(f);
      } catch (e) {
        throw new Error(ioErr(e));
      }
      if (st.size > MAX_INLINE) throw new Error(`${f} is too big to inline (${Math.floor(st.size / 1024)} KB > 256 KB)`);
      let bytes: Buffer;
      try {
        bytes = fs.readFileSync(f);
      } catch (e) {
        throw new Error(ioErr(e));
      }
      let text: string;
      try {
        text = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
      } catch {
        throw new Error(`${f} is not a text file; only text files can be inlined`);
      }
      prompt += `\n\n--- file: ${f} ---\n${text}\n--- end of file ---`;
    }
    for (const img of this.images) {
      if (Prepared.imageMode(p) === 'args') {
        const a = p.attach!;
        const args = a.image_args.length ? a.image_args : ['{path}'];
        for (const x of args) section.push(x.split('{path}').join(img));
      } else {
        let data: string;
        try {
          data = fs.readFileSync(img).toString('base64');
        } catch (e) {
          throw new Error(ioErr(e));
        }
        blocks.push({ source: { data, media_type: mediaType(img) ?? 'image/png', type: 'base64' }, type: 'image' });
      }
    }
    if (this.schema !== null) {
      const c = compact(this.schema);
      vars.push(['schema_json', c]);
      if (this.nativeSchema(p)) {
        const s = p.schema;
        if (s) {
          if (s.args.some((a) => hasPlaceholder(a, 'schema_file'))) {
            // For CLIs that take the schema as a file (Codex --output-schema).
            const f = path.join(work, 'schema.json');
            try {
              fs.mkdirSync(work, { recursive: true });
              fs.writeFileSync(f, c);
            } catch (e) {
              throw new Error(`can't write the schema file: ${ioErr(e)}`);
            }
            vars.push(['schema_file', f]);
          }
          section.push(...s.args);
          if (s.args.includes('--json-schema')) prompt += STRUCTURED_NOTE;
        }
      } else {
        prompt += `\n\nReply with only one JSON value that matches this JSON Schema. No prose, no code fences.\nSchema: ${c}`;
      }
    }
    return [prompt, blocks];
  }
}

export function stripFences(s: string): string {
  const t = s.trim();
  if (t.startsWith('```')) {
    let rest = t.slice(3);
    const nl = rest.indexOf('\n');
    if (nl >= 0) rest = rest.slice(nl + 1);
    rest = rest.trimEnd();
    while (rest.endsWith('```')) rest = rest.slice(0, -3);
    return rest.trim();
  }
  return t;
}

/** serde_json's error text for a parse failure (close enough: the message and where). */
function jsonErr(text: string, e: any): string {
  const m = /position (\d+)/.exec(e?.message ?? '');
  if (text.trim() === '') return 'EOF while parsing a value at line 1 column 0';
  if (m) {
    const pos = Number(m[1]);
    const before = text.slice(0, pos);
    const line = before.split('\n').length;
    const col = pos - before.lastIndexOf('\n');
    return `expected value at line ${line} column ${col}`;
  }
  return 'expected value at line 1 column 1';
}

/** The JSON an outcome carries: native structured output, else the answer parsed. Throws the error text. */
export function jsonOf(o: Outcome): any {
  if (o.structured !== undefined) return o.structured;
  const s = stripFences(o.answer);
  try {
    return JSON.parse(s);
  } catch (e) {
    throw new Error(`the answer is not JSON (${jsonErr(s, e)})`);
  }
}
