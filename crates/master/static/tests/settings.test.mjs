import test from "node:test";
import assert from "node:assert/strict";
import { noticeTtlPayload } from "../js/settings.mjs";

test("notice TTL form posts minutes as a number", () => {
  assert.deepEqual(noticeTtlPayload("60"), { minutes: 60 });
  assert.deepEqual(noticeTtlPayload("0"), { minutes: 0 });
  assert.deepEqual(noticeTtlPayload("2820"), { minutes: 2820 });
  assert.equal(typeof noticeTtlPayload("60").minutes, "number");
});
