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
const paper = "#faf9f6";
const orange = "#ff8246";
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
const tile = svg(128, 128, "Wefti", `  <rect width="128" height="128" fill="#151516"/>
  <g transform="translate(12 12) scale(.8125)">\n${mark(paper, orange)}\n  </g>`);
for (const [name, size] of [["apple-touch-icon", 180], ["icon-192", 192], ["icon-512", 512], ["wefti-avatar-512", 512]]) {
  exportPng(name, tile, size);
}

for (const [name, width, height] of [["og-card", 1200, 630], ["social-preview", 1280, 640]]) {
  const card = svg(width, height, "Wefti. A CMake replacement in Rust.",
    `  <defs>
    <pattern id="weave" width="24" height="24" patternUnits="userSpaceOnUse">
      <path d="M0 12h24M12 0v24" stroke="${paper}" stroke-opacity=".045"/>
    </pattern>
    <linearGradient id="foil" x2="1" y2="1">
      <stop stop-color="#ffba82"/><stop offset=".55" stop-color="${orange}"/><stop offset="1" stop-color="#ea5a18"/>
    </linearGradient>
  </defs>
  <rect width="100%" height="100%" fill="#151516"/>
  <rect width="100%" height="100%" fill="url(#weave)"/>
  <g transform="translate(${(width - 1200) / 2} ${(height - 630) / 2})">
    <g font-family="${sans}" fill="${paper}">
      <text x="69" y="257" font-size="204" font-weight="700" letter-spacing="-10">wefti</text>
      <text x="78" y="344" font-size="46" font-weight="500" letter-spacing="-1.7">A CMake replacement in Rust.</text>
    </g>
    <g font-family="${mono}" font-size="25">
      <path d="M80 475H666" stroke="#faf9f6" stroke-opacity=".2"/>
      <text x="80" y="417" fill="#d2d1cd">cmake<tspan fill="${orange}"> · </tspan>ctest<tspan fill="${orange}"> · </tspan>cpack<tspan fill="${orange}"> · </tspan>ccmake</text>
      <text x="80" y="536" fill="${orange}">wefti.dev</text>
    </g>
    <g transform="translate(693 68) scale(3.83)">
${mark("url(#foil)", paper)}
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
