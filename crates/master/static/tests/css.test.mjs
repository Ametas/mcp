import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const cssDir = join(here, "..", "css");
const docPath = join(here, "..", "..", "..", "..", "docs", "design", "admin-ui.md");
const base = readFileSync(join(cssDir, "base.css"), "utf8");
const ui = readFileSync(join(cssDir, "ui.css"), "utf8");
const doc = readFileSync(docPath, "utf8");
const files = readdirSync(cssDir).filter((f) => f.endsWith(".css"));

function stripComments(css) {
  return css.replace(/\/\*[\s\S]*?\*\//g, "");
}

test("base.css defines every token of section 5.1 with its documented value", () => {
  const section = doc.slice(doc.indexOf("### 5.1"), doc.indexOf("### 5.2"));
  const block = section.match(/```css\n([\s\S]*?)```/)[1];
  const decls = [...block.matchAll(/(--[a-z0-9-]+)\s*:\s*([^;]+);/g)].map((m) => [
    m[1],
    m[2].replace(/\/\*[\s\S]*?\*\//g, "").trim().replace(/\s+/g, " "),
  ]);
  assert.ok(decls.length > 20, "token block found");
  const root = [...base.matchAll(/:root\s*\{([^}]*)\}/g)].map((m) => m[1]).join("\n");
  const defs = new Map(
    [...root.matchAll(/(--[a-z0-9-]+)\s*:\s*([^;]+);/g)].map((m) => [
      m[1],
      m[2].replace(/\/\*[\s\S]*?\*\//g, "").trim().replace(/\s+/g, " "),
    ]),
  );
  for (const [name, value] of decls) {
    assert.ok(defs.has(name), `${name} is defined in base.css`);
    assert.equal(defs.get(name), value, `${name} has the documented value`);
  }
});

test("every var(--x) without a fallback is defined in base.css", () => {
  const defined = new Set(
    [...base.matchAll(/(--[a-z0-9-]+)\s*:/g)].map((m) => m[1]),
  );
  for (const f of files) {
    const text = stripComments(readFileSync(join(cssDir, f), "utf8"));
    for (const m of text.matchAll(/var\(\s*(--[a-z0-9-]+)\s*(,)?/g)) {
      if (m[2]) continue;
      assert.ok(defined.has(m[1]), `${f}: ${m[1]} is defined in base.css`);
    }
  }
});

test("ui.css styles the eight statuses", () => {
  for (const s of ["queued", "running", "pre_review", "review", "needs_input", "merged", "failed", "cancelled"]) {
    assert.match(ui, new RegExp(`\\.badge\\[data-status=["']?${s}["']?\\]`), `status ${s}`);
  }
  assert.match(ui, /\.badge\[data-status[^\]]*\]::before/);
  assert.match(ui, /\.s-needs_input/);
});

test("ui.css styles every existing and new component class", () => {
  const existing = [
    ".btn", ".btn-ghost", ".btn-danger", ".sm", ".icon-btn", ".card", ".badge", ".chip",
    ".tag", ".table", ".empty", ".dlg-head", ".buttons", ".toast",
  ];
  const fresh = [
    ".btn[aria-busy", ".switch", ".segmented", ".menu", ".chip-input", ".field",
    ".hint", ".error", ".skeleton", ".empty-state", ".table",
  ];
  const code = stripComments(ui);
  for (const sel of [...existing, ...fresh]) {
    assert.ok(code.includes(sel), `ui.css styles ${sel}`);
  }
  assert.match(ui, /@starting-style/);
  assert.match(ui, /transition-behavior:\s*allow-discrete/);
  assert.match(ui, /overlay/);
  assert.match(ui, /html\[data-motion="on"\] dialog/);
  assert.match(ui, /html\[data-motion="on"\] \.menu/);
});

test("ui.css has no !important and no hex colours", () => {
  const code = stripComments(ui);
  assert.equal(code.includes("!important"), false, "no !important");
  assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(code), false, "no hex colours");
  const outsideRoot = code.replace(/:root\s*\{[^}]*\}/g, "");
  assert.equal(/rgba?\(/.test(outsideRoot), false, "no literal rgb colours");
});

test("ui.css has touch and mobile media queries", () => {
  assert.match(ui, /@media\s*\(pointer:\s*coarse\)/);
  const coarse = ui.slice(ui.indexOf("(pointer: coarse)"));
  assert.match(coarse, /44px/);
  const narrow = ui.slice(ui.indexOf("(max-width: 700px)"));
  assert.match(narrow, /16px/);
  assert.match(narrow, /attr\(data-label\)/);
});

test("braces are balanced in every stylesheet", () => {
  for (const f of files) {
    const text = stripComments(readFileSync(join(cssDir, f), "utf8"));
    let depth = 0;
    for (const ch of text) {
      if (ch === "{") depth++;
      if (ch === "}") depth--;
      assert.ok(depth >= 0, `${f}: unmatched }`);
    }
    assert.equal(depth, 0, `${f}: balanced braces`);
  }
});

test("classes used by the modules have a style, and views do not restyle each other", () => {
  const all = files.map((f) => [f, stripComments(readFileSync(join(cssDir, f), "utf8"))]);
  const css = all.map(([, text]) => text).join("\n");
  // Parts that are invisible without a rule: they have no text of their own.
  for (const name of ["meter", "ov-meter", "share-track", "dot", "run-line", "tab-underline", "skeleton", "switch"]) {
    assert.match(css, new RegExp(`\\.${name}\\b[^{]*\\{[^}]*(background|width|height)`), `.${name} is styled`);
  }
  assert.match(css, /\.meter > i\s*\{[^}]*background/, "the fill of .meter is styled");
  const owner = new Map();
  for (const [file, text] of all) {
    if (["base.css", "ui.css", "motion.css", "shell.css"].includes(file)) continue;
    for (const [, selectors] of text.replace(/@media[^{]*\{/g, "}").matchAll(/\}\s*([^{}@]+)\{/g)) {
      for (const selector of selectors.split(",").map((x) => x.trim()).filter((x) => /^\.[\w-]+$/.test(x))) {
        const first = owner.get(selector) ?? file;
        assert.equal(file, first, `${selector} is defined in ${first} and in ${file}`);
        owner.set(selector, file);
      }
    }
  }
});
