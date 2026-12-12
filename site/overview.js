import { initRovingGroup } from "./app.js";
import { GIANT_SCENARIOS, giantChartRows, isMeasured } from "./charts.js";
import { spring } from "./physics.js";

export function benchmarkSeries(giants, scenario, measure) {
  const rows = giantChartRows(giants, scenario);
  if (!rows.length || rows.length !== giants.projects.length) return null;
  const memory = measure === "memory";
  const pairs = rows.map(row => memory ? [row.weftiRss, row.baseRss] : [row.weftiMs, row.baseMs]);
  if (pairs.flat().some(n => !isMeasured(n) || n <= 0)) return null;

  // One zero baseline and four equal intervals for both tools and every project.
  const highest = Math.max(...pairs.flat());
  const scale = memory || highest < 1000 ? 1 : 1000;
  const unit = memory ? "MiB" : scale === 1 ? "ms" : "s";
  const step = highest / scale / 4;
  const power = 10 ** Math.floor(Math.log10(step));
  const interval = [1, 1.25, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10].find(x => x * power >= step) * power;
  const ticks = Array.from({ length: 5 }, (_, i) => Number(((4 - i) * interval).toPrecision(4)) + " " + unit);
  const projects = rows.map(({ label, sub }, i) => ({
    label, sub,
    values: pairs[i].map(n => (n / scale).toFixed(scale === 1000 ? 3 : 2) + " " + unit),
    heights: pairs[i].map(n => n / scale / (4 * interval))
  }));
  return { projects, ticks, title: memory ? "Peak memory" : "Median configure time" };
}

export function initOverviewChart(doc, giants) {
  const chart = doc.getElementById("overview-chart");
  if (!chart) return;
  const switches = doc.querySelector(".bench-switches");
  const plot = chart.querySelector(".bench-projects");
  const axis = chart.querySelector(".bench-scale");
  let scenario = switches.querySelector("[data-bench-mode][aria-pressed=true]").dataset.benchMode;
  let measure = switches.querySelector("[data-bench-unit][aria-pressed=true]").dataset.benchUnit;
  let selected = 0;
  let entered = false;
  const series = new Map();
  for (const button of switches.querySelectorAll("[data-bench-mode]")) {
    const key = button.dataset.benchMode;
    const time = benchmarkSeries(giants, key, "time");
    if (!time) return;
    series.set(key, { time, memory: benchmarkSeries(giants, key, "memory") });
  }
  if ([...series.values()].some(s => !s.memory)) switches.querySelector("[data-bench-unit=memory]").parentElement.hidden = true;

  const columns = series.get(scenario).time.projects.map(({ label }, index) => {
    const button = doc.createElement("button");
    button.type = "button";
    button.innerHTML = '<span class="bench-pair" aria-hidden="true"><i></i><i></i></span><span></span>';
    button.lastElementChild.textContent = label;
    const [wefti, cmake] = button.querySelectorAll("i");
    const bars = spring([0, 0], ([a, b]) => {
      wefti.style.height = Math.max(0, a * 100) + "%";
      cmake.style.height = Math.max(0, b * 100) + "%";
    }, 3.1 - Math.min(4, index) * .22, .77);
    plot.append(button);
    button.addEventListener("pointerenter", event => {
      if (event.pointerType === "mouse" && !plot.querySelector(":focus-visible")) preview(index);
    });
    return { button, bars };
  });

  function preview(index) {
    const view = series.get(scenario)[measure];
    const project = view.projects[index];
    chart.querySelector(".bench-project").textContent = project.label;
    chart.querySelector(".bench-kind").textContent = project.sub + " · " + view.title;
    chart.querySelectorAll("dd").forEach((el, i) => { el.textContent = project.values[i]; });
    columns.forEach(({ button }, i) => button.classList.toggle("is-current", index === i));
  }

  function select(index) {
    selected = index;
    preview(index);
    columns.forEach(({ button }, i) => {
      button.setAttribute("aria-pressed", String(index === i));
      button.tabIndex = index === i ? 0 : -1;
    });
  }

  function draw() {
    const view = series.get(scenario)[measure];
    axis.replaceChildren(...view.ticks.map(value => {
      const line = doc.createElement("span");
      line.textContent = value;
      return line;
    }));
    columns.forEach(({ button, bars }, i) => {
      const { label, values, heights } = view.projects[i];
      button.setAttribute("aria-label", `${label}, ${GIANT_SCENARIOS[scenario].label}, ${view.title}, Wefti ${values[0]}, CMake ${values[1]}`);
      if (entered) bars.move(heights);
    });
    select(selected);
  }

  for (const group of switches.querySelectorAll(".dial")) {
    initRovingGroup(group, "button", button => {
      if (button.getAttribute("aria-pressed") === "true") return;
      group.querySelectorAll("button").forEach(b => b.setAttribute("aria-pressed", String(b === button)));
      scenario = button.dataset.benchMode ?? scenario;
      measure = button.dataset.benchUnit ?? measure;
      draw();
    });
  }

  chart.hidden = false;
  switches.hidden = false;
  draw();
  plot.addEventListener("pointerleave", () => preview(selected));
  plot.addEventListener("focusin", () => preview(selected));
  initRovingGroup(plot, "button", button => select(columns.findIndex(c => c.button === button)));
  function enter() {
    entered = true;
    draw();
  }
  if (typeof IntersectionObserver === "undefined") return enter();
  const observer = new IntersectionObserver(entries => {
    if (!entries.some(entry => entry.isIntersecting)) return;
    observer.disconnect();
    enter();
  });
  observer.observe(chart);
}
