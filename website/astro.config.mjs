import { defineConfig } from 'astro/config';

// A static page without client-side JavaScript. The stylesheet is inlined into the HTML, so
// the first response already holds everything needed to lay the page out; only the
// screenshots are separate requests.
export default defineConfig({
  compressHTML: true,
  build: { inlineStylesheets: 'always' },
  devToolbar: { enabled: false },
});
