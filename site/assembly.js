import { initRovingGroup } from "./app.js";
import { prefersReducedMotion } from "./motion.js";
import { spring } from "./physics.js";

const clamp = (value, limit) => Math.max(-limit, Math.min(value, limit));

function initScale(element, buttons) {
  const count = 50;
  const ticks = Array.from({ length: count + 1 }, (_, i) => {
    const tick = document.createElement("span");
    tick.style.left = i * 100 / count + "%";
    element.append(tick);
    return tick;
  });
  const marker = element.querySelector("i");
  const slider = spring([0], ([x]) => {
    marker.style.left = x + "%";
  }, 3.3, .65);
  const heights = new Float64Array(ticks.length);
  const speeds = new Float64Array(ticks.length);
  let previous = 0;
  let frame;
  let held;

  // The ticks share a tension force with their two neighbours. Four
  // milliseconds per step keeps the wave stable on slow displays.
  function wave(time) {
    const stop = prefersReducedMotion() || document.hidden;
    let remaining = Math.min(.05, (time - previous) / 1000);
    previous = time;
    while (remaining > 0) {
      const dt = Math.min(.004, remaining);
      for (let i = 0; i <= count; i++) {
        const height = heights[i];
        const tension = (heights[i - 1] || 0) + (heights[i + 1] || 0) - 2 * height;
        speeds[i] += (2300 * tension - 165 * height - 9 * speeds[i]) * dt;
      }
      for (let i = 0; i <= count; i++) heights[i] += speeds[i] * dt;
      remaining -= dt;
    }
    let moving = false;
    ticks.forEach((tick, i) => {
      if (stop || Math.abs(heights[i]) < .025 && Math.abs(speeds[i]) < .1) {
        heights[i] = speeds[i] = 0;
        tick.style.transform = "";
      } else {
        tick.style.transform = "scaleY(" + (1 + clamp(heights[i] / 6, .92)) + ")";
        moving = true;
      }
    });
    frame = moving ? requestAnimationFrame(wave) : null;
  }
  function strike(ratio, force) {
    if (prefersReducedMotion()) return;
    const tick = Math.round(count * ratio);
    speeds[tick] = clamp(speeds[tick] + force, 520);
    if (frame == null) {
      previous = performance.now();
      frame = requestAnimationFrame(wave);
    }
  }
  function follow(event) {
    const bounds = element.getBoundingClientRect();
    const ratio = Math.min(1, Math.max(0, (event.clientX - bounds.left) / bounds.width));
    strike(ratio, held == null ? 115 : 230);
    const button = buttons[Math.round(ratio * (buttons.length - 1))];
    if (held === event.pointerId && button.getAttribute("aria-pressed") !== "true") button.click();
  }
  element.addEventListener("pointerdown", (event) => {
    if (event.button !== 0 || !event.isPrimary) return;
    held = event.pointerId;
    element.setPointerCapture(held);
    follow(event);
  });
  element.addEventListener("pointermove", follow);
  element.addEventListener("lostpointercapture", () => { held = null; });
  return (index) => {
    const ratio = index / (buttons.length - 1);
    slider.move([ratio * 100]);
    strike(ratio, 500);
  };
}

