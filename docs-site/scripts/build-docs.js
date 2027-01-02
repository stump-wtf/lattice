#!/usr/bin/env node
/**
 * Builds docs-generated/, the one directory the Docusaurus docs plugin
 * serves, from three sources so nothing is copied by hand and nothing drifts:
 *
 *   docs-site/docs/<section>/    -> docs-generated/docs/     (hand-written)
 *   docs/adrs/ADR-NNNN-*.md      -> docs-generated/decisions/ (rendered)
 *   docs/openspec/specs/<cap>/   -> docs-generated/specs/     (rendered)
 *
 * The ADRs and specs stay authored where the code review sees them; this
 * script only adds front matter, turns ADR-NNNN mentions into links, and
 * rewrites repository-relative links to the rendered page or to the file on
 * GitHub. It then runs check-public.js, because the site is public and the
 * sources are not written for a public reader.
 *
 * Output is wiped and rebuilt on every run. Never edit docs-generated/.
 */

const fs = require('fs');
const path = require('path');
const {checkPublic} = require('./check-public');

const SITE = path.join(__dirname, '..');
const REPO = path.join(SITE, '..');
const OUT = path.join(REPO, 'docs-generated');
const ADRS = path.join(REPO, 'docs/adrs');
const SPECS = path.join(REPO, 'docs/openspec/specs');
const PAGES = path.join(SITE, 'docs');
const GITHUB_BLOB = 'https://github.com/stump-wtf/lattice/blob/main/';

// ---- helpers -------------------------------------------------------------

function yamlString(s) {
  return JSON.stringify(String(s));
}

