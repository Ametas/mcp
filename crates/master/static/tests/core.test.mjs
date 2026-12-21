import test from "node:test";
import assert from "node:assert/strict";
import { esc, secs, tok, money, cacheHit, idleSec, errorText } from "../js/core.mjs";

test("esc escapes HTML special characters", () => {
  assert.equal(esc(`<a href="x">&'`), "&lt;a href=&quot;x&quot;&gt;&amp;&#39;");
  assert.equal(esc(null), "");
  assert.equal(esc(undefined), "");
  assert.equal(esc(42), "42");
});

test("secs formats durations", () => {
  assert.equal(secs(0), "0 с");
  assert.equal(secs(-5), "0 с");
  assert.equal(secs(59), "59 с");
  assert.equal(secs(60), "1 мин");
  assert.equal(secs(90), "2 мин");
  assert.equal(secs(3600), "1 ч");
  assert.equal(secs(86400), "1 д");
});

test("tok formats token counts", () => {
  assert.equal(tok(null), "—");
  assert.equal(tok(undefined), "—");
  assert.equal(tok(999), "999");
  assert.equal(tok(1000), "1.0k");
  assert.equal(tok(1500), "1.5k");
  assert.equal(tok(9999), "10.0k");
  assert.equal(tok(10000), "10k");
  assert.equal(tok(1e6), "1.0M");
  assert.equal(tok(1500000), "1.5M");
});

test("money formats currency values", () => {
  assert.equal(money(0, "$"), "$0.00");
  assert.equal(money(0.001, "$"), "$0.0010");
  assert.equal(money(1.234, "$"), "$1.23");
  assert.equal(money(1.234, "€"), "1.23 €");
  assert.equal(money(0.001, "€"), "0.0010 €");
});

test("cacheHit calculates cache hit percent", () => {
  assert.equal(cacheHit(null), "—");
  assert.equal(cacheHit({ cache_hit_percent: 42.6 }), "43%");
  assert.equal(cacheHit({ input_tokens: 10, cache_read_tokens: 80, cache_write_tokens: 10 }), "80%");
  assert.equal(cacheHit({ input_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0 }), "—");
});

test("idleSec normalizes idle seconds and last event time", () => {
  assert.equal(idleSec(null), null);
  assert.equal(idleSec({ idle_sec: 5 }), 5);
  assert.equal(idleSec({ idle_sec: -3 }), 0);
  assert.equal(idleSec({ last_event_unix: 100 }, 130), 30);
  assert.equal(idleSec({ last_event_unix: 100 }, "1970-01-01T00:02:10Z"), 30);
  assert.equal(idleSec({ last_event_unix: 200 }, 130), 0);
  assert.equal(idleSec({}), null);
  assert.equal(idleSec({ last_event_unix: 100 }, "not a date"), null);
});

test("errorText reads server errors", () => {
  assert.equal(errorText(400, "Bad Request", '{"error": "плохой ключ"}'), "плохой ключ");
  assert.equal(errorText(400, "Bad Request", '{"detail": "нет"}'), '{"detail": "нет"}');
  assert.equal(errorText(422, "Unprocessable Entity", "  модель не найдена  "), "модель не найдена");
  assert.equal(errorText(500, "Internal Server Error", "<html><body>oops</body></html>"), "500 Internal Server Error");
  assert.equal(errorText(404, "Not Found", ""), "404 Not Found");
  assert.equal(errorText(400, "Bad Request", "   \n "), "400 Bad Request");
  assert.equal(errorText(400, "Bad Request", "x".repeat(1000)).length, 300);
});