function initStack(stage, buttons) {
  const svg = stage.querySelector("svg");
  const plates = [...svg.querySelectorAll("[data-board]")].reverse().map((layer, index) => {
    const motion = spring([0, -12, 0], ([x, y, a]) => {
      layer.style.transform = "translate(" + x + "px," + y + "px) rotate(" + a + "deg)";
    }, 3.65 - index * .27, .57 + index * .035);
    motion.snap([0, index === 0 ? -12 : 0, 0]);
    return motion;
  });
  const tilt = spring([0, 0], ([x, y]) => {
    svg.style.transform = "rotateX(" + x + "deg) rotateY(" + y + "deg)";
  }, 2.9, .6);

  let selected = 0;
  let held = null;

  function settle(index) {
    selected = index;
    for (const [i, motion] of plates.entries()) {
      const distance = i - selected;
      const lift = distance < 0 ? -17 : distance === 0 ? -12 : 2;
      motion.move([0, lift, 0], [0, distance ? 0 : -76, 0]);
    }
  }

  function down(event) {
    if (!event.isPrimary || event.button !== 0) return;
    const layer = event.target.closest("[data-board]");
    if (!layer) return;
    held = {
      id: event.pointerId, index: Number(layer.dataset.board), x: event.clientX, y: event.clientY,
      scale: 560 / stage.clientWidth, last: event.clientX, time: event.timeStamp, speed: 0
    };
    stage.setPointerCapture(event.pointerId);
    stage.classList.add("held");
  }

  function move(event) {
    if (!held) {
      if (event.pointerType === "touch" || prefersReducedMotion()) return;
      const box = stage.getBoundingClientRect();
      tilt.move([(0.5 - (event.clientY - box.top) / box.height) * 16, ((event.clientX - box.left) / box.width - .5) * 22]);
      return;
    }
    if (held.id !== event.pointerId || prefersReducedMotion()) return;
    const dx = (event.clientX - held.x) * held.scale;
    const dy = (event.clientY - held.y) * held.scale;
    const elapsed = Math.max(event.timeStamp - held.time, 4);
    held.speed = .55 * held.speed + .45 * (event.clientX - held.last) * held.scale / elapsed;
    held.time = event.timeStamp;
    held.last = event.clientX;
    const x = Math.tanh(dx / 112) * 68;
    const y = Math.tanh(dy / 84) * 26;
    tilt.move([-y * .23, x * .1]);
    for (const [i, motion] of plates.entries()) {
      const distance = i - held.index;
      const weight = .38 ** Math.abs(distance);
      const gap = Math.sign(distance) * (12 + Math.abs(x) / 9);
      motion.move([x * weight, y * weight + gap - 4, x * weight * .065]);
    }
  }

  function release(event) {
    if (!held || event.pointerId !== held.id) return;
    const { index, x, y, speed, scale, time } = held;
    held = null;
    stage.classList.remove("held");
    tilt.move([0, 0]);
    if (event.type !== "pointerup") return settle(selected);
    const dx = (event.clientX - x) * scale;
    const dy = (event.clientY - y) * scale;
    const v = event.timeStamp - time < 90 ? clamp(speed, 1.25) : 0;
    const projected = dx + 105 * v;
    let next = index;
    if (Math.abs(dx) > 14 && Math.abs(projected) > 64 && Math.abs(dx) > Math.abs(dy)) {
      next = (selected + (projected > 0 ? -1 : 1) + buttons.length) % buttons.length;
    }
    buttons[next].click();
    if (v) plates[next].move([0, -12, 0], [v * 180, 0, v * 4]);
  }

  stage.addEventListener("pointerdown", down);
  stage.addEventListener("pointermove", move);
  stage.addEventListener("pointerup", release);
  stage.addEventListener("lostpointercapture", release);
  stage.addEventListener("pointerleave", () => { if (!held) tilt.move([0, 0]); });
  return settle;
}

export function initAssembly(doc) {
  const assembly = doc.querySelector(".assembly");
  const dial = doc.getElementById("step-dial");
  const buttons = [...dial.querySelectorAll("button")];
  const command = doc.getElementById("step-command");
  const settle = initStack(assembly.querySelector(".assembly-stage"), buttons);
  const mark = initScale(assembly.querySelector(".ruler"), buttons);
  initRovingGroup(dial, "button", (button) => {
    const index = buttons.indexOf(button);
    for (const item of buttons) item.setAttribute("aria-pressed", String(item === button));
    assembly.dataset.step = index;
    command.textContent = button.dataset.command;
    settle(index);
    mark(index);
    if (!prefersReducedMotion()) command.animate(
      [{ opacity: .3, transform: "translateY(4px)" }, { opacity: 1, transform: "none" }],
      { duration: 270, easing: "ease-out" }
    );
  });
  if ("IntersectionObserver" in window) {
    new IntersectionObserver(([entry]) => {
      assembly.toggleAttribute("data-sleep", !entry.isIntersecting);
    }).observe(assembly);
  }
}
