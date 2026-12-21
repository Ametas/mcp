// The sandbox has no browser, so this checks what breaks a page at load time:
// every named import must exist, and every view must mount and render without throwing.
import test from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";

const dir = new URL("../js/", import.meta.url);
const files = readdirSync(dir).filter((f) => f.endsWith(".mjs"));

// A stand-in for any DOM object: every property and call gives another stand-in.
function anything() {
  const own = new Map();
  const node = new Proxy(function () {}, {
    get(_, key) {
      if (own.has(key)) return own.get(key);
      if (key === Symbol.iterator) return function* () {};
      if (key === Symbol.toPrimitive) return (hint) => (hint === "number" ? 0 : "");
      if (key === "then") return undefined;
      if (key === "length" || key === "nodeType") return 0;
      // Lists are empty and tree walks end, so loops over the fake DOM stop.
      if (/^(children|childNodes|options|elements|attributes)$/.test(String(key))) return [];
      if (/^(getAttributeNames|getAnimations|querySelectorAll|getElementsByClassName)$/.test(String(key))) return () => [];
      if (/^(firstChild|firstElementChild|nextSibling|nextElementSibling|parentElement|parentNode|nextNode)$/.test(String(key))) return key === "nextNode" ? () => null : null;
      if (/^(closest|getAttribute)$/.test(String(key))) return () => null;
      if (/^(contains|hasAttribute|matches)$/.test(String(key))) return () => false;
      if (/^(value|defaultValue|textContent|innerHTML|className|id|hash|href|search|pathname)$/.test(String(key))) return "";
      const child = anything();
      own.set(key, child);
      return child;
    },
    set(_, key, value) { own.set(key, value); return true; },
    apply: () => anything(),
    construct: () => anything(),
    has: () => true,
  });
  return node;
}

const now = "2026-01-01T00:00:00Z";
// Same shape as `/api/overview`, see `build()` in crates/master/src/admin.rs.
const period = {
  cost_usd: 0, tokens: 0, runs: 0, input_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0,
  output_tokens: 0, reasoning_tokens: 0, cache_hit_percent: null, groups: [],
};
const data = {
  now, currency: "$", counts: {}, tasks: [], workers: [], events: [], keys: [], sandboxes: [], models: {}, builds: [],
  review: null, spec_check: { enabled: false, model: "" }, telegram_login: false,
  github: { connected: false, public_url_set: true }, usage: { today: period, week: period, total: period, days: [] },
};

test("every named import exists in the module it comes from", async () => {
  installDom();
  for (const file of files.filter((f) => f !== "main.mjs")) await import(new URL(file, dir));
  for (const file of files) {
    const source = readFileSync(new URL(file, dir), "utf8").replace(/\/\*[\s\S]*?\*\//g, "").replace(/^\s*\/\/.*$/gm, "");
    for (const [, names, from] of source.matchAll(/^import\s*\{([^}]*)\}\s*from\s*["']\.\/([^"']+)["']/gm)) {
      const exported = await import(new URL(from, dir));
      for (const name of names.split(",").map((n) => n.trim().split(/\s+as\s+/)[0]).filter(Boolean)) {
        assert.ok(name in exported, `${file} imports ${name}, but ${from} does not export it`);
      }
    }
  }
});

function installDom() {
  for (const name of ["window", "document", "localStorage", "history", "location", "CSS", "matchMedia", "requestAnimationFrame", "getComputedStyle", "MutationObserver", "ResizeObserver", "IntersectionObserver"]) {
    Object.defineProperty(globalThis, name, { value: anything(), configurable: true, writable: true });
  }
}

for (const view of ["overview", "tasks", "usage", "workers", "sandboxes", "keys", "settings"]) {
  test(`${view} mounts and renders empty data`, async () => {
    installDom();
    const module = await import(new URL(`${view}.mjs`, dir));
    module.mount(anything());
    if (module.render) module.render(structuredClone(data));
  });
}
