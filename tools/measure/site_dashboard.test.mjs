import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { overviewRows } from "../../site/app.js";
import { buildRail, renderHoldout, renderReport } from "../../site/dashboard.js";

const snapshot = JSON.parse(readFileSync(new URL("../../site/data/latest.json", import.meta.url)));
const original = { label: "Blind holdout (240 sealed repositories)", reposPassed: 72, reposTotal: 77, passRate: 93.51, status: "fail" };
const second = {
  projectsTotal: 360, reposPassed: 301, reposTotal: 306, status: "pass",
  levelPassRates: { L1: { passed: 301, eligible: 306 } },
  failureCategories: { configure: 5 }
};

test("Older reports distinguish eligible and sealed counts without guessing the sample size", () => {
  assert.match(renderHoldout(original), /240 sealed repositories · 72 \/ 77 eligible repositories passed \(93.51%\)/);
  assert.match(renderHoldout({ ...original, projectsTotal: 122 }), /122 sealed repositories/);
  assert.doesNotMatch(renderHoldout({ ...original, label: "" }), /sealed repositories|NaN/);
  const empty = renderHoldout({ status: "pending", projectsTotal: 49 });
  assert.match(empty, /49 sealed repositories · No results for this release/);
  assert.doesNotMatch(empty, /holdout-aggregate|%|null/);
});

for (const [name, present] of [
  ["original", { unseenHoldout: original }],
  ["v2", { unseenHoldoutV2: second }],
  ["both", { unseenHoldout: original, unseenHoldoutV2: second }],
]) {
  test(`The ${name} holdout data has matching sections, summary rows and navigation`, () => {
    const tracks = { ...snapshot.tracks };
    delete tracks.unseenHoldout;
    delete tracks.unseenHoldoutV2;
    const data = { ...snapshot, tracks: { ...tracks, ...present } };
    const html = renderReport(data);
    const rows = overviewRows(data).filter(row => row.id.startsWith("holdout"));
    const rails = { "report-rail": {}, "report-rail-mobile": {} };
    buildRail({ getElementById: id => rails[id] }, data);
    assert.equal(rows.length, Object.keys(present).length);
    for (const [key, id] of [["unseenHoldout", "holdout"], ["unseenHoldoutV2", "holdout-v2"]]) {
      const track = present[key];
      const matches = html.split(`<section id="${id}"`).length - 1;
      assert.equal(matches, track ? 1 : 0);
      for (const rail of Object.values(rails)) assert.equal(rail.innerHTML.includes(`href="#${id}"`), Boolean(track));
      if (!track) continue;
      const row = rows.find(row => row.id === id);
      assert.equal(row.result, `${track.reposPassed} / ${track.reposTotal}`);
      assert.equal(row.status, track.status);
      assert.ok(html.includes(`href="#${id}">${row.check}</a>`));
    }
    if (present.unseenHoldoutV2) {
      assert.match(html, /360 sealed repositories · 301 \/ 306 eligible repositories passed/);
      assert.match(html, /holdout-v2-level-L1/);
      assert.match(html, /holdout-v2-failure-categories/);
    }
  });
}
