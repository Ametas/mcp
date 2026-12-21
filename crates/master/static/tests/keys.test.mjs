import test from "node:test";
import assert from "node:assert/strict";
import { priceBody, checkDraft } from "../js/keys.mjs";

test("priceBody: both empty means the key's default prices", () => {
  const body = priceBody(["a", "b"], { a: { input: "", output: "" }, b: { input: " ", output: "" } }, { input: 1, output: 2 });
  assert.deepEqual({ ...body }, {});
  assert.equal(Object.getPrototypeOf(body), null);
});

test("priceBody: a removed model is left out and one filled price takes the default for the other", () => {
  const draft = {
    a: { input: "3", output: "" },
    b: { input: "", output: "7" },
    gone: { input: "1", output: "1" },
  };
  const body = priceBody(["a", "b"], draft, { input: 1, output: 2 });
  assert.deepEqual({ ...body }, { a: { input: 3, output: 2 }, b: { input: 1, output: 7 } });
  assert.equal("gone" in body, false);
});

test("priceBody: a model named __proto__ is a plain own property", () => {
  const draft = new Map([["__proto__", { input: "5", output: "" }]]);
  const body = priceBody(["__proto__"], draft, { input: 0.5, output: 1 });
  assert.equal(Object.prototype.hasOwnProperty.call(body, "__proto__"), true);
  assert.deepEqual(body["__proto__"], { input: 5, output: 1 });
  assert.equal({}.input, undefined);
  assert.equal(Object.getPrototypeOf(body), null);
});

test("checkDraft: switch on without a model is not valid and is saved off", () => {
  const saved = { enabled: false, model: null };
  const d = checkDraft(saved, { enabled: true }, "spec");
  assert.equal(d.valid, false);
  assert.equal(d.dirty, true);
  assert.deepEqual(d.body, { enabled: false, model: null });
});

test("checkDraft: choosing a model while the switch is off turns the switch on", () => {
  const saved = { enabled: false, model: null };
  const d = checkDraft(saved, { model: "cheap" }, "spec");
  assert.equal(d.dirty, true);
  assert.equal(d.valid, true);
  assert.deepEqual(d.body, { enabled: true, model: "cheap" });
});

test("checkDraft: unchanged saved config is not dirty", () => {
  const saved = { enabled: true, model: "cheap" };
  const d = checkDraft(saved, {}, "spec");
  assert.equal(d.dirty, false);
  assert.equal(d.valid, true);
  assert.deepEqual(d.body, { enabled: true, model: "cheap" });
  const r = { enabled: true, model: "rev", max_rounds: 2, timeout_min: 10, memory_mb: 512, cpus: 1 };
  const dr = checkDraft(r, {}, "review");
  assert.equal(dr.dirty, false);
  assert.deepEqual(dr.body, { enabled: true, model: "rev", max_rounds: 2, timeout_min: 10, memory_mb: 512, cpus: 1 });
});

test("checkDraft: changed limits make it dirty and are numbers in the body", () => {
  const saved = { enabled: true, model: "rev", max_rounds: 2, timeout_min: 10, memory_mb: 512, cpus: 1 };
  const d = checkDraft(saved, { max_rounds: "4", cpus: "0.5" }, "review");
  assert.equal(d.dirty, true);
  assert.equal(d.valid, true);
  assert.deepEqual(d.body, { enabled: true, model: "rev", max_rounds: 4, timeout_min: 10, memory_mb: 512, cpus: 0.5 });
});
