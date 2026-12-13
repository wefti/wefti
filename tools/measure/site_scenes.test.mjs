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
    removeAttribute(name) { delete this[name]; },
    getAttribute(name) { return this[name]; }
  };
}

function preview(t, { reduced = true, available = true } = {}) {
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
  const preference = { ...element(), matches: reduced };
  globalThis.window = { matchMedia: () => preference };
  globalThis.MutationObserver = class {
    constructor(callback) { doc.themeChanged = callback; }
    observe() {}
  };
  globalThis.IntersectionObserver = window.IntersectionObserver = class {
    constructor(callback) { this.callback = callback; }
    observe(target) { target.visible = isIntersecting => this.callback([{ isIntersecting }]); }
    disconnect() {}
  };
  t.after(() => {
    delete globalThis.window;
    delete globalThis.MutationObserver;
    delete globalThis.IntersectionObserver;
  });
  const request = t.mock.method(globalThis, "fetch", async () => ({ ok: available, json: () => structuredClone(data) }));
  const terminal = get("terminal");
  terminal.setAttribute("data-static", "");
  initScenes(doc);
  return { get, doc, terminal, preference, request, canvas, paint };
}

test("The preview keeps the selected count across failures, scenes and themes", async (t) => {
  const { get, doc, terminal, canvas, paint } = preview(t);
  await terminal.visible(true);
  canvas.visible(true);
  const dial = get("scene-dial");
  const count = get("scene-count");
  const scrub = get("scrub");
  const failure = get("scene-error");
  assert.equal(dial.children.length, data.scenes.length);
  assert.equal(dial.children.find(item => item["aria-pressed"] === "true").dataset.scene, "weaver");
  assert.equal(get("terminal")["data-static"], undefined);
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
  doc.themeChanged();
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

test("The preview plays once and pauses outside the viewport or in a hidden tab", async (t) => {
  const { get, doc, terminal, preference, request, canvas } = preview(t, { reduced: false });
  const timers = new Set();
  t.mock.method(globalThis, "setInterval", (callback, interval) => {
    assert.equal(interval, data.tickMs);
    timers.add(callback);
    return callback;
  });
  t.mock.method(globalThis, "clearInterval", callback => timers.delete(callback));
  await terminal.visible(false);
  assert.equal(request.mock.callCount(), 0);
  await terminal.visible(true);
  assert.equal(timers.size, 0);
  canvas.visible(true);
  assert.equal(timers.size, 1);
  const scrub = get("scrub");
  const start = scrub.value;
  for (const tick of timers) tick();
  assert.equal(scrub.value, start + 1);
  canvas.visible(false);
  assert.equal(timers.size, 0);
  doc.hidden = true;
  canvas.visible(true);
  assert.equal(timers.size, 0);
  doc.hidden = false;
  doc.visibilitychange();
  assert.equal(scrub.value, start + 1);
  for (let i = 0; i < data.counts.length; ++i) {
    for (const tick of timers) tick();
  }
  assert.equal(get("scene-count").textContent, "Done 12/12");
  assert.equal(timers.size, 0);
  get("play-scene").click();
  assert.equal(scrub.value, 0);
  assert.equal(timers.size, 1);
  preference.matches = true;
  preference.change();
  assert.equal(timers.size, 0);
  assert.equal(get("play-scene")["aria-label"], "Play animation");
});

test("The static command remains available if the scene data cannot load", async t => {
  const { get, terminal } = preview(t, { available: false });
  await terminal.visible(true);
  assert.equal(terminal["data-static"], "");
  assert.equal(get("scene-dial").children.length, 0);
});
