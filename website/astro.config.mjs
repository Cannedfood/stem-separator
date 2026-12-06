import { readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'astro/config';

// Astro writes root-absolute URLs (`/_astro/...`), which break when the site is served from a
// subfolder such as https://example.com/stems/. The site is a single page at the root of its
// folder, so after the build every such URL is made relative. Relative URLs only resolve into
// the folder when its address ends in a slash, so the host has to redirect `/stems` to `/stems/`.
const relativeUrls = {
  name: 'relative-urls',
  hooks: {
    'astro:build:done': ({ dir }) => {
      const file = fileURLToPath(new URL('index.html', dir));
      const html = readFileSync(file, 'utf8')
        .replaceAll('/_astro/', '_astro/')
        .replaceAll('href="/"', 'href="./"');
      writeFileSync(file, html);
    },
  },
};

// A static page without client-side JavaScript. The stylesheet is inlined into the HTML, so
// the first response already holds everything needed to lay the page out; only the
// screenshots are separate requests.
export default defineConfig({
  compressHTML: true,
  build: { inlineStylesheets: 'always' },
  devToolbar: { enabled: false },
  integrations: [relativeUrls],
});
