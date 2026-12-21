import test from "node:test";
import assert from "node:assert/strict";
import { resolveMotion, lerp, easeOut } from "../js/motion.mjs";

test("resolveMotion: explicit on/off always win", () => {
  assert.equal(resolveMotion("on", false), "on");
  assert.equal(resolveMotion("on", true), "on");
  assert.equal(resolveMotion("off", false), "off");
  assert.equal(resolveMotion("off", true), "off");
});

test("resolveMotion: auto follows reduced motion", () => {
  assert.equal(resolveMotion("auto", false), "on");
  assert.equal(resolveMotion("auto", true), "off");
});

test("lerp interpolates and clamps t", () => {
  assert.equal(lerp(0, 10, -1), 0);
  assert.equal(lerp(0, 10, 0), 0);
  assert.equal(lerp(0, 10, 0.5), 5);
  assert.equal(lerp(0, 10, 1), 10);
  assert.equal(lerp(0, 10, 2), 10);
});

test("easeOut at key points and clamps t", () => {
  assert.equal(easeOut(-1), 0);
  assert.equal(easeOut(0), 0);
  assert.equal(easeOut(0.5), 0.875);
  assert.equal(easeOut(1), 1);
  assert.equal(easeOut(2), 1);
});

test("easeOut never decreases", () => {
  let prev = -Infinity;
  for (let i = 0; i <= 100; i++) {
    const v = easeOut(i / 100);
    assert.ok(v >= prev, `decreased at ${i}`);
    prev = v;
  }
});
