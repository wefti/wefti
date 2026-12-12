import assert from "node:assert/strict";
import { test } from "node:test";
import { spring } from "../../site/physics.js";

function display(t, reduced = false) {
  let time = 0;
  let pending;
  globalThis.window = { matchMedia: () => ({ matches: reduced }) };
  globalThis.document = { hidden: false };
  t.mock.method(performance, "now", () => time);
  globalThis.requestAnimationFrame = (callback) => {
    assert.equal(pending, undefined, "Multiple callbacks for one display frame");
    pending = callback;
    return 1;
  };
  t.after(() => {
    delete globalThis.window;
    delete globalThis.document;
    delete globalThis.requestAnimationFrame;
  });
  return {
    tick(ms) {
      assert.ok(pending, "The animation stopped early");
      const callback = pending;
      pending = undefined;
      time += ms;
      callback(time);
    },
    get active() { return Boolean(pending); }
  };
}

test("Springs follow the same path at 60 and 120 frames per second", (t) => {
  const screen = display(t);
  function trace(hz) {
    const samples = [];
    const mass = spring([0], ([x]) => samples.push(x));
    mass.move([100]);
    while (screen.active) {
      assert.ok(samples.length < hz * 2, "The spring did not come to rest");
      screen.tick(1000 / hz);
    }
    assert.ok(Math.max(...samples) > 100, "The mass did not travel past its target");
    assert.equal(samples.at(-1), 100);
    return samples;
  }
  const slow = trace(60);
  const fast = trace(120);
  for (let i = 0; i < 24; i++) {
    assert.ok(Math.abs(slow[i] - fast[i * 2 + 1]) < .001);
  }
});

test("A flick carries momentum into the return trip and settles after a long frame", (t) => {
  const screen = display(t);
  let x;
  const plate = spring([0], ([value]) => { x = value; });
  plate.move([100]);
  screen.tick(20);
  const released = x;
  plate.move([0]);
  screen.tick(8);
  assert.ok(x > released);
  screen.tick(1000);
  assert.ok(Number.isFinite(x) && Math.abs(x) < 100);
  for (let i = 0; i < 150 && screen.active; i++) screen.tick(16);
  assert.equal(x, 0);
  assert.equal(screen.active, false);
});

test("Reduced motion changes the selection without intermediate frames", (t) => {
  const screen = display(t, true);
  const positions = [];
  const plate = spring([0, 0], (coords) => positions.push([...coords]));
  plate.move([8, -12], [36, 100]);
  assert.deepEqual(positions, [[8, -12]]);
  assert.equal(screen.active, false);
});

test("A hidden tab settles all pending springs in one frame", (t) => {
  const screen = display(t);
  const samples = [];
  const layers = [0, 1, 2, 3].map((i) =>
    spring([0], ([value]) => { samples[i] = value; }, 3.65 - i * .27, .57 + i * .035)
  );
  layers.forEach((layer, i) => layer.move([i + 10]));
  screen.tick(16);
  assert.ok(samples.every((value) => value > 0 && value < 10));
  document.hidden = true;
  screen.tick(16);
  assert.deepEqual(samples, [10, 11, 12, 13]);
  assert.equal(screen.active, false);
});

test("Repeated pulls of a divider settle after release", (t) => {
  const screen = display(t);
  let point;
  const line = spring([500, 0], (coords) => { point = [...coords]; }, 3.9, .32);
  for (let i = 0; i < 16; i++) {
    line.move([i * 60, i - 8]);
    screen.tick(16);
  }
  assert.ok(point[1] > 0);
  line.move([900, 0]);
  let reversed = false;
  for (let i = 0; screen.active && i < 150; i++) {
    screen.tick(16);
    if (point[1] < 0) reversed = true;
  }
  assert.ok(reversed);
  assert.deepEqual(point, [900, 0]);
  assert.equal(screen.active, false);
});
