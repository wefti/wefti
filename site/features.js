/* wefti feature map. MIT OR Apache-2.0. */

import { prefersReducedMotion } from "./motion.js";
import { spring } from "./physics.js";

// The graph uses a 520 x 520 view box with the hub at its centre. Each slot
// holds a node centre, the wire from the hub, a side branch, and the end dot
// of that branch. Wires start and end under the hub and node fills, so that
// the parallax layers can move apart without a gap.
const SLOTS = [
  { x: 260, y: 56, wire: "M272 218V172L260 160V78", branch: "M260 124H286", dot: [286, 124] },
  { x: 432, y: 160, wire: "M296 218V184L320 160H410", branch: "M360 160V132L372 120", dot: [372, 120] },
  { x: 432, y: 360, wire: "M296 302V336L320 360H410", branch: "M372 360V384L384 396", dot: [384, 396] },
  { x: 260, y: 464, wire: "M248 302V348L260 360V442", branch: "M260 396H234", dot: [234, 396] },
  { x: 88, y: 360, wire: "M224 302V336L200 360H110", branch: "M160 360V388L148 400", dot: [148, 400] },
  { x: 88, y: 160, wire: "M224 218V184L200 160H110", branch: "M148 160V136L136 124", dot: [136, 124] }
];

// Line pictograms on a 24-unit grid, keyed by the link ID.
const GLYPHS = {
  "feature-cache": '<ellipse cx="12" cy="6" rx="7" ry="2.6"/><path d="M5 6v6c0 1.4 3.1 2.6 7 2.6s7-1.2 7-2.6V6M5 12v6c0 1.4 3.1 2.6 7 2.6s7-1.2 7-2.6v-6"/>',
  "feature-test": '<path d="M9.5 3.5h5m-4 0v5.2l-5.3 9.1a1.8 1.8 0 0 0 1.6 2.7h10.4a1.8 1.8 0 0 0 1.6-2.7l-5.3-9.1V3.5M7.6 14h8.8"/>',
  "feature-cpack": '<path d="M12 3.2l7.6 4.2v9.2L12 20.8l-7.6-4.2V7.4zM4.4 7.4l7.6 4.2 7.6-4.2M12 11.6v9.2M8.2 5.3l7.6 4.2"/>',
  "feature-lsp": '<path d="M8.5 4.5c-1.9 0-2.8.9-2.8 2.6v2.4c0 1.2-.6 2-1.9 2.5 1.3.5 1.9 1.3 1.9 2.5v2.4c0 1.7.9 2.6 2.8 2.6m7-15c1.9 0 2.8.9 2.8 2.6v2.4c0 1.2.6 2 1.9 2.5-1.3.5-1.9 1.3-1.9 2.5v2.4c0 1.7-.9 2.6-2.8 2.6M12 8.8v6.4"/>',
  "feature-audit": '<path d="M12 3.2l7 2.8v5.2c0 4.4-2.9 7.7-7 9.6-4.1-1.9-7-5.2-7-9.6V6zM8.8 12.2l2.2 2.2 4.2-4.4"/>',
  "feature-verify": '<path d="M4.5 6.5l1.4 1.4 2.7-2.7m-4.1 7.3l1.4 1.4 2.7-2.7m-4.1 7.3l1.4 1.4 2.7-2.7M11.5 6.6h8m-8 6h8m-8 6h5"/>'
};
const FALLBACK_GLYPH = '<circle cx="12" cy="12" r="3.5"/>';

const PINS = [224, 236, 248, 260, 272, 284, 296];
const CORNERS = [[20, 20], [500, 20], [20, 500], [500, 500]];

