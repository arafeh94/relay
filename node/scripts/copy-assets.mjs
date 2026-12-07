// Copies the shipped starter files and the relay-provider skill from the repo
// into dist/assets, so the package carries them (the Rust build embeds them).
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const pkg = path.resolve(here, '..');
const repo = path.resolve(pkg, '..');
const dest = path.join(pkg, 'dist', 'assets');

fs.rmSync(dest, { recursive: true, force: true });
fs.cpSync(path.join(repo, 'starters'), path.join(dest, 'starters'), { recursive: true });
fs.mkdirSync(path.join(dest, 'skills', 'relay-provider'), { recursive: true });
fs.copyFileSync(path.join(repo, 'skills', 'relay-provider', 'SKILL.md'), path.join(dest, 'skills', 'relay-provider', 'SKILL.md'));
console.log(`assets -> ${path.relative(pkg, dest)}`);
