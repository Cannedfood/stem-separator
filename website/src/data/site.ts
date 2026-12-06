// Everything that is likely to change without touching the layout.

export const site = {
  name: 'Stem Separator',
  tagline: 'Take any song apart, to sample, learn and play along.',
  description:
    'A free, open-source desktop app for musicians: split songs into drums, bass, vocals and more, to sample, learn a part or play along. Everything runs on your own computer.',
  // TODO: the public repository, once there is one.
  source: '#',
  license: 'GPL-3.0-or-later',
};

// TODO: none of these files exist yet. Point `href` at the release files once there are builds.
const release = '/download';

export const downloads = [
  {
    os: 'Linux',
    needs: 'x86-64, any recent distribution',
    files: [
      { label: 'AppImage (portable)', href: `${release}/stem-separator-x86_64.AppImage` },
      { label: 'Flatpak', href: `${release}/stem-separator.flatpak` },
    ],
  },
  {
    os: 'Windows',
    needs: 'Windows 10 or 11, 64-bit',
    files: [
      { label: 'Installer (.exe)', href: `${release}/stem-separator-setup-x64.exe` },
      { label: 'Portable (.zip)', href: `${release}/stem-separator-x64.zip` },
    ],
  },
  {
    os: 'macOS',
    needs: 'Apple Silicon, macOS 13 or later',
    files: [{ label: 'Disk image (.dmg)', href: `${release}/stem-separator-arm64.dmg` }],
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
    href: 'https://github.com/facebookresearch/demucs',
    does: 'The models that separate a song into stems.',
    by: 'Meta AI Research',
    license: 'MIT',
  },
  {
    name: 'Beat This!',
    href: 'https://github.com/CPJKU/beat_this',
    does: 'The model that finds beats and downbeats.',
    by: 'Institute of Computational Perception, JKU Linz',
    license: 'MIT',
  },
  {
    name: 'ONNX Runtime',
    href: 'https://onnxruntime.ai',
    does: 'Runs both models, on the CPU or any graphics card.',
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
