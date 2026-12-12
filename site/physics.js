import { prefersReducedMotion } from "./motion.js";

const running = new Set();
let frame;
let previous;

function advance(time) {
  frame = null;
  const elapsed = Math.min((time - previous) / 1000, .055);
  previous = time;
  const stop = prefersReducedMotion() || document.hidden;
  for (const step of running) {
    if (!step(elapsed, stop)) running.delete(step);
  }
  if (running.size && frame === null) frame = requestAnimationFrame(advance);
}

function start(step) {
  if (prefersReducedMotion() || document.hidden) {
    step(0, true);
    running.delete(step);
    return;
  }
  running.add(step);
  if (frame == null) {
    previous = performance.now();
    frame = requestAnimationFrame(advance);
  }
}

// Each coordinate follows a damped spring. The exact solution keeps the
// return speed and overshoot constant at different display refresh rates.
export function spring(initial, draw, frequency = 3.7, damping = .69) {
  const position = initial.slice();
  const velocity = initial.map(() => 0);
  const rate = 2 * Math.PI * frequency;
  const decay = rate * damping;
  const omega = rate * Math.sqrt(1 - damping * damping);
  let target = initial;

  function step(dt, stop) {
    const attenuation = Math.exp(-decay * dt);
    const cosine = attenuation * Math.cos(omega * dt);
    const sine = attenuation * Math.sin(omega * dt) / omega;
    let awake = false;
    for (let i = 0; i < position.length; ++i) {
      const displacement = position[i] - target[i];
      const v = velocity[i];
      if (stop || Math.abs(displacement) < .001 && Math.abs(v) < .02) {
        position[i] = target[i];
        velocity[i] = 0;
        continue;
      }
      position[i] = target[i] + displacement * cosine + (v + decay * displacement) * sine;
      velocity[i] = v * cosine - (decay * v + rate * rate * displacement) * sine;
      awake = true;
    }
    draw(position);
    return awake;
  }

  return {
    move(to, kick = []) {
      target = to;
      kick.forEach((impulse, i) => { velocity[i] += impulse; });
      start(step);
    },
    snap(to) {
      target = to;
      running.delete(step);
      step(0, true);
    }
  };
}

export function initFeedback(doc) {
  const selector = ".topbar .brand img,.nav a,.topbar-actions button,.tag-link,.copy-btn,.btn,.ctrl-btn,.es-icon,.swap-tool,.channel-tab,.docs-link,.intro-links a,.rail a";
  const motions = new WeakMap();

  function locate(event) {
    const el = event.target.closest?.(selector);
    if (!el || prefersReducedMotion()) return null;
    if (!motions.has(el)) {
      const logo = el.matches(".brand img");
      const motion = spring([0, 0, 0, 1], ([x, y, angle, scale]) => {
        if (!x && !y && !angle && scale === 1) {
          el.style.removeProperty("translate");
          el.style.removeProperty("rotate");
          el.style.removeProperty("scale");
        } else {
          el.style.translate = x + "px " + y + "px";
          el.style.rotate = angle + "deg";
          el.style.scale = String(scale);
        }
      }, logo ? 2.25 : 4.9, logo ? .34 : .61);
      motions.set(el, motion);
    }
    return { el, motion: motions.get(el) };
  }

  doc.addEventListener("pointermove", (event) => {
    if (event.pointerType === "touch" || event.buttons) return;
    const found = locate(event);
    if (!found) return;
    const { el, motion } = found;
    const rect = el.getBoundingClientRect();
    if (!rect.width || !rect.height) return;
    const dx = (event.clientX - rect.left) / rect.width - .5;
    const dy = (event.clientY - rect.top) / rect.height - .5;
    motion.move([dx * 6, dy * 5, dx * (el.matches(".brand img") ? 32 : 3), 1.025]);
  }, { passive: true });
  doc.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    locate(event)?.motion.move([0, 1, 0, .94], [0, 0, 0, -1]);
  }, { passive: true });
  for (const type of ["pointerup", "pointerout", "pointercancel"]) {
    doc.addEventListener(type, (event) => {
      const found = locate(event);
      if (!found || type === "pointerout" && found.el.contains(event.relatedTarget)) return;
      found.motion.move([0, 0, 0, 1], type === "pointerup" ? [0, -28, 0, 1.1] : []);
    });
  }
}
