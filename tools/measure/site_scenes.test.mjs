import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { initScenes } from "../../site/scenes.js";

const data = JSON.parse(readFileSync(new URL("../../site/data/scenes.json", import.meta.url)));

function element() {
  return {
    dataset: {},
    children: [],
    append(child) { this.children.push(child); },
    querySelectorAll() { return this.children; },
    querySelector() { return element(); },
    closest() { return this; },
    contains(target) { return this.children.includes(target); },
    addEventListener(event, callback) { this[event] = callback; },
    setAttribute(name, value) { this[name] = value; },
    getAttribute(name) { return this[name]; }
  };
}

test("The preview keeps the selected count across failures, scenes and themes", async (t) => {
  const elements = new Map();
  const get = (id) => {
    if (!elements.has(id)) elements.set(id, element());
    return elements.get(id);
  };
  const doc = { ...element(), documentElement: element(), createElement: element, getElementById: get, querySelector: get };
  const canvas = get(".scene-player canvas");
  const paint = [];
  const context = {
    canvas,
    fillRect(...args) { paint.push(this.fillStyle, ...args); },
    fillText(...args) { paint.push(this.fillStyle, ...args); },
    beginPath() {}, arc() {}, fill() {}
  };
  canvas.getContext = () => context;
  let themeChanged;
  globalThis.window = { matchMedia: () => ({ matches: true, addEventListener() {} }) };
  globalThis.MutationObserver = class {
    constructor(callback) { themeChanged = callback; }
    observe() {}
  };
  t.after(() => {
    delete globalThis.window;
    delete globalThis.MutationObserver;
  });
  t.mock.method(globalThis, "fetch", async () => ({ ok: true, json: () => structuredClone(data) }));
  await initScenes(doc);
  const dial = get("scene-dial");
  const count = get("scene-count");
  const scrub = get("scrub");
  const failure = get("scene-error");
  assert.equal(dial.children.length, data.scenes.length);
  assert.equal(get("play-scene")["aria-label"], "Play animation");
  scrub.value = data.counts.indexOf(3);
  scrub.input();
  const selected = scrub.value;
  assert.equal(count.textContent, "Running 3/12");
  paint.length = 0;
  failure.click();
  const failed = paint.slice();
  assert.equal(count.textContent, "Failed 3/12");
  assert.equal(scrub.value, selected);
  assert.equal(scrub["aria-valuetext"], count.textContent);
  assert.match(canvas["aria-label"], /Failed 3\/12/);
  paint.length = 0;
  doc.documentElement.dataset.theme = "light";
  themeChanged();
  assert.notDeepEqual(paint, failed);
  assert.equal(count.textContent, "Failed 3/12");
  for (const button of dial.children) {
    dial.click({ target: button });
    assert.equal(get("#scene-command [data-line]").textContent, "WEFTI_PROGRESS=" + button.dataset.scene + " wefti build");
    assert.equal(count.textContent, "Failed 3/12");
    assert.equal(scrub.value, selected);
  }
  scrub.value = data.counts.indexOf(9);
  scrub.input();
  assert.equal(count.textContent, "Failed 9/12");
  failure.click();
  assert.equal(count.textContent, "Running 9/12");
  scrub.value = scrub.max;
  scrub.input();
  assert.equal(count.textContent, "Done 12/12");
  assert.ok(paint.includes("▾"));
});
