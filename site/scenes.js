import { initRovingGroup } from "./app.js";
import { prefersReducedMotion } from "./motion.js";

// Rust exports the same glyphs and color pairs for both themes. Each
// change packs a cell number, a glyph index and two palette indices.
function decode(frames, size) {
  const cells = new Uint32Array(size);
  return frames.map((changes) => {
    for (const change of changes) cells[change >>> 20] = change & 0xfffff;
    return cells.slice();
  });
}

const quadrants = " ▘▝▀▖▌▞▛▗▚▐▜▄▙▟█";
const dots = [1, 8, 2, 16, 4, 32, 64, 128];

function draw(context, scene, palette, cells) {
  const { canvas } = context;
  // Keep the same viewport when a picture has more rows and fewer columns.
  const height = scene.rows * 36;
  if (canvas.height !== height) {
    canvas.height = height;
    canvas.width = Math.round(height * 26 / 9);
  }
  const left = (canvas.width - scene.cols * 20) / 2;
  context.fillStyle = palette[0];
  context.fillRect(0, 0, canvas.width, height);
  context.font = "26px monospace";
  context.textAlign = "center";
  context.textBaseline = "middle";
  cells.forEach((cell, i) => {
    if (!cell) return;
    const x = left + (i % scene.cols) * 20;
    const y = Math.floor(i / scene.cols) * 36;
    const glyph = scene.glyphs[cell >>> 10];
    const mask = quadrants.indexOf(glyph);
    context.fillStyle = palette[cell & 31];
    context.fillRect(x, y, 20, 36);
    context.fillStyle = palette[(cell >>> 5) & 31];
    if (mask >= 0) {
      for (let q = 0; q < 4; ++q) {
        if (mask & (1 << q)) context.fillRect(x + q % 2 * 10, y + (q >> 1) * 18, 10, 18);
      }
    } else if (glyph === "▂" || glyph === "▆") {
      const h = glyph === "▂" ? 9 : 27;
      context.fillRect(x, y + 36 - h, 20, h);
    } else if (glyph >= "\u2800" && glyph <= "\u28ff") {
      const bits = glyph.charCodeAt(0) - 0x2800;
      dots.forEach((bit, j) => {
        if (!(bits & bit)) return;
        context.beginPath();
        context.arc(x + j % 2 * 10 + 5, y + (j >> 1) * 9 + 4.5, 2.7, 0, 2 * Math.PI);
        context.fill();
      });
    } else {
      context.fillText(glyph, x + 10, y + 18, 20);
    }
  });
}

function player(doc, { counts, total, tickMs, scenes }) {
  const dial = doc.getElementById("scene-dial");
  // Start on the brand scene. Keep the order and artwork from the Rust export.
  let scene = scenes.find(item => item.id === "weaver") ?? scenes[0];
  const choices = scenes.map((item) => {
    const button = doc.createElement("button");
    button.type = "button";
    button.dataset.scene = item.id;
    button.textContent = item.title;
    button.setAttribute("aria-pressed", String(item === scene));
    dial.append(button);
    const size = item.rows * item.cols;
    item.frames = decode(item.frames, size);
    item.failures = decode(item.failures, size);
    return button;
  });
  const command = doc.querySelector("#scene-command [data-line]");
  const play = doc.getElementById("play-scene");
  const failure = doc.getElementById("scene-error");
  const scrub = doc.getElementById("scrub");
  const count = doc.getElementById("scene-count");
  const canvas = doc.querySelector(".scene-player canvas");
  const context = canvas.getContext("2d");
  const last = counts.length - 1;
  scrub.max = last;
  let playing = !prefersReducedMotion();
  let position = Math.floor(last / 2);
  let failed = false;
  let visible = !("IntersectionObserver" in window);
  let timer;

  function render() {
    const index = Math.min(position, last);
    const done = counts[index];
    const theme = doc.documentElement.dataset.theme === "light" ? scene.light : scene.dark;
    const status = failed ? "Failed" : index === last ? "Done" : "Running";
    draw(context, scene, theme, failed ? scene.failures[done] : scene.frames[index]);
    scrub.value = index;
    count.textContent = status + " " + done + "/" + total;
    scrub.setAttribute("aria-valuetext", count.textContent);
    canvas.setAttribute("aria-label", scene.description + " " + count.textContent);
  }
  function sync() {
    clearInterval(timer);
    play.setAttribute("aria-label", playing ? "Pause animation" : "Play animation");
    play.querySelector("path").setAttribute("d", playing ? "M7 4v12m6-12v12" : "M6 4l10 6-10 6z");
    failure.setAttribute("aria-pressed", String(failed));
    command.textContent = "WEFTI_PROGRESS=" + scene.id + " wefti build";
    render();
    if (playing && visible && !doc.hidden) {
      timer = setInterval(() => {
        position += 1;
        if (position >= last) {
          playing = false;
          sync();
        } else {
          render();
        }
      }, tickMs);
    }
  }
  initRovingGroup(dial, "button", (button) => {
    scene = scenes[choices.indexOf(button)];
    for (const item of choices) item.setAttribute("aria-pressed", String(item === button));
    sync();
  });
  play.addEventListener("click", () => {
    if (position >= last && !playing) position = 0;
    playing = !playing;
    failed = false;
    sync();
  });
  failure.addEventListener("click", () => {
    playing = false;
    failed = !failed;
    sync();
  });
  scrub.addEventListener("input", () => {
    playing = false;
    position = Number(scrub.value);
    sync();
  });
  new MutationObserver(render).observe(doc.documentElement, { attributeFilter: ["data-theme"] });
  doc.addEventListener("visibilitychange", sync);
  window.matchMedia("(prefers-reduced-motion: reduce)").addEventListener("change", () => {
    playing = false;
    sync();
  });
  if ("IntersectionObserver" in window) {
    new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting;
      sync();
    }).observe(canvas);
  }
  sync();
}

export function initScenes(doc) {
  const section = doc.getElementById("terminal");
  if (!section) return;
  async function load() {
    try {
      const response = await fetch("./data/scenes.json");
      if (!response.ok) throw new Error(String(response.status));
      player(doc, await response.json());
      section.removeAttribute("data-static");
    } catch {
      section.setAttribute("data-static", "");
    }
  }
  if (!("IntersectionObserver" in window)) return load();
  const observer = new IntersectionObserver(([entry]) => {
    if (!entry.isIntersecting) return;
    observer.disconnect();
    return load();
  }, { rootMargin: "480px" });
  observer.observe(section);
}
