// Fails when any dependency ships native code (a *.node binary or a
// binding.gyp): the Node runtime exists for PCs where Smart App Control
// blocks unsigned native code, so it must stay pure JavaScript.
// Usage: node check-no-native.mjs [package folder]   (default: this package)
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const pkg = process.argv[2] ? path.resolve(process.argv[2]) : path.join(path.dirname(fileURLToPath(import.meta.url)), '..');
const root = path.join(pkg, 'node_modules');
if (!fs.existsSync(root)) {
  console.error(`no node_modules in ${pkg}`);
  process.exit(1);
}
const found = [];
function walk(dir) {
  let ents;
  try {
    ents = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return;
  }
  for (const e of ents) {
    const p = path.join(dir, e.name);
    if (e.isSymbolicLink()) continue;
    if (e.isDirectory()) walk(p);
    else if (e.name.endsWith('.node') || e.name === 'binding.gyp') found.push(p);
  }
}
walk(root);
if (found.length) {
  console.error('native code found in node_modules (not allowed):');
  for (const f of found) console.error(`  ${path.relative(root, f)}`);
  process.exit(1);
}
console.log('no native modules');