function graphMarkup(ids) {
  const pins = PINS.map((p) => `M${p} 204v-7M${p} 316v7M204 ${p}h-7M316 ${p}h7`).join("");
  const crops = CORNERS.map(([x, y]) => `<path d="M${x - 12} ${y}h24M${x} ${y - 12}v24"/><circle cx="${x}" cy="${y}" r="5.5"/>`).join("");
  const links = ids.map((_, i) => {
    const slot = SLOTS[i];
    return `<g class="fm-link" style="--k:${i}">`
      + `<path class="fm-wire" d="${slot.wire}" pathLength="100"/>`
      + `<path class="fm-wire" d="${slot.branch}" pathLength="100"/>`
      + `<circle class="fm-dot" cx="${slot.dot[0]}" cy="${slot.dot[1]}" r="2.4"/>`
      + `<path class="fm-flow" d="${slot.wire}" pathLength="100"/>`
      + `<path class="fm-lit" d="${slot.wire}" pathLength="100"/>`
      + "</g>";
  }).join("");
  const nodes = ids.map((id, i) => {
    const slot = SLOTS[i];
    const left = slot.x < 260;
    return `<g class="fm-node" transform="translate(${slot.x} ${slot.y})">`
      + `<g class="fm-node-body"><g class="fm-node-in" style="--k:${i}">`
      + '<circle class="fm-halo" r="37"/><circle class="fm-ring" r="30"/>'
      + `<g class="fm-glyph" transform="translate(-13.8 -13.8) scale(1.15)">${GLYPHS[id] || FALLBACK_GLYPH}</g>`
      + '<a tabindex="-1" focusable="false"><circle class="fm-hit" r="40"/></a>'
      + "</g></g>"
      + `<text class="fm-num" x="${left ? -40 : 40}" y="-26" text-anchor="${left ? "end" : "start"}">${String(i + 1).padStart(2, "0")}</text>`
      + "</g>";
  }).join("");
  return '<svg viewBox="0 0 520 520" fill="none" stroke-linecap="round" stroke-linejoin="round" focusable="false">'
    + `<g class="fm-back"><circle class="fm-guide" cx="260" cy="260" r="150"/><circle class="fm-guide" cx="260" cy="260" r="236"/><g class="fm-crop">${crops}</g></g>`
    + `<g class="fm-links"><path class="fm-wire fm-stub" d="M302 260H352L364 248H378M218 260H168L156 272H142" pathLength="100"/><circle class="fm-dot" cx="378" cy="248" r="2.4"/><circle class="fm-dot" cx="142" cy="272" r="2.4"/>${links}</g>`
    + `<g class="fm-nodes">${nodes}</g>`
    + '<g class="fm-hub"><g class="fm-hub-in">'
    + `<path class="fm-pins" d="${pins}"/>`
    + '<rect class="fm-hub-frame" x="204" y="204" width="112" height="112" rx="18"/>'
    + '<rect class="fm-hub-inner" x="213" y="213" width="94" height="94" rx="11"/>'
    + '<image class="mark-dark" href="./assets/wefti-mark-dark.svg" x="226" y="226" width="68" height="68"/>'
    + '<image class="mark-light" href="./assets/wefti-mark-light.svg" x="226" y="226" width="68" height="68"/>'
    + "</g></g></svg>";
}

