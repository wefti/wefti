import { initRovingGroup } from "./app.js";
import { prefersReducedMotion } from "./motion.js";
import { spring } from "./physics.js";

const clamp = (value, limit) => Math.max(-limit, Math.min(value, limit));

function initScale(element, buttons) {
  const marker = element.querySelector("i");
  const slider = spring([0], ([x]) => {
    marker.style.left = x + "%";
  }, 4, .76);
  const last = buttons.length - 1;
  function follow(event) {
    if (!element.hasPointerCapture(event.pointerId)) return;
    const box = element.getBoundingClientRect();
    const ratio = Math.min(1, Math.max(0, (event.clientX - box.left) / box.width));
    const button = buttons[Math.round(ratio * last)];
    if (button.getAttribute("aria-pressed") !== "true") button.click();
  }
  element.addEventListener("pointerdown", (event) => {
    if (event.button !== 0 || !event.isPrimary) return;
    element.setPointerCapture(event.pointerId);
    follow(event);
  });
  element.addEventListener("pointermove", follow);
  return (index, instant) => {
    const target = [index / last * 100];
    if (instant) slider.snap(target);
    else slider.move(target);
  };
}

function initStack(stage, buttons) {
  const model = stage.querySelector(".assembly-model");
  const plates = [...model.querySelectorAll("[data-board]")].map((layer, index) => {
    return spring([0, 0, 0], ([x, y, a]) => {
      layer.style.transform = `translate3d(${x / 7.92}cqw, ${-x / 7.92}cqw, calc(var(--height) - ${y / 5.6}cqw)) rotateZ(${a}deg)`;
    }, 3.85 - index * .22, .7 + index * .025);
  });
  const tilt = spring([0, 0], ([x, y]) => {
    model.style.transform = `rotateX(${63 + x}deg) rotateZ(${43 + y}deg)`;
  }, 3.3, .78);

  let selected = 0;
  let held = null;

  function settle(index, instant = false) {
    if (instant) {
      held = null;
      stage.classList.remove("held");
      tilt.snap([0, 0]);
    }
    selected = index;
    for (const [i, motion] of plates.entries()) {
      const distance = i - selected;
      const lift = distance < 0 ? -19 : distance === 0 ? -10 : 2;
      const target = [distance === 0 && index ? -12 : 0, lift, 0];
      if (instant) motion.snap(target);
      else motion.move(target);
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
      tilt.move([(0.5 - (event.clientY - box.top) / box.height) * 7, ((event.clientX - box.left) / box.width - .5) * 18]);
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
  }

  stage.addEventListener("pointerdown", down);
  stage.addEventListener("pointermove", move);
  stage.addEventListener("pointerup", release);
  stage.addEventListener("pointercancel", release);
  stage.addEventListener("lostpointercapture", release);
  stage.addEventListener("pointerleave", () => { if (!held) tilt.move([0, 0]); });
  return settle;
}

export function initAssembly(doc) {
  const assembly = doc.querySelector(".assembly");
  if (!assembly) return;
  const dial = doc.getElementById("step-dial");
  const buttons = [...dial.querySelectorAll("button")];
  const command = doc.querySelector("#step-command [data-line]");
  const number = doc.getElementById("stage-number");
  const stage = assembly.querySelector(".assembly-stage");
  const ruler = assembly.querySelector(".ruler");
  const settle = initStack(stage, buttons);
  const mark = initScale(ruler, buttons);
  let selected = 0;
  let visible = true;
  const pad = n => String(n).padStart(2, "0");

  function sync(instant) {
    settle(selected, instant);
    mark(selected, instant);
  }
  stage.title = "Select a layer or swipe to change stages";
  dial.hidden = false;
  ruler.hidden = false;
  sync(true);
  initRovingGroup(dial, "button", (button) => {
    selected = buttons.indexOf(button);
    for (const item of buttons) item.setAttribute("aria-pressed", String(item === button));
    assembly.dataset.step = selected;
    command.textContent = button.dataset.command;
    number.textContent = pad(selected + 1) + " / " + pad(buttons.length);
    sync(!visible);
  });

  function updateVisibility() {
    const asleep = !visible || doc.hidden;
    assembly.toggleAttribute("data-sleep", asleep);
    if (asleep) sync(true);
  }
  if ("IntersectionObserver" in window) {
    new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting;
      updateVisibility();
    }).observe(assembly);
  }
  doc.addEventListener("visibilitychange", updateVisibility);
  window.matchMedia("(prefers-reduced-motion: reduce)").addEventListener("change", () => sync(true));
}
