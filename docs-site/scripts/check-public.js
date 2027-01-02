#!/usr/bin/env node
/**
 * The docs site is public (GitHub Pages). This fails the build when a page
 * would publish something only an operator of one private deployment should
 * see: a private hostname, a host name from that fleet, an internal address,
 * a secret-store path or something shaped like a credential.
 *
 * It scans docs-generated/ (every page the site serves) and src/. Run by
 * build-docs.js on every build; `node scripts/check-public.js` runs it alone.
 * If a rule is wrong for a page, fix the page, not the rule: write
 * `litellm.example.com`, `<writer-token>`, `/data`.
 */

const fs = require('fs');
const path = require('path');

const RULES = [
  [/stump\.rocks/i, 'private domain (use example.com)'],
  [/\b(apps|ie|pie|lake|nuc|ext|gpu|media|int)0\d\b/i, 'private host name'],
  [/\b(10\.\d{1,3}|192\.168|172\.(1[6-9]|2\d|3[01]))\.\d{1,3}\.\d{1,3}\b/, 'private IP address'],
  [/openbao|\bsecret\/(data|metadata)\//i, 'secret-store reference'],
  [/\bstumpcloud\//i, 'private repository'],
  [/\b(ghp|gho|ghs)_[A-Za-z0-9]{20,}|\bglpat-[A-Za-z0-9_-]{20,}|\bsk-[A-Za-z0-9]{20,}/, 'credential-shaped string'],
];

function walk(dir, out = []) {
  if (!fs.existsSync(dir)) return out;
  for (const e of fs.readdirSync(dir, {withFileTypes: true})) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) walk(p, out);
    else if (/\.(mdx?|tsx?|jsx?|json|css)$/.test(e.name)) out.push(p);
  }
  return out;
}

function checkPublic(...dirs) {
  const root = path.join(__dirname, '..', '..');
  const problems = [];
  for (const file of dirs.flatMap((d) => walk(d))) {
    fs.readFileSync(file, 'utf8').split('\n').forEach((line, i) => {
      for (const [re, why] of RULES) {
        const m = line.match(re);
        if (m) problems.push(`${path.relative(root, file)}:${i + 1}: ${why}: ${m[0]}`);
      }
    });
  }
  return problems;
}

module.exports = {
  checkPublic: (out) => checkPublic(out, path.join(__dirname, '..', 'src')),
};

if (require.main === module) {
  const problems = module.exports.checkPublic(path.join(__dirname, '..', '..', 'docs-generated'));
  for (const p of problems) console.error(p);
  process.exit(problems.length ? 1 : 0);
}
