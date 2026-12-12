#!/usr/bin/env node
// Publishes the website to https://aze.band/stems/ (Bunny storage zone "aze-band", folder
// "stems"), uploading only what changed.
//
//   node tools/publish.mjs              build the website, then publish website/dist
//   node tools/publish.mjs --bundle     publish dist/site as tools/bundle.sh left it: the
//                                       website, the app download and the models
//   --skip-build                        publish website/dist as it is
//   --dry-run                           only print what would be uploaded and deleted
//   --purge                             purge the CDN cache even if nothing changed
//
// Needs Node.js 18 or later and nothing else, so it runs on Linux, macOS and Windows.
//
// What is uploaded: the storage API lists every remote file with its size and SHA-256. A
// local file whose size and SHA-256 match is skipped, so a model of several hundred megabytes
// is hashed locally (seconds) rather than sent again.
//
// What is deleted: a remote file that the local folder does not have, unless it is under
// models/ or download/. Those two folders are never deleted from: the website build does not
// produce them, the app downloads its models from there (older versions may ask for files a
// newer bundle no longer has), and each platform's app archive is built on another machine.
// Remove a file from them by hand in the Bunny dashboard. Everything else under stems/ is
// taken to belong to the website.
//
// After a run that changed something, the CDN's cache of https://aze.band/stems is purged, as
// the CDN otherwise keeps every address for up to 30 days. That needs a second secret, a scoped
// Bunny API key with the one permission "CDN Pull Zones: Purge"; without the file the script
// publishes and says that the purge is left to do. `--purge` purges even when nothing changed.
//
// The secrets, read at run time and never printed:
//   ~/.bunny-cdn/zone-password   the storage zone's password, sent only to storage.bunnycdn.com
//   ~/.bunny-cdn/purge-api-key   the scoped API key, sent only to api.bunny.net
//
// The rest of the storage zone is the band's website. Every request goes through remoteUrl(),
// which cannot produce an address outside stems/; the zone and the folder are constants on
// purpose, not options.
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createReadStream, existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { Readable } from 'node:stream';
import { fileURLToPath } from 'node:url';

const HOST = 'storage.bunnycdn.com';
const ROOT = '/aze-band/stems/';
const KEPT = ['models/', 'download/'];
const PARALLEL = 4;
// What is purged: the page without the trailing slash, and everything below it.
const PURGE = ['https://aze.band/stems', 'https://aze.band/stems/*'];
const secrets = join(homedir(), '.bunny-cdn');

const known = ['--bundle', '--skip-build', '--dry-run', '--purge'];
const args = process.argv.slice(2);
const unknown = args.filter((a) => !known.includes(a));
if (unknown.length) {
  console.error(`unknown option ${unknown.join(' ')}\nusage: node tools/publish.mjs [${known.join('] [')}]`);
  process.exit(2);
}
const [bundle, skipBuild, dryRun, forcePurge] = known.map((k) => args.includes(k));

const repo = fileURLToPath(new URL('..', import.meta.url));
const local = join(repo, bundle ? 'dist/site' : 'website/dist');

// The only place an address is made. `path` is relative to stems/; a folder ends in a slash.
function remoteUrl(path) {
  const parts = path === '' ? [] : path.split('/');
  if (path.endsWith('/')) parts.pop();
  if (parts.some((p) => p === '' || p === '.' || p === '..' || p.includes('\\'))) {
    throw new Error(`refusing remote path "${path}"`);
  }
  const url = new URL(
    `https://${HOST}${ROOT}${parts.map(encodeURIComponent).join('/')}${path.endsWith('/') ? '/' : ''}`,
  );
  if (url.host !== HOST || !url.pathname.startsWith(ROOT)) throw new Error(`refusing ${url}`);
  return url;
}

let key;
async function request(path, options = {}) {
  // redirect: 'error' so that the password can never follow a redirect to another host.
  const response = await fetch(remoteUrl(path), {
    ...options,
    redirect: 'error',
    headers: { AccessKey: key, ...options.headers },
  });
  if (!response.ok && !(options.method === undefined && response.status === 404)) {
    throw new Error(`${options.method ?? 'GET'} stems/${path}: HTTP ${response.status} ${await response.text()}`);
  }
  return response;
}

// Every remote file under `dir` (relative to stems/, '' or ending in a slash): path -> {size, sha256}.
async function listRemote(dir = '', found = new Map()) {
  const response = await request(dir, { headers: { Accept: 'application/json' } });
  if (response.status === 404) return found;
  for (const entry of await response.json()) {
    const path = dir + entry.ObjectName;
    if (entry.IsDirectory) await listRemote(path + '/', found);
    else found.set(path, { size: entry.Length, sha256: (entry.Checksum ?? '').toUpperCase() });
  }
  return found;
}

