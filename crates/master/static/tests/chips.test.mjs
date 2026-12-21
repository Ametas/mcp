import test from "node:test";
import assert from "node:assert/strict";
import { parseChips } from "../js/chips.mjs";

test("parseChips splits every separator", () => {
  assert.deepEqual(parseChips("a,b;c\nd"), ["a", "b", "c", "d"]);
  assert.deepEqual(parseChips("a, b ; c\n d"), ["a", "b", "c", "d"]);
  assert.deepEqual(parseChips("a\r\nb\r\nc"), ["a", "b", "c"]);
});

test("parseChips trims, drops empties, dedupes and keeps order", () => {
  assert.deepEqual(parseChips("  qwen ,, mistral;; qwen\n\nllama "), ["qwen", "mistral", "llama"]);
});

test("parseChips handles empty and null", () => {
  assert.deepEqual(parseChips(""), []);
  assert.deepEqual(parseChips("   , ; \n"), []);
  assert.deepEqual(parseChips(null), []);
  assert.deepEqual(parseChips(undefined), []);
});

function makeDom() {
  class El {
    constructor(tag) {
      this.tagName = tag.toUpperCase();
      this.attrs = {};
      this.children = [];
      this.listeners = {};
      this.value = "";
      this.textContent = "";
      this.focused = false;
    }
    set className(v) { this._class = v; }
    get className() { return this._class || ""; }
    setAttribute(k, v) { this.attrs[k] = String(v); }
    getAttribute(k) { return this.attrs[k]; }
    appendChild(c) { this.children.push(c); c.parent = this; c.ownerDocument = this.ownerDocument; c.tagName && (c.topDocument = this.topDocument); return c; }
    append(...cs) { for (const c of cs) this.appendChild(c); }
    insertBefore(c, ref) { this.appendChild(c); this.children.pop(); this.children.splice(this.children.indexOf(ref), 0, c); }
    // As in a browser, a node taken out of the document loses the focus.
    remove() {
      this.parent.children.splice(this.parent.children.indexOf(this), 1);
      if (this.focused) { this.focused = false; this.ownerDocument.activeElement = null; }
    }
    replaceChildren(...cs) { for (const c of [...this.children]) c.remove(); this.append(...cs); }
    addEventListener(t, fn) { (this.listeners[t] ||= []).push(fn); }
    fire(t, e = {}) {
      e.preventDefault ||= () => { e.defaultPrevented = true; };
      for (const fn of this.listeners[t] || []) fn(e);
    }
    focus() { if (this.ownerDocument.activeElement) this.ownerDocument.activeElement.focused = false; this.focused = true; this.ownerDocument.activeElement = this; }
    querySelectorAll(sel) {
      const cls = sel.split(" ")[0].slice(1);
      const out = [];
      const walk = (el) => {
        for (const c of el.children) {
          if (c.className === cls || (sel.includes(" " + c.tagName.toLowerCase()) && c.tagName.toLowerCase() === sel.split(" ").pop())) out.push(c);
          walk(c);
        }
      };
      walk(this);
      return out;
    }
  }
  const document = {
    createElement: (tag) => new El(tag),
    activeElement: null,
  };
  return { document, El };
}

test("chipInput markup, getter includes unconfirmed text, Enter commits without submit", async () => {
  const { chipInput } = await import("../js/chips.mjs");
  const { document } = makeDom();
  const host = document.createElement("div");
  globalThis.document = document;
  host.ownerDocument = document;
  const ci = chipInput(host, { value: ["a", "b"], suggestions: ["a", "c"], label: "Models" });
  const setDoc = (n) => { n.ownerDocument = document; for (const c of n.children) setDoc(c); };
  setDoc(host.children[0]);
  const root = host.children[0];
  assert.equal(root.className, "chip-input");
  const chips = root.children.filter((c) => c.className === "chip");
  assert.equal(chips.length, 2);
  const input = root.children.find((c) => c.tagName === "INPUT");
  const datalist = root.children.find((c) => c.tagName === "DATALIST");
  assert.equal(datalist.children.length, 1);
  assert.equal(datalist.children[0].value, "c");
  input.value = "model-a";
  assert.deepEqual(ci.value, ["a", "b", "model-a"]);
  let submit = false;
  const e = { key: "Enter", preventDefault: () => { e.defaultPrevented = true; } };
  input.fire("keydown", e);
  assert.equal(e.defaultPrevented, true);
  assert.ok(!submit);
  assert.deepEqual(ci.value, ["a", "b", "model-a"]);
  assert.equal(document.activeElement, input);
  input.value = "next,";
  input.fire("input");
  assert.deepEqual(ci.value, ["a", "b", "model-a", "next"]);
  assert.equal(document.activeElement, input, "typing a comma keeps the focus in the input");
});

test("chipInput notifies on unconfirmed edits and keeps setter silent", async () => {
  const { chipInput } = await import("../js/chips.mjs");
  const { document } = makeDom();
  const host = document.createElement("div");
  globalThis.document = document;
  host.ownerDocument = document;
  const ci = chipInput(host, { value: [] });
  const setDoc2 = (n) => { n.ownerDocument = document; for (const c of n.children) setDoc2(c); };
  setDoc2(host.children[0]);
  const seen = [];
  ci.onChange((v) => seen.push(v));
  const input = host.children[0].children.find((c) => c.tagName === "INPUT");
  input.value = "model-a";
  input.fire("input");
  assert.deepEqual(seen.at(-1), ["model-a"]);
  ci.value = ["x"];
  assert.equal(seen.length, 1);
});
