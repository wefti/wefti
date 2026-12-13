import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { normalizeGiants, workloadChartRows } from "../../site/charts.js";
import { benchmarkSeries } from "../../site/overview.js";

const read = file => readFileSync(new URL("../../site/" + file, import.meta.url), "utf8");
const snapshot = JSON.parse(read("data/latest.json"));
const giants = normalizeGiants(snapshot.tracks.benchmarksAndGates);

test("Overview shows the same release, totals and ratios as the full report", () => {
  const page = read("index.html");
  const version = snapshot.weftiVersion.replace(/^v/, "");
  const extra = JSON.parse(read("data/benchmarks-" + version + ".json"));
  const rows = workloadChartRows(extra, giants);
  const wins = rows.filter(row => row.weftiMs < row.baseMs).length;
  const noop = rows.find(row => row.id === "configure 500 targets (warm)");
  assert.equal(extra.commit, snapshot.commit);
  assert.ok(page.includes(`Wefti v${version} <span>vs</span> CMake ${snapshot.targetCmakeVersion} <span>·</span> ${extra.hardware}`));
  assert.ok(page.includes(`All ${rows.length} workloads`));
  assert.ok(page.includes(`>${wins} / ${rows.length}</div>`));
  assert.ok(page.includes(`>${giants.summary.warmProbeSpeedupGeomean.toFixed(2)}x</div>`));
  assert.ok(page.includes(`>${noop.speedup.toFixed(2)}x</div>`));
});

for (const scenario of ["cold", "warmProbe", "incrementalLeaf"]) {
  for (const measure of ["time", "memory"]) {
    test(`${scenario} ${measure} uses one scale and preserves both measurements`, () => {
      const { projects, ticks } = benchmarkSeries(giants, scenario, measure);
      const time = measure === "time";
      const top = parseFloat(ticks[0]);
      const factor = time && ticks[0].endsWith(" s") ? 1000 : 1;
      assert.equal(parseFloat(ticks.at(-1)), 0);
      assert.equal(projects.length, giants.projects.length);
      for (const [index, { values, heights, sub }] of projects.entries()) {
        const source = giants.projects[index];
        assert.equal(sub, source.version);
        const row = source[scenario];
        const raw = time ? [row.weftiMedianMs, row.cmakeMedianMs] : [row.weftiPeakRssMiB, row.cmakePeakRssMiB];
        for (const [i, measured] of raw.entries()) {
          assert.ok(heights[i] > 0 && heights[i] <= 1);
          assert.ok(Math.abs(heights[i] * top * factor - measured) < 1e-6);
          assert.ok(Math.abs(parseFloat(values[i]) * factor - measured) <= .501);
          assert.ok(values[i].endsWith(" " + ticks[0].split(" ")[1]));
        }
      }
    });
  }
}

test("Missing memory does not create a zero reading or remove time measurements", () => {
  const partial = structuredClone(giants);
  delete partial.projects[0].warmProbe.cmakePeakRssMiB;
  assert.equal(benchmarkSeries(partial, "warmProbe", "memory"), null);
  assert.ok(benchmarkSeries(partial, "warmProbe", "time"));
  assert.equal(benchmarkSeries(null, "cold", "time"), null);
  assert.equal(benchmarkSeries(partial, "unknown", "time"), null);
});

test("The release strip names the published release and the release builds", () => {
  // The workspace version changes before the tag. The strip links to the published release.
  const { version } = JSON.parse(read("data/facts.json")).currentRelease;
  const workspace = read("../Cargo.toml").split("[workspace.package]")[1];
  const parts = text => text.split(".").map(Number);
  const published = parts(version);
  const next = parts(workspace.match(/^version = "([^"]+)"/m)[1]);
  const first = published.findIndex((part, i) => part !== next[i]);
  assert.ok(first === -1 || published[first] < next[first], `v${version} is newer than the workspace`);
  const targets = read("../.github/workflows/release.yml").match(/^\s+target: \S+$/gm);
  const page = read("index.html");
  assert.ok(page.includes(`id="release-title">v${version}</h2>`));
  assert.ok(page.includes(`releases/tag/v${version}">Release notes`));
  assert.ok(page.includes(`>${targets.length}</span> release builds`));
});

test("Feature links have documentation, command names and distinct icons", () => {
  const page = read("index.html");
  const icons = read("features.js");
  const commands = read("../crates/wefti-cli/help/native_usage.txt");
  const links = [...page.matchAll(/<a id="(feature-[a-z]+)" href="([^"]+)"><strong>[^<]+<\/strong> <code>wefti (\w+).*?<\/code><\/a>/g)];
  assert.equal(new Set(links.map(link => link[1])).size, 6);
  for (const [, id, url, command] of links) {
    assert.ok(icons.includes(`"${id}":`));
    assert.ok(commands.includes(`wefti ${command} `));
    if (url.startsWith("./")) assert.ok(read(url).includes("<main"));
    else assert.match(url, /^https:\/\/github\.com\/wefti\/wefti\/blob\/v[\d.]+\/docs\/\w+\.md#.+/);
  }
});