export function initFeatures(doc) {
  const root = doc?.getElementById?.("feature-map");
  const graph = root?.querySelector(".feature-graph");
  const list = root?.querySelector(".feature-list");
  if (!graph || !list) return;
  const links = [...list.querySelectorAll("a")].slice(0, SLOTS.length);
  if (!links.length) return;

  graph.innerHTML = graphMarkup(links.map((a) => a.id));
  const svg = graph.querySelector("svg");
  const layers = ["back", "links", "nodes", "hub"].map((name) => svg.querySelector(".fm-" + name));
  const wires = [...svg.querySelectorAll(".fm-link")];
  const nodes = [...svg.querySelectorAll(".fm-node")];
  const bodies = nodes.map((node) => node.querySelector(".fm-node-body"));
  const lits = wires.map((wire) => wire.querySelector(".fm-lit"));
  const rest = links.map(() => 0);

  // Each layer moves by its own depth, so the pointer tilts the drawing.
  // The last two coordinates pull the hub towards the selected node.
  const depth = [3, 7, 10, 12];
  const drift = [0, 0, 0, 0];
  const tilt = spring(drift.slice(), ([x, y, hx, hy]) => {
    layers.forEach((layer, i) => {
      const pull = i === 3 ? 1 : 0;
      layer.setAttribute("transform", `translate(${(x * depth[i] + hx * pull).toFixed(2)} ${(y * depth[i] + hy * pull).toFixed(2)})`);
    });
  }, 2.6, .62);
  const pop = spring(links.map(() => 1), (scales) => {
    scales.forEach((s, i) => bodies[i].setAttribute("transform", `scale(${s.toFixed(4)})`));
  }, 4.2, .48);
  const glow = spring(rest.slice(), (progress) => {
    progress.forEach((p, i) => { lits[i].style.strokeDashoffset = String(100 - 100 * Math.min(1, Math.max(0, p))); });
  }, 2.5, .86);

  let hovered = -1;
  let focused = -1;
  let active = -1;

  // The selected node grows. A pressed node sinks and springs back on release.
  function press(pressed, kick) {
    pop.move(
      links.map((_, i) => i === pressed ? .92 : i === active ? 1.1 : 1),
      links.map((_, i) => i === (pressed >= 0 ? pressed : active) ? kick : 0)
    );
  }

  function select(index) {
    if (index === active) return;
    active = index;
    root.classList.toggle("has-active", index >= 0);
    links.forEach((a, i) => a.classList.toggle("is-active", i === index));
    nodes.forEach((node, i) => node.classList.toggle("is-active", i === index));
    wires.forEach((wire, i) => wire.classList.toggle("is-active", i === index));
    glow.move(links.map((_, i) => i === index ? 1 : 0));
    press(-1, 1.8);
    const slot = SLOTS[index];
    drift[2] = slot ? (slot.x - 260) / 68 : 0;
    drift[3] = slot ? (slot.y - 260) / 68 : 0;
    tilt.move(drift.slice());
  }
  const sync = () => select(hovered >= 0 ? hovered : focused);

  list.addEventListener("pointerover", (event) => {
    hovered = links.indexOf(event.target.closest?.("a"));
    sync();
  });
  list.addEventListener("pointerleave", () => { hovered = -1; sync(); });
  list.addEventListener("focusin", (event) => {
    hovered = -1;
    focused = links.indexOf(event.target);
    sync();
  });
  list.addEventListener("focusout", (event) => {
    if (!list.contains(event.relatedTarget)) { focused = -1; sync(); }
  });

  nodes.forEach((node, i) => {
    const hit = node.querySelector(".fm-hit");
    hit.addEventListener("pointerenter", () => { hovered = i; sync(); });
    hit.addEventListener("pointerleave", () => { hovered = -1; sync(); });
    hit.addEventListener("pointerdown", (event) => { if (event.button === 0) press(i, -1.2); });
    hit.addEventListener("pointerup", () => press(-1, 2.4));
    hit.addEventListener("pointercancel", () => press(-1, 0));
    hit.parentElement.setAttribute("href", links[i].getAttribute("href"));
  });

  graph.addEventListener("pointermove", (event) => {
    if (event.pointerType === "touch" || prefersReducedMotion()) return;
    const box = graph.getBoundingClientRect();
    if (!box.width || !box.height) return;
    drift[0] = Math.max(-1, Math.min(1, (event.clientX - box.left) / box.width * 2 - 1));
    drift[1] = Math.max(-1, Math.min(1, (event.clientY - box.top) / box.height * 2 - 1));
    tilt.move(drift.slice());
  }, { passive: true });
  graph.addEventListener("pointerleave", () => {
    drift[0] = drift[1] = 0;
    tilt.move(drift.slice());
  });

  root.classList.add("is-live");
  const reveal = () => root.classList.add("is-in");
  if (prefersReducedMotion() || typeof IntersectionObserver !== "function") {
    reveal();
    return;
  }
  new IntersectionObserver((entries) => {
    for (const entry of entries) {
      if (entry.isIntersecting) reveal();
      root.toggleAttribute("data-sleep", !entry.isIntersecting);
    }
  }, { threshold: .2 }).observe(graph);
}
