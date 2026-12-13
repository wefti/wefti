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