function listLocal(dir = '', found = new Map()) {
  for (const name of readdirSync(join(local, dir)).sort()) {
    const path = dir + name;
    const stat = statSync(join(local, path));
    if (stat.isDirectory()) listLocal(path + '/', found);
    else found.set(path, { size: stat.size });
  }
  return found;
}

async function sha256(path) {
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(join(local, path))) hash.update(chunk);
  return hash.digest('hex').toUpperCase();
}

const size = (n) =>
  n < 1024 * 1024 ? `${(n / 1024).toFixed(1)} kB` : `${(n / 1024 / 1024).toFixed(1)} MB`;

async function inParallel(items, work) {
  const queue = [...items];
  await Promise.all(
    Array.from({ length: PARALLEL }, async () => {
      for (let item; (item = queue.shift()); ) await work(item);
    }),
  );
}

if (!bundle && !skipBuild) {
  for (const command of ['npm ci', 'npm run build']) {
    // Through the shell, because npm is a .cmd file on Windows.
    const run = spawnSync(command, { cwd: join(repo, 'website'), stdio: 'inherit', shell: true });
    if (run.status !== 0) process.exit(run.status ?? 1);
  }
}
if (!existsSync(join(local, 'index.html'))) {
  console.error(`${local} has no index.html; ${bundle ? 'run tools/bundle.sh first' : 'the build is missing'}`);
  process.exit(1);
}
try {
  key = readFileSync(join(secrets, 'zone-password'), 'utf8').trim();
} catch {
  console.error('the storage password is expected in ~/.bunny-cdn/zone-password');
  process.exit(1);
}

const localFiles = listLocal();
const remoteFiles = await listRemote();

const upload = [];
let unchanged = 0;
let unchangedBytes = 0;
for (const [path, file] of localFiles) {
  const remote = remoteFiles.get(path);
  file.sha256 = await sha256(path);
  if (remote && remote.size === file.size && remote.sha256 === file.sha256) {
    unchanged += 1;
    unchangedBytes += file.size;
  } else {
    upload.push({ path, ...file, why: remote ? 'changed' : 'new' });
  }
}
// The page last, so that it never points at pictures that are not there yet.
upload.sort((a, b) => a.path.endsWith('.html') - b.path.endsWith('.html'));

const remoteOnly = [...remoteFiles.keys()].filter((path) => !localFiles.has(path));
const remove = remoteOnly.filter((path) => !KEPT.some((dir) => path.startsWith(dir)));
const kept = remoteOnly.length - remove.length;

const did = dryRun ? 'would upload' : 'uploaded';
await inParallel(upload, async (file) => {
  if (!dryRun) {
    await request(file.path, {
      method: 'PUT',
      body: Readable.toWeb(createReadStream(join(local, file.path))),
      duplex: 'half',
      // The storage refuses the upload if what arrived does not have this checksum.
      headers: {
        Checksum: file.sha256,
        'Content-Type': 'application/octet-stream',
        'Content-Length': String(file.size),
      },
    });
  }
  console.log(`${did} ${file.path} (${file.why}, ${size(file.size)})`);
});
// Old files go only after the new page is up, and one file at a time: never a folder.
for (const path of remove) {
  if (!dryRun) await request(path, { method: 'DELETE' });
  console.log(`${dryRun ? 'would delete' : 'deleted'} ${path}`);
}

const sent = upload.reduce((sum, file) => sum + file.size, 0);
console.log(
  `\n${did} ${upload.length} (${size(sent)}), unchanged ${unchanged} (${size(unchangedBytes)}), ` +
    `${dryRun ? 'would delete' : 'deleted'} ${remove.length}` +
    (kept ? `, left ${kept} remote-only under ${KEPT.join(' and ')}` : ''),
);

if (forcePurge || upload.length + remove.length) {
  let purgeKey;
  try {
    purgeKey = readFileSync(join(secrets, 'purge-api-key'), 'utf8').trim();
  } catch {
    console.log(
      `No ~/.bunny-cdn/purge-api-key: visitors may get the old files for up to 30 days. Purge ${PURGE[1]} in the Bunny dashboard.`,
    );
  }
  if (purgeKey && dryRun) console.log(`would purge ${PURGE.join(' and ')}`);
  else if (purgeKey) {
    for (const url of PURGE) {
      const response = await fetch(`https://api.bunny.net/purge?${new URLSearchParams({ url })}`, {
        method: 'POST',
        redirect: 'error',
        headers: { AccessKey: purgeKey },
      });
      if (!response.ok) {
        console.error(`purging ${url} failed: HTTP ${response.status} ${await response.text()}`);
        process.exitCode = 1;
      } else console.log(`purged ${url}`);
    }
  }
}
