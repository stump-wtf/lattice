#!/usr/bin/env node
// Fail the build on an admonition written with the legacy space-separated
// title (`:::note Title`). Docusaurus used to rewrite that form into
// `:::note[Title]` before parsing; `future.v4: true` in docusaurus.config.ts
// turns the rewrite (mdx1Compat.admonitions) off, so the directive plugin
// finds no label and the whole block renders as a paragraph of text. Nothing
// warns, and the build passes. Use `:::note[Title]`.
//
// In `npm run build` this runs after build-content, so ../docs-generated/ is
// checked as well: the rendered ADRs and specs are part of the site, and an
// ADR is where such an admonition is most likely to arrive.
const fs = require('fs');
const path = require('path');

const roots = process.argv.slice(2).length ? process.argv.slice(2) : ['docs', '../docs-generated', 'src'];
// Up to three spaces of indentation, which CommonMark still treats as block
// syntax; four is an indented code block, which renders as text on purpose.
const legacy = /^ {0,3}:::(\w+)[ \t]+\S/;
const bad = [];
let scanned = 0;

function walk(p) {
  if (!fs.existsSync(p)) return;
  const st = fs.statSync(p);
  if (st.isDirectory()) {
    for (const e of fs.readdirSync(p)) if (e !== 'node_modules') walk(path.join(p, e));
  } else if (/\.mdx?$/.test(p)) {
    scanned += 1;
    // The open fence, {ch, len}. A fence closes only with the same character,
    // at the same length or longer, and nothing after it but spaces, so a
    // ``` line inside a ~~~ block does not throw the count off.
    let fence = null;
    fs.readFileSync(p, 'utf8').split('\n').forEach((line, i) => {
      const m = line.match(/^ {0,3}(`{3,}|~{3,})(.*)$/);
      if (m) {
        if (!fence) fence = {ch: m[1][0], len: m[1].length};
        else if (m[1][0] === fence.ch && m[1].length >= fence.len && !m[2].trim()) fence = null;
        return;
      }
      if (!fence && legacy.test(line)) bad.push(`${p}:${i + 1}: ${line.trim()}`);
    });
  }
}

roots.forEach(walk);
if (!scanned) {
  console.error(`No Markdown files under ${roots.join(', ')}; run build-content first`);
  process.exit(1);
}
if (bad.length) {
  console.error('Admonition titles must use brackets, e.g. :::note[Title]:\n' + bad.join('\n'));
  process.exit(1);
}
