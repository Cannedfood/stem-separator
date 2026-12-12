import { defineConfig } from 'astro/config';

// A static page without client-side JavaScript. The stylesheet is inlined into the HTML, so
// the first response already holds everything needed to lay the page out; only the
// screenshots are separate requests.
//
// `base` is the folder the site is served from (https://aze.band/stems). Every address in the
// page starts with it, so the page works at /stems and at /stems/ alike: relative addresses
// would only resolve with the trailing slash. Hosting it somewhere else means changing `base`
// here; the dev server serves the page at http://localhost:4321/stems/.
export default defineConfig({
  base: '/stems/',
  compressHTML: true,
  build: { inlineStylesheets: 'always' },
  devToolbar: { enabled: false },
});
