// SPDX-License-Identifier: MIT OR Apache-2.0
// Use the same nest geometry as the terminal artwork in tools/gen/gen_motion_art.py.
import { execFileSync } from "node:child_process";
import { copyFileSync, readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const here = name => new URL(name, import.meta.url);
const source = readFileSync(here("wefti-mark-light.svg"), "utf8");
const outline = source.match(/ d="([^"]+)"/)[1];
const parts = outline.match(/M[^M]+/g);
if (parts.length !== 21) throw new Error("Check the paths for the bird and the leaves.");
const shape = (...indices) => indices.map(i => parts[i]).join("");
const graphite = "#1c1c1b";
const background = "#151516";
const paper = "#faf9f6";
const orange = "#ff8246";
const thread = "#ff601b";
const copper = "#cf4d0c";
const sans = "Helvetica Neue, Helvetica, Arial, sans-serif";
const mono = "Menlo, Consolas, monospace";

function svg(width, height, label, content) {
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${width} ${height}" width="${width}" height="${height}" role="img" aria-label="${label}">
  <title>${label}</title>
${content}
</svg>
`;
}

function mark(ink, accent) {
  return `  <path fill="${ink}" fill-rule="evenodd" d="${outline}"/>
  <path fill="${accent}" fill-rule="evenodd" d="${shape(1, 9, 11, 12, 17, 18)}"/>`;
}

function exportPng(name, artwork, size) {
  const dimensions = size ? ["-w", String(size), "-h", String(size)] : [];
  execFileSync("rsvg-convert", [...dimensions, "-o", fileURLToPath(here(name + ".png"))], { input: artwork });
}

for (const [mode, ink, accent] of [["light", graphite, copper], ["dark", paper, orange]]) {
  const bird = mark(ink, accent);
  writeFileSync(here(`wefti-mark-${mode}.svg`), svg(128, 128, "Wefti", bird));
  writeFileSync(here(`wefti-wordmark-${mode}.svg`), svg(250, 88, "Wefti",
    `  <g transform="translate(0 4) scale(.625)">\n${bird}\n  </g>
  <text x="80" y="68" fill="${ink}" font-family="${sans}" font-size="74" font-weight="700" letter-spacing="-3.4">wefti</text>`));
}

const adaptive = `  <style>
    @media (prefers-color-scheme: dark) {
      path:first-of-type { fill: ${paper}; }
      path:last-of-type { fill: ${orange}; }
    }
  </style>
${mark(graphite, copper)}`;
writeFileSync(here("wefti-mark.svg"), svg(128, 128, "Wefti", adaptive));
const favicon = svg(128, 128, "Wefti", `  <g transform="translate(-4 -4) scale(1.0625)">\n${adaptive}\n  </g>`);
writeFileSync(here("favicon.svg"), favicon);
exportPng("favicon-32x32", favicon, 32);

const transparent = svg(128, 128, "Wefti", `  <path fill="${paper}" d="${parts[0]}"/>\n${mark(graphite, copper)}`);
for (const size of [128, 256, 512]) exportPng("wefti-mark-" + size, transparent, size);
const tile = svg(128, 128, "Wefti", `  <rect width="128" height="128" fill="${background}"/>
  <g transform="translate(12 12) scale(.8125)">\n${mark(paper, orange)}\n  </g>`);
for (const [name, size] of [["apple-touch-icon", 180], ["icon-192", 192], ["icon-512", 512], ["wefti-avatar-512", 512]]) {
  exportPng(name, tile, size);
}

for (const [name, width, height] of [["og-card", 1200, 630], ["social-preview", 1280, 640]]) {
  // Center the artwork at the card width. Extend the curves past both edges of the taller OG card.
  const scale = width / 1280;
  const top = (height - 640 * scale) / 2;
  const card = svg(width, height, "Wefti. A CMake replacement in Rust.",
    `  <rect width="100%" height="100%" fill="${background}"/>
  <g transform="translate(0 ${top}) scale(${scale})">
    <path d="M625 -51 C1136 213 496 415 914 692" fill="none" stroke="${thread}" stroke-width="44"/>
    <path d="M902 -20 C530 214 1020 420 688 660 H1280 V-20Z" fill="${paper}"/>
    <g font-family="${sans}" fill="${paper}">
      <text x="94" y="292" font-size="248" font-weight="700" letter-spacing="-7.5">wefti</text>
      <text x="96" y="390" font-size="45" font-weight="500" letter-spacing="-1.6">A CMake replacement in Rust.</text>
    </g>
    <text x="96" y="514" font-family="${mono}" font-size="36" fill="${orange}">wefti.dev</text>
    <g transform="translate(780 80) scale(3.75)">
${mark(background, thread)}
    </g>
  </g>`);
  writeFileSync(here(name + ".svg"), card);
  exportPng(name, card);
}

for (const name of ["apple-touch-icon.png", "favicon-32x32.png", "favicon.svg", "icon-192.png", "icon-512.png",
  "wefti-mark-512.png", "wefti-mark-dark.svg", "wefti-mark-light.svg", "og-card.png", "og-card.svg",
  "social-preview.png", "social-preview.svg"]) {
  copyFileSync(here(name), here("../../site/assets/" + name));
}
