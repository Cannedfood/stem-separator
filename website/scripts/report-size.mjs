// Prints what a visitor downloads: the HTML (raw, gzip, brotli) and every other file in dist/.
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';
import { brotliCompressSync, gzipSync } from 'node:zlib';

const dist = new URL('../dist/', import.meta.url).pathname;
const files = [];
const walk = (dir) => {
  for (const name of readdirSync(dir)) {
    const path = join(dir, name);
    statSync(path).isDirectory() ? walk(path) : files.push(path);
  }
};
walk(dist);
const kb = (n) => (n / 1024).toFixed(1).padStart(7) + ' kB';
console.log('\nBundle:');
for (const path of files.sort()) {
  const data = readFileSync(path);
  const text = /\.(html|css|js|svg|txt|xml)$/.test(path);
  console.log(
    `  ${relative(dist, path).padEnd(44)} ${kb(data.length)}` +
      (text ? `  gzip ${kb(gzipSync(data).length)}  brotli ${kb(brotliCompressSync(data).length)}` : ''),
  );
}
