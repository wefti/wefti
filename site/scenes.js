import { initRovingGroup } from "./app.js";
import { prefersReducedMotion } from "./motion.js";

const descriptions = [
  "A kitten plays with yarn.",
  "Snow falls on a cabin as its windows light up.",
  "A steam train moves along a track."
];

// The terminal uses 52 columns and 10 rows. Each change has a cell number,
// a glyph mask and two palette indices. Consecutive frames share unchanged cells.
function decode(frames) {
  const cells = new Uint32Array(520);
  return frames.map((frame) => {
    const bytes = atob(frame);
    for (let i = 0; i < bytes.length; i += 5) {
      const index = bytes.charCodeAt(i) * 256 + bytes.charCodeAt(i + 1);
      cells[index] = bytes.charCodeAt(i + 2) * 65536 + bytes.charCodeAt(i + 3) * 256 + bytes.charCodeAt(i + 4);
    }
    return cells.slice();
  });
}

const dots = [1, 8, 2, 16, 4, 32, 64, 128];

function draw(context, palette, cells) {
  cells.forEach((cell, i) => {
    const x = (i % 52) * 20;
    const y = Math.floor(i / 52) * 36;
    const mask = cell >> 10;
    context.fillStyle = palette[cell & 31];
    context.fillRect(x, y, 20, 36);
    if (!mask) return;
    context.fillStyle = palette[(cell >> 5) & 31];
    if (mask < 16) {
      for (let q = 0; q < 4; ++q) {
        if (mask & (1 << q)) context.fillRect(x + q % 2 * 10, y + (q >> 1) * 18, 10, 18);
      }
    } else if (mask < 18) {
      const height = mask === 16 ? 9 : 27;
      context.fillRect(x, y + 36 - height, 20, height);
    } else {
      dots.forEach((bit, j) => {
        if (!((mask - 18) & bit)) return;
        context.beginPath();
        context.arc(x + j % 2 * 10 + 5, y + (j >> 1) * 9 + 4.5, 2.7, 0, 2 * Math.PI);
        context.fill();
      });
    }
  });
}

function player(doc, samples) {
  const dial = doc.getElementById("scene-dial");
  const choices = [...dial.querySelectorAll("button")];
  const command = doc.querySelector("#scene-command [data-line]");
  const play = doc.getElementById("play-scene");
  const failure = doc.getElementById("scene-error");
  const scrub = doc.getElementById("scrub");
  const count = doc.getElementById("scene-count");
  const canvas = doc.querySelector(".scene-player canvas");
  const context = canvas.getContext("2d");
  const themes = samples.map(([palette, scenes]) => ({ palette, scenes: scenes.map(decode) }));
  let scene = 0;
  let playing = !prefersReducedMotion();
  let position = Number(scrub.value);
  let failed = false;
  let visible = true;
  let timer;

  function render() {
    const theme = themes[doc.documentElement.dataset.theme === "light" ? 1 : 0];
    const frame = failed ? 73 : Math.min(position, 72);
    draw(context, theme.palette, theme.scenes[scene][frame]);
    scrub.value = Math.min(frame, 72);
    count.textContent = Math.floor(frame / 6) + "/12";
  }
  function sync() {
    clearInterval(timer);
    play.setAttribute("aria-label", playing ? "Pause animation" : "Play animation");
    play.querySelector("path").setAttribute("d", playing ? "M7 4v12m6-12v12" : "M6 4l10 6-10 6z");
    failure.setAttribute("aria-pressed", String(failed));
    canvas.setAttribute("aria-label", descriptions[scene] + (failed ? " The build failed." : ""));
    render();
    if (playing && visible && !doc.hidden) {
      timer = setInterval(() => {
        position = (position + 1) % 85;
        render();
      }, 100);
    }
  }
  initRovingGroup(dial, "button", (button) => {
    scene = choices.indexOf(button);
    for (const item of choices) item.setAttribute("aria-pressed", String(item === button));
    command.textContent = "WEFTI_PROGRESS=" + button.dataset.scene + " wefti build";
    sync();
  });
  play.addEventListener("click", () => {
    if (failed || position >= 72 && !playing) position = 0;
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
    playing = failed = false;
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
    } catch {
      section.setAttribute("data-static", "");
    }
  }
  if (!("IntersectionObserver" in window)) return load();
  const observer = new IntersectionObserver(([entry]) => {
    if (!entry.isIntersecting) return;
    observer.disconnect();
    load();
  }, { rootMargin: "480px" });
  observer.observe(section);
}
