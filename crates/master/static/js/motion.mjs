/* Motion mode, countTo, withTransition: see docs/design/admin-ui.md, section 7. */

const MODES = new Set(["auto", "on", "off"]);
const DURATION = 380;

export function motionMode() {
  try {
    const v = localStorage.getItem("ac-motion");
    return MODES.has(v) ? v : "auto";
  } catch (_) {
    return "auto";
  }
}

export function resolveMotion(mode, reduced) {
  if (mode === "on") return "on";
  if (mode === "off") return "off";
  return reduced ? "off" : "on";
}

function motionOn() {
  return resolveMotion(currentMode(), mq ? mq.matches : false) === "on";
}

let mq = null;

let root = null;
let effectiveMode = null;

function currentMode() {
  return effectiveMode == null ? motionMode() : effectiveMode;
}

function applyMotion() {
  if (typeof document === "undefined") return;
  root = root || document.documentElement;
  root.dataset.motion = resolveMotion(currentMode(), mq ? mq.matches : false);
}

export function setMotionMode(mode) {
  const m = MODES.has(mode) ? mode : "auto";
  effectiveMode = m;
  try {
    localStorage.setItem("ac-motion", m);
  } catch (_) {}
  applyMotion();
}

export function initMotion() {
  if (typeof window === "undefined" || typeof document === "undefined") return;
  if (typeof window.matchMedia === "function") {
    mq = window.matchMedia("(prefers-reduced-motion: reduce)");
    const onChange = () => applyMotion();
    if (typeof mq.addEventListener === "function") mq.addEventListener("change", onChange);
    else if (typeof mq.addListener === "function") mq.addListener(onChange);
    const onStorage = e => {
      if (e.key == null || e.key === "ac-motion") {
        effectiveMode = motionMode();
        applyMotion();
      }
    };
    window.addEventListener("storage", onStorage);
  }
  effectiveMode = motionMode();
  applyMotion();
}

export function lerp(from, to, t) {
  const k = Math.min(1, Math.max(0, t));
  return from + (to - from) * k;
}

export function easeOut(t) {
  const k = Math.min(1, Math.max(0, t));
  return 1 - (1 - k) * (1 - k) * (1 - k);
}

const runs = new WeakMap();

function frameNow() {
  if (typeof performance !== "undefined" && typeof performance.now === "function") return performance.now();
  return Date.now();
}

function cancelRun(state) {
  if (state && state.raf != null && typeof cancelAnimationFrame === "function") cancelAnimationFrame(state.raf);
  if (state) state.raf = null;
}

function renderRunning(el, text, finalText) {
  el.textContent = "";
  const shown = document.createElement("span");
  shown.setAttribute("aria-hidden", "true");
  shown.textContent = text;
  const sr = document.createElement("span");
  sr.className = "sr-only";
  sr.textContent = finalText;
  el.append(shown, sr);
}

export function countTo(el, value, format) {
  if (!el) return;
  const fmt = typeof format === "function" ? format : String;
  const finalText = fmt(value);
  const prev = runs.get(el);
  const from = prev && typeof prev.shown === "function" ? prev.shown() : (prev && Number.isFinite(prev.value) ? prev.value : null);
  if (prev) cancelRun(prev);
  runs.delete(el);

  if (!motionOn() || from == null || !Number.isFinite(value) || from === value) {
    el.textContent = finalText;
    if (Number.isFinite(value)) runs.set(el, { value });
    return;
  }

  const state = { value, raf: null, start: frameNow(), shown: () => last };
  runs.set(el, state);
  renderRunning(el, fmt(from), finalText);

  let last = from;
  const finish = () => {
    if (runs.get(el) === state) {
      cancelRun(state);
      runs.set(el, { value });
      el.textContent = finalText;
    }
  };

  const step = now => {
    if (runs.get(el) !== state) return;
    if (el.isConnected === false) {
      cancelRun(state);
      runs.delete(el);
      return;
    }
    const t = (now - state.start) / DURATION;
    if (t >= 1) {
      finish();
      return;
    }
    const cur = lerp(from, value, easeOut(t));
    last = cur;
    const shown = el.firstChild;
    if (shown && shown.getAttribute("aria-hidden") === "true") shown.textContent = fmt(cur);
    else renderRunning(el, fmt(cur), finalText);
    state.raf = requestAnimationFrame(step);
  };
  state.raf = requestAnimationFrame(step);
}

export function withTransition(update) {
  const run = () => {
    try {
      return Promise.resolve(update());
    } catch (e) {
      return Promise.reject(e);
    }
  };
  if (typeof document !== "undefined" && typeof document.startViewTransition === "function" && motionOn()) {
    try {
      const tr = document.startViewTransition(() => run());
      // A newer transition skips this one; its promises then reject and nobody waits for them.
      for (const p of [tr.ready, tr.finished]) p?.catch?.(() => {});
      if (tr && typeof tr.updateCallbackDone?.then === "function") return tr.updateCallbackDone;
      if (tr && typeof tr.finished?.then === "function") return tr.finished.then(() => undefined, e => { throw e; });
      return Promise.resolve();
    } catch (_) {}
  }
  return run();
}
