import test from "node:test";
import assert from "node:assert/strict";
import { parseChips } from "../js/ui.mjs";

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
