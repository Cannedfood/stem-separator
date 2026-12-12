// Everything that is likely to change without touching the layout.

export const site = {
  name: 'Stem Separator',
  tagline: 'Take any song apart, to sample, learn and play along.',
  description:
    'A free, open-source desktop app for musicians: split songs into drums, bass, vocals and more, to sample, learn a part or play along. Everything runs on your own computer.',
  source: 'https://github.com/Cannedfood/stem-separator',
  principles: 'https://github.com/Cannedfood/stem-separator/blob/main/PRINCIPLES.md',
  license: 'GPL-3.0-or-later',
};

/** The folder the site is served from, with a slash at both ends (`base` in astro.config.mjs). */
export const base = import.meta.env.BASE_URL.replace(/\/?$/, '/');

// The files `tools/publish.mjs --bundle` puts into `download/` next to the page, one per system
// and processor: `stem-separator-<os>-<arch>.<format>`, each built on a machine of that kind.
// Only the ones listed in `published` are there; the others are shown as not built yet.
const published = ['stem-separator-linux-x86_64.tar.gz'];

/** One download button: `label` names the processor it is for. */
function file(label: string, os: string, arch: string, format: string) {
  const name = `stem-separator-${os}-${arch}.${format}`;
  return { label, format, href: published.includes(name) ? `${base}download/${name}` : undefined };
}

export const downloads = [
  {
    os: 'Linux',
    needs: 'Any recent distribution',
    files: [file('x64', 'linux', 'x86_64', 'tar.gz'), file('ARM', 'linux', 'arm64', 'tar.gz')],
  },
  {
    os: 'Windows',
    needs: 'Windows 10 or 11',
    files: [file('x64', 'windows', 'x86_64', 'zip'), file('ARM', 'windows', 'arm64', 'zip')],
  },
  {
    os: 'macOS',
    needs: 'macOS 13 or later',
    files: [file('Apple Silicon', 'macos', 'arm64', 'tar.gz')],
  },
];

/** The stem colours of the app, used as accents. */
export const stems = ['#e5484d', '#f5a524', '#30a46c', '#3b8eed'];

/** The logo: four stems as bars. Inlined into the page and also used as the favicon. */
export const logoSvg =
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">` +
  [20, 12, 16, 8]
    .map((w, i) => `<rect x="2" y="${2.5 + i * 5}" width="${w}" height="4" rx="2" fill="${stems[i]}"/>`)
    .join('') +
  `</svg>`;

/** The core pieces the app is built on. They get a section of their own, not a footnote. */
export const credits = [
  {
    name: 'Demucs',
    href: 'https://github.com/adefossez/demucs',
    does: 'The models that separate a song into stems.',
    by: 'Meta AI Research',
    license: 'code MIT, model licence unclear',
  },
  {
    name: 'Beat This!',
    href: 'https://github.com/CPJKU/beat_this',
    does: 'The model that finds beats and downbeats.',
    by: 'Institute of Computational Perception, JKU Linz',
    license: 'MIT',
  },
  {
    name: 'Whisper',
    href: 'https://github.com/openai/whisper',
    does: 'The model that reads the lyrics from the vocals.',
    by: 'OpenAI',
    license: 'MIT',
  },
  {
    name: 'whisper.cpp',
    href: 'https://github.com/ggml-org/whisper.cpp',
    does: 'How the app reads long and sung passages with Whisper follows it.',
    by: 'Georgi Gerganov and contributors',
    license: 'MIT',
  },
  {
    name: 'ONNX Runtime',
    href: 'https://onnxruntime.ai',
    does: 'Runs all the models, on the CPU or any graphics card.',
    by: 'Microsoft',
    license: 'MIT',
  },
  {
    name: 'GPUI',
    href: 'https://www.gpui.rs',
    does: 'The user interface toolkit that keeps the app fast.',
    by: 'Zed Industries',
    license: 'Apache-2.0',
  },
];
