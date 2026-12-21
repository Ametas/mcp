import test from "node:test";
import assert from "node:assert/strict";
import { parseTaskHash, taskHash } from "../js/route.mjs";

test("parseTaskHash parses task hashes", () => {
  assert.equal(parseTaskHash("#task-42"), 42);
  assert.equal(parseTaskHash("#task-0"), 0);
  assert.equal(parseTaskHash("#task-12x"), null);
  assert.equal(parseTaskHash("#tasks"), null);
  assert.equal(parseTaskHash("#task-"), null);
  assert.equal(parseTaskHash(""), null);
  assert.equal(parseTaskHash(null), null);
});

test("taskHash formats task hashes", () => {
  assert.equal(taskHash(42), "#task-42");
  assert.equal(parseTaskHash(taskHash(7)), 7);
});