/** Split optional YAML front matter from a Markdown body. */
function splitFrontMatter(text) {
  const m = text.match(/^---\n([\s\S]*?)\n---\n?/);
  if (!m) return {meta: {}, body: text};
  const meta = {};
  for (const line of m[1].split('\n')) {
    const kv = line.match(/^([A-Za-z0-9_-]+):\s*(.*)$/);
    if (!kv) continue;
    let v = kv[2].trim();
    if (/^\[.*\]$/.test(v)) {
      v = v.slice(1, -1).split(',').map((x) => x.trim().replace(/^["']|["']$/g, '')).filter(Boolean);
    } else {
      v = v.replace(/^["']|["']$/g, '');
    }
    meta[kv[1]] = v;
  }
  return {meta, body: text.slice(m[0].length)};
}

function firstHeading(body, fallback) {
  const m = body.match(/^#\s+(.+)$/m);
  return m ? m[1].trim() : fallback;
}

function titleCase(slug) {
  return slug.split(/[-_]/).map((w) => w.charAt(0).toUpperCase() + w.slice(1)).join(' ');
}

/**
 * Apply `fn` to every line outside fenced code blocks, and to the parts of a
 * line outside inline code spans.
 */
function mapProse(body, fn) {
  let fence = null;
  return body.split('\n').map((line) => {
    const f = line.trimStart().match(/^(`{3,}|~{3,})/);
    if (f) {
      if (!fence) fence = f[1][0];
      else if (f[1][0] === fence) fence = null;
      return line;
    }
    if (fence) return line;
    return line.split(/(`[^`]*`)/).map((part, i) => (i % 2 ? part : fn(part, line))).join('');
  }).join('\n');
}

// ---- link rewriting ------------------------------------------------------

const adrRoutes = {}; // '0006' -> '/decisions/ADR-0006-role-bound-models'

/**
 * Where a repository file is served: a rendered page for an ADR or spec,
 * the GitHub blob for anything else.
 */
function routeFor(repoPath) {
  const [file, hash = ''] = repoPath.split('#');
  const anchor = hash ? `#${hash}` : '';
  let m = file.match(/^docs\/adrs\/(ADR-\d{4}[^/]*)\.md$/);
  if (m) return `/decisions/${m[1]}${anchor}`;
  m = file.match(/^docs\/openspec\/specs\/([^/]+)\/(spec|design)\.md$/);
  if (m) return `/specs/${m[1]}/${m[2]}${anchor}`;
  return GITHUB_BLOB + file + anchor;
}

/** Rewrite relative Markdown links in a file that lives at `srcRepoPath`. */
function rewriteLinks(body, srcRepoPath) {
  const dir = path.posix.dirname(srcRepoPath);
  return mapProse(body, (text) =>
    text.replace(/\]\(([^)\s]+)\)/g, (all, target) => {
      if (/^([a-z]+:|#|\/)/i.test(target)) return all;
      const resolved = path.posix.normalize(path.posix.join(dir, target));
      if (resolved.startsWith('..')) return all;
      return `](${routeFor(resolved)})`;
    }),
  );
}

/** Link bare ADR-NNNN mentions to the rendered ADR, except on its own page. */
function linkAdrs(body, selfNumber) {
  return mapProse(body, (text, line) => {
    if (/^\s*#/.test(line)) return text;
    return text.replace(/(^|[^\[\w/-])ADR-(\d{4})\b(?!\]\(|[\w-])/g, (all, pre, n) => {
      if (n === selfNumber || !adrRoutes[n]) return all;
      return `${pre}[ADR-${n}](${adrRoutes[n]})`;
    });
  });
}

/**
 * The sources may name private hosts in examples. A public page must not, so
 * every *.stump.rocks hostname becomes the same name under example.com.
 * check-public.js still fails the build on anything this misses.
 */
function sanitize(body) {
  return body.replace(/\b([a-z0-9-]+(?:\.[a-z0-9-]+)*)\.stump\.rocks\b/gi, '$1.example.com');
}

// ---- ADRs ----------------------------------------------------------------

function renderAdrs() {
  const dest = path.join(OUT, 'decisions');
  fs.mkdirSync(dest, {recursive: true});
  if (!fs.existsSync(ADRS)) return [];

  const files = fs.readdirSync(ADRS).filter((f) => /^ADR-\d{4}-.*\.md$/.test(f)).sort();
  for (const f of files) {
    const n = f.match(/^ADR-(\d{4})/)[1];
    adrRoutes[n] = `/decisions/${f.replace(/\.md$/, '')}`;
  }

  const rows = [];
  for (const f of files) {
    const n = f.match(/^ADR-(\d{4})/)[1];
    const stem = f.replace(/\.md$/, '');
    const {meta, body} = splitFrontMatter(fs.readFileSync(path.join(ADRS, f), 'utf8'));
    const title = firstHeading(body, stem);
    const short = title.replace(/^ADR-\d+:\s*/, '');
    const status = meta.status || 'unknown';
    const list = (v) => (Array.isArray(v) ? v : v ? [v] : []);
    const related = ['extends', 'supersedes', 'superseded-by', 'related']
      .filter((k) => list(meta[k]).length)
      .map((k) => `| ${titleCase(k)} | ${list(meta[k]).join(', ')} |`);

    const table = [
      '| | |',
      '|---|---|',
      `| Status | \`${status}\` |`,
      `| Date | ${meta.date || 'unknown'} |`,
      `| Decision makers | ${list(meta['decision-makers']).join(', ') || 'unknown'} |`,
      ...related,
      `| Source | [docs/adrs/${f}](${GITHUB_BLOB}docs/adrs/${f}) |`,
    ].join('\n');

    let text = body.replace(/^(#\s+.+\n)/m, `$1\n${table}\n`);
    text = rewriteLinks(text, `docs/adrs/${f}`);
    text = linkAdrs(text, n);
    text = sanitize(text);

    const fm = [
      '---',
      `title: ${yamlString(title)}`,
      `sidebar_label: ${yamlString(`ADR-${n}: ${short}`)}`,
      `sidebar_position: ${Number(n)}`,
      `slug: /decisions/${stem}`,
      `description: ${yamlString(short)}`,
      '---',
      '',
    ].join('\n');
    fs.writeFileSync(path.join(dest, f), fm + text);
    rows.push(`| [ADR-${n}](${adrRoutes[n]}) | ${short} | \`${status}\` |`);
  }

  fs.writeFileSync(
    path.join(dest, 'index.md'),
    [
      '---',
      'title: Architecture decisions',
      'sidebar_label: Overview',
      'sidebar_position: 0',
      'slug: /decisions',
      '---',
      '',
      '# Architecture decisions',
      '',
      'Rendered from [`docs/adrs/`](' + GITHUB_BLOB + 'docs/adrs) on every build. ' +
        'Each record is MADR: the problem, the options, the decision and its consequences. ' +
        'Code that implements one carries a `Governing: ADR-NNNN` comment.',
      '',
      '| ID | Decision | Status |',
      '|---|---|---|',
      ...rows,
      '',
    ].join('\n'),
  );
  return files;
}

// ---- specs ---------------------------------------------------------------

function renderSpecs() {
  const dest = path.join(OUT, 'specs');
  fs.mkdirSync(dest, {recursive: true});
  if (!fs.existsSync(SPECS)) return [];

  const caps = fs.readdirSync(SPECS).filter((d) => fs.statSync(path.join(SPECS, d)).isDirectory()).sort();
  const rows = [];
  caps.forEach((cap, i) => {
    const docs = ['spec', 'design'].filter((k) => fs.existsSync(path.join(SPECS, cap, `${k}.md`)));
    if (!docs.length) return;
    const capDest = path.join(dest, cap);
    fs.mkdirSync(capDest, {recursive: true});
    fs.writeFileSync(
      path.join(capDest, '_category_.json'),
      JSON.stringify({label: titleCase(cap), position: i + 1, collapsed: false}, null, 2) + '\n',
    );
    for (const [j, kind] of docs.entries()) {
      const rel = `docs/openspec/specs/${cap}/${kind}.md`;
      const {body} = splitFrontMatter(fs.readFileSync(path.join(REPO, rel), 'utf8'));
      let text = body.replace(
        /^(#\s+.+\n)/m,
        `$1\n> Rendered from [\`${rel}\`](${GITHUB_BLOB}${rel}).\n`,
      );
      text = rewriteLinks(text, rel);
      text = linkAdrs(text, null);
      text = sanitize(text);
      const label = kind === 'spec' ? 'Requirements' : 'Design';
      const fm = [
        '---',
        `title: ${yamlString(`${titleCase(cap)}: ${label.toLowerCase()}`)}`,
        `sidebar_label: ${label}`,
        `sidebar_position: ${j + 1}`,
        `slug: /specs/${cap}/${kind}`,
        '---',
        '',
      ].join('\n');
      fs.writeFileSync(path.join(capDest, `${kind}.md`), fm + text);
    }
    rows.push(
      `| ${titleCase(cap)} | ${docs.map((k) => `[${k === 'spec' ? 'Requirements' : 'Design'}](/specs/${cap}/${k})`).join(' / ')} |`,
    );
  });

  fs.writeFileSync(
    path.join(dest, 'index.md'),
    [
      '---',
      'title: Specifications',
      'sidebar_label: Overview',
      'sidebar_position: 0',
      'slug: /specs',
      '---',
      '',
      '# Specifications',
      '',
      'Rendered from [`docs/openspec/specs/`](' + GITHUB_BLOB + 'docs/openspec/specs) on every build. ' +
        'Each capability has a `spec.md` of numbered requirements (RFC 2119 language, with ' +
        'WHEN/THEN scenarios) and a `design.md` explaining how the code meets them. ' +
        'Code that implements a requirement carries a `Governing:` comment naming it.',
      '',
      '| Capability | Documents |',
      '|---|---|',
      ...rows,
      '',
    ].join('\n'),
  );
  return caps;
}

// ---- hand-written pages --------------------------------------------------

function copyPages() {
  const dest = path.join(OUT, 'docs');
  if (fs.existsSync(PAGES)) fs.cpSync(PAGES, dest, {recursive: true});
}

// ---- main ----------------------------------------------------------------

fs.rmSync(OUT, {recursive: true, force: true});
fs.mkdirSync(OUT, {recursive: true});
const adrs = renderAdrs();
const caps = renderSpecs();
copyPages();
console.log(`docs-generated: ${adrs.length} ADRs, ${caps.length} spec capabilities, hand-written pages copied`);

const problems = checkPublic(OUT);
if (problems.length) {
  console.error('\nThe site is public; these would publish private details:\n');
  for (const p of problems) console.error(`  ${p}`);
  console.error(
    '\nFix the source: docs-generated/docs/ comes from docs-site/docs/, ' +
      'decisions/ from docs/adrs/, specs/ from docs/openspec/specs/.',
  );
  process.exit(1);
}
