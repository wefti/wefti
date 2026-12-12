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
  const model = stage.querySelector(".assembly-model");
  const plates = [...model.querySelectorAll("[data-board]")].map((layer, index) => {
    const motion = spring([0, -12, 0], ([x, y, a]) => {
      layer.style.transform = `translate3d(${x / 7.92}cqw, ${-x / 7.92}cqw, calc(var(--height) - ${y / 5.6}cqw)) rotateZ(${a}deg)`;
    }, 3.65 - index * .27, .57 + index * .035);
    motion.snap([0, index === 0 ? -12 : 0, 0]);
    return motion;
  });
  const tilt = spring([0, 0], ([x, y]) => {
    model.style.transform = `rotateX(${63 + x}deg) rotateZ(${43 + y}deg)`;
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
      tilt.move([(0.5 - (event.clientY - box.top) / box.height) * 14, ((event.clientX - box.left) / box.width - .5) * 38]);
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

function initWordmark(title) {
  const letters = [...title.textContent].map((letter, i) => {
    const span = title.ownerDocument.createElement("span");
    span.textContent = letter;
    span.setAttribute("aria-hidden", "true");
    const motion = spring([0, 0], ([y, angle]) => {
      span.style.transform = y || angle ? `translateY(${y}px) rotate(${angle}deg)` : "";
    }, 3.3 + i * .18, .43);
    return { span, motion };
  });
  title.setAttribute("aria-label", title.textContent);
  title.replaceChildren(...letters.map(({ span }) => span));
  function play(event) {
    if (prefersReducedMotion()) return;
    const box = title.getBoundingClientRect();
    const x = event.clientX - box.left;
    const depth = event.buttons ? .12 : -.085;
    const targets = letters.map(({ span }) => (span.offsetLeft + span.offsetWidth / 2 - x) / box.height);
    letters.forEach(({ motion }, i) => {
      const dx = targets[i];
      const weight = Math.exp(-5 * dx * dx);
      motion.move([depth * box.height * weight, 14 * dx * weight]);
    });
  }
  function release() {
    letters.forEach(({ motion }) => motion.move([0, 0]));
  }
  for (const type of ["pointermove", "pointerdown"]) title.addEventListener(type, play);
  for (const type of ["pointerleave", "pointerup", "pointercancel"]) title.addEventListener(type, release);
}

function initDivider(section) {
  const doc = section.ownerDocument;
  const ns = "http://www.w3.org/2000/svg";
  const wire = doc.createElementNS(ns, "svg");
  const line = doc.createElementNS(ns, "path");
  wire.setAttribute("aria-hidden", "true");
  wire.setAttribute("viewBox", "0 -24 1000 48");
  wire.setAttribute("preserveAspectRatio", "none");
  wire.classList.add("divider");
  wire.append(line);
  section.prepend(wire);
  const motion = spring([500, 0], ([x, y]) => {
    const bend = Math.min(90, x / 2, (1000 - x) / 2);
    line.setAttribute("d", `M0 0 C${x / 2} 0 ${x - bend} ${y} ${x} ${y} S${(1000 + x) / 2} 0 1000 0`);
    wire.style.setProperty("--tension", Math.min(1, Math.abs(y) / 16));
  }, 3.9, .32);
  let x = 500;
  motion.snap([x, 0]);
  function pull(event) {
    if (prefersReducedMotion()) return;
    const bounds = wire.getBoundingClientRect();
    x = Math.min(960, Math.max(40, (event.clientX - bounds.left) * 1000 / bounds.width));
    motion.move([x, (event.clientY - bounds.top - bounds.height / 2) * .75]);
  }
  for (const type of ["pointermove", "pointerdown", "pointerenter"]) wire.addEventListener(type, pull);
  for (const type of ["pointerleave", "pointerup", "pointercancel"]) {
    wire.addEventListener(type, () => motion.move([x, 0]));
  }
}


export function initAssembly(doc) {
  const assembly = doc.querySelector(".assembly");
  if (!assembly) return;
  const title = doc.getElementById("wordmark");
  if (title) initWordmark(title);
  doc.querySelectorAll(".band").forEach(initDivider);
  const dial = doc.getElementById("step-dial");
  const buttons = [...dial.querySelectorAll("button")];
  const command = doc.getElementById("step-command");
  const stage = assembly.querySelector(".assembly-stage");
  const ruler = assembly.querySelector(".ruler");
  const settle = initStack(stage, buttons);
  const mark = initScale(ruler, buttons);
  stage.title = "Drag a layer or swipe to change stages";
  dial.hidden = false;
  ruler.hidden = false;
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
