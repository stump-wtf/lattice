import {themes as prismThemes} from 'prism-react-renderer';
import type {Config} from '@docusaurus/types';
import type * as Preset from '@docusaurus/preset-classic';

// The site is public and served from two hosts under the same path:
// GitHub Pages (https://stump-wtf.github.io/lattice/) and Gitea Pages
// (https://stump-wtf.pages.stump.rocks/lattice/). CI exports DOCS_URL for
// the host it builds for. `||`, not `??`: the shared Gitea workflow exports
// an empty string when no site_url is given, and that must fall back.
const PROJECT_TITLE = 'Lattice';
const PROJECT_TAGLINE =
  'Turns the OpenTelemetry traces an agent runtime emits into judged runs, candidate skills and experiments.';
const GITHUB_URL = 'https://github.com/stump-wtf/lattice';
const SITE_URL = process.env.DOCS_URL || 'https://stump-wtf.github.io';
const BASE_URL = '/lattice/';

const config: Config = {
  title: PROJECT_TITLE,
  tagline: PROJECT_TAGLINE,
  favicon: 'img/favicon.svg',

  future: {
    v4: true,
    // Matches stump.wtf/msgbrowse: the rspack/SWC bundler is a separate
    // dependency and change.
    faster: false,
  },

  url: SITE_URL,
  baseUrl: BASE_URL,

  organizationName: 'stump-wtf',
  projectName: 'lattice',

  onBrokenLinks: 'throw',
  // Default is 'warn', so a link to a heading that was renamed or removed
  // built a green site with a link that scrolled nowhere.
  onBrokenAnchors: 'throw',

  markdown: {
    format: 'detect',
    mermaid: true,
    hooks: {
      onBrokenMarkdownLinks: 'throw',
    },
  },

  themes: ['@docusaurus/theme-mermaid'],

  i18n: {
    defaultLocale: 'en',
    locales: ['en'],
  },

  presets: [
    [
      'classic',
      {
        docs: {
          // Rebuilt on every build by scripts/build-docs.js from
          // docs-site/docs/ (hand-written pages) and the repository's
          // docs/adrs/ and docs/openspec/specs/ (rendered, never copied by
          // hand). Gitignored. No editUrl: GitHub is a read-only mirror, so
          // an edit opened there would be thrown away.
          path: '../docs-generated',
          sidebarPath: './sidebars.ts',
          routeBasePath: '/',
        },
        blog: false,
        theme: {
          customCss: './src/css/custom.css',
        },
      } satisfies Preset.Options,
    ],
  ],

  themeConfig: {
    colorMode: {
      defaultMode: 'dark',
      respectPrefersColorScheme: true,
    },
    navbar: {
      title: PROJECT_TITLE,
      items: [
        {
          type: 'docSidebar',
          sidebarId: 'docsSidebar',
          position: 'left',
          label: 'Docs',
        },
        {
          type: 'docSidebar',
          sidebarId: 'decisionsSidebar',
          position: 'left',
          label: 'ADRs',
        },
        {
          type: 'docSidebar',
          sidebarId: 'specsSidebar',
          position: 'left',
          label: 'Specifications',
        },
        // The repository, not a Pages site: switchman publishes docs on
        // neither host, so https://stump-wtf.github.io/switchman/ is a 404.
        {
          href: 'https://github.com/stump-wtf/switchman',
          label: 'Switchman',
          position: 'right',
        },
        {
          href: GITHUB_URL,
          label: 'GitHub',
          position: 'right',
        },
      ],
    },
    footer: {
      style: 'dark',
      links: [
        {
          title: 'Documentation',
          items: [
            {label: 'Introduction', to: '/docs/intro'},
            {label: 'Reference', to: '/docs/reference'},
            {label: 'Operations', to: '/docs/ops'},
          ],
        },
        {
          title: 'Architecture',
          items: [
            {label: 'Architecture Decisions', to: '/decisions'},
            {label: 'Specifications', to: '/specs'},
          ],
        },
        {
          title: 'Project',
          items: [
            {label: 'GitHub', href: GITHUB_URL},
            {label: 'Switchman', href: 'https://github.com/stump-wtf/switchman'},
          ],
        },
      ],
      copyright: `Copyright ${new Date().getFullYear()} Lattice contributors. MIT licensed. Built with Docusaurus.`,
    },
    prism: {
      theme: prismThemes.github,
      darkTheme: prismThemes.dracula,
      additionalLanguages: ['rust', 'toml', 'bash', 'json'],
    },
  } satisfies Preset.ThemeConfig,
};

export default config;
