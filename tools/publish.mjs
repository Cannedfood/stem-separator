#!/usr/bin/env node
// Publishes the website to https://aze.band/stems/ (Bunny storage zone "aze-band", folder
// "stems"), uploading only what changed.
//
//   node tools/publish.mjs              take the website's screenshots anew, build the
//                                       website, then publish website/dist
//   node tools/publish.mjs --bundle     also build the app and publish it with the website:
//                                       dist/site is put together from the website, the
//                                       app download (the executable and the shared
//                                       libraries it needs, as an archive for this
//                                       machine's system) and the models in ./models
//                                       (tools/export/fetch-models.sh makes them)
//   --skip-build                        do not build and take no screenshots: publish
//                                       website/dist, or dist/site, as it is
//   --dry-run                           only print what would be uploaded and deleted
//   --purge                             purge the CDN cache even if nothing changed
//
// Needs Node.js 18 or later and nothing else, so it runs on Linux, macOS and Windows.
//
// A run that finds nothing changed is meant to take seconds: the website's packages are
// installed only when website/package-lock.json changed, and the build converts only the
// pictures that changed (website/.cache keeps the others).
//
// The app is built as every build of this checkout is: with the project's own ONNX Runtime
// (onnxruntime/lib, which tools/onnxruntime/build.sh makes), unless that was turned
// off in .cargo/config.toml. With it, the archive holds the executable alone.
//
// The screenshots (website/src/assets/*.png) are taken from the app as this checkout builds
// it, by tools/screenshots.sh, so the website never shows an older app than it offers. That
// script runs on Linux only and needs sway, grim, wtype and ImageMagick: elsewhere, or
// without them, the pictures that are checked in are published and the script says so. A
// picture that changed is a changed file in the working tree, to be committed.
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
import {
  copyFileSync,
  cpSync,
  createReadStream,
  existsSync,
  linkSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { homedir, tmpdir } from 'node:os';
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

// Runs a command and ends the script if it fails. Through the shell, because npm is a .cmd
// file on Windows.
function run(command, cwd = repo) {
  const result = spawnSync(command, { cwd, stdio: 'inherit', shell: true });
  if (result.status !== 0) process.exit(result.status ?? 1);
}

// Takes the website's screenshots anew where that is possible (see the top of this file).
function takeScreenshots() {
  const keeping = 'publishing the screenshots that are in website/src/assets';
  if (process.platform !== 'linux') {
    console.log(`screenshots are only taken on Linux: ${keeping}`);
    return;
  }
  const result = spawnSync('tools/screenshots.sh', { cwd: repo, stdio: 'inherit' });
  // 3: a tool the script needs is not installed, which it has said.
  if (result.status === 3) console.log(`no screenshots taken: ${keeping}`);
  else if (result.status !== 0) process.exit(result.status ?? 1);
}

// Installs what the website is built with, unless that is there already: `npm ci` deletes
// node_modules and puts it back, so it is only run when package-lock.json is not the one
// node_modules was installed from.
function installPackages() {
  const website = join(repo, 'website');
  const stamp = join(website, 'node_modules/.installed-from');
  const lock = createHash('sha256').update(readFileSync(join(website, 'package-lock.json'))).digest('hex');
  if (existsSync(stamp) && readFileSync(stamp, 'utf8') === lock) return;
  run('npm ci', website);
  writeFileSync(stamp, lock);
}

// Puts dist/site together: the website, download/<archive> with the app, and models/.
function bundleSite() {
  const os = { linux: 'linux', darwin: 'macos', win32: 'windows' }[process.platform];
  if (!os) throw new Error(`no app download for ${process.platform}`);
  const arch = { x64: 'x86_64', arm64: 'arm64' }[process.arch] ?? process.arch;
  const release = join(repo, 'target/release');
  const exe = os === 'windows' ? 'stem.exe' : 'stem';

  rmSync(local, { recursive: true, force: true });
  mkdirSync(join(local, 'download'), { recursive: true });
  cpSync(join(repo, 'website/dist'), local, { recursive: true });

  // Only the app: the executable and the shared libraries next to it (the GPU runtime).
  // Links are followed, as the libraries are links into a cache.
  const staging = mkdtempSync(join(tmpdir(), 'stem-separator-'));
  try {
    const app = join(staging, 'stem-separator');
    mkdirSync(app);
    // With the project's own ONNX Runtime there are none to take: what lies in the folder
    // then is left from other builds.
    const libraries = ownRuntime
      ? []
      : readdirSync(release).filter((name) => /\.(so(\.[\d.]+)?|dylib|dll)$/.test(name));
    for (const name of [exe, ...libraries]) {
      copyFileSync(join(release, name), join(app, name));
    }
    const archive = `stem-separator-${os}-${arch}.${os === 'windows' ? 'zip' : 'tar.gz'}`;
    // tar is there on all three systems; on Windows it writes a zip with -a.
    const flags = os === 'windows' ? '-a -cf' : '-czf';
    run(`tar ${flags} "${join(local, 'download', archive)}" -C "${staging}" stem-separator`);
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }

  // The models, but not models/reference (data for tests). Hard links where that works:
  // they are over a gigabyte.
  const models = join(repo, 'models');
  if (existsSync(models)) {
    mkdirSync(join(local, 'models'));
    for (const name of readdirSync(models)) {
      if (name === 'reference') continue;
      const [from, to] = [join(models, name), join(local, 'models', name)];
      try {
        linkSync(from, to);
      } catch {
        cpSync(from, to, { recursive: true });
      }
    }
  } else {
    console.log('no ./models: publishing without them (the ones already published stay)');
  }
}

// Whether the app links the project's own ONNX Runtime: .cargo/config.toml says so.
const ownRuntime = /^ORT_LIB_LOCATION\s*=/m.test(readFileSync(join(repo, '.cargo/config.toml'), 'utf8'));

if (!skipBuild) {
  if (bundle) {
    run('cargo build --release -p stem-app');
  }
  takeScreenshots();
  installPackages();
  run('npm run build', join(repo, 'website'));
  if (bundle) bundleSite();
}
if (!existsSync(join(local, 'index.html'))) {
  console.error(`${local} has no index.html: run without --skip-build`);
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
