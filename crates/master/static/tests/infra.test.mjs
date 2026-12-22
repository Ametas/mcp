import test from "node:test";
import assert from "node:assert/strict";
import { fits, workerView, sortWorkers } from "../js/workers.mjs";
import { validateSandboxForm } from "../js/sandboxes.mjs";

test("fits returns zero for zero capacity, per-task memory or slots", () => {
  assert.equal(fits(0, 512, 4), 0);
  assert.equal(fits(4096, 0, 4), 0);
  assert.equal(fits(4096, 512, 0), 0);
  assert.equal(fits(null, 512, 4), 0);
});

test("fits returns zero when one task is larger than capacity", () => {
  assert.equal(fits(1024, 2048, 4), 0);
  assert.equal(fits(1024, 1025, 4), 0);
});

test("fits is limited by capacity or slots", () => {
  assert.equal(fits(8192, 1024, 3), 3);
  assert.equal(fits(4096, 1024, 8), 4);
  assert.equal(fits(4096, 1536, 8), 2);
});

test("workerView for a coder shows sandboxes, memory and fits", () => {
  const worker = {
    name: "worker-01", role: "coder", version: "1.2.3", online: true, conflict: false,
    last_seen_sec: 4, slots_total: 4, slots_busy: 1,
    memory_capacity_mb: 8192, memory_used_mb: 2048, memory_reserved_mb: 3072,
  };
  const d = {
    review: { memory_mb: 1536 },
    sandboxes: [
      { name: "rust", memory_mb: 1024, enabled: true },
      { name: "disabled", memory_mb: 512, enabled: false },
    ],
  };
  const html = workerView(worker, d);
  assert.equal(typeof html, "string");
  assert.match(html, /worker-01/);
  assert.match(html, /кодер/);
  assert.match(html, /на связи/);
  assert.match(html, /2 ГБ из 8 ГБ/);
  assert.match(html, /rust/);
  assert.match(html, /→ 4/);
  assert.doesNotMatch(html, /disabled/);
  assert.equal((html.match(/class="w-slot(?: busy)?"/g) || []).length, 4);
  assert.equal((html.match(/class="w-slot busy"/g) || []).length, 1);
});

test("workerView for a reviewer uses the pre-review memory limit", () => {
  const worker = {
    name: "review-01", role: "reviewer", version: "1", online: true, conflict: false,
    last_seen_sec: 1, slots_total: 2, slots_busy: 0,
    memory_capacity_mb: 4096, memory_used_mb: 1024, memory_reserved_mb: 1536,
  };
  const d = {
    review: { memory_mb: 1536 },
    sandboxes: [{ name: "rust", memory_mb: 1024, enabled: true }],
  };
  const html = workerView(worker, d);
  assert.match(html, /ревьюер/);
  assert.match(html, /пред-ревью/);
  assert.match(html, /на ревью/);
  assert.match(html, /→ 2/);
  assert.doesNotMatch(html, /rust/);
});

test("workerView for an offline worker shows the offline status", () => {
  const worker = {
    name: "worker-02", role: "coder", version: "1", online: false, conflict: false,
    last_seen_sec: 300, slots_total: 1, slots_busy: 0,
    memory_capacity_mb: 2048, memory_used_mb: 0, memory_reserved_mb: 0,
  };
  const html = workerView(worker, { sandboxes: [] });
  assert.match(html, /offline/);
  assert.match(html, /нет связи 5 мин/);
});

test("workerView shows that memory is not measured when numbers are missing", () => {
  const worker = {
    name: "worker-03", role: "coder", version: "1", online: true, conflict: false,
    last_seen_sec: 1, slots_total: 2, slots_busy: 0,
    memory_capacity_mb: null, memory_used_mb: null, memory_reserved_mb: 0,
  };
  const html = workerView(worker, { sandboxes: [{ name: "rust", memory_mb: 1024, enabled: true }] });
  assert.match(html, /память не измеряется/);
  assert.doesNotMatch(html, /w-mem-bar/);
});

test("workerView keeps capacity and reservation when usage is not measured", () => {
  const worker = {
    name: "worker-04", role: "coder", version: "1", online: true, conflict: false,
    last_seen_sec: 1, slots_total: 4, slots_busy: 1,
    memory_capacity_mb: 8192, memory_used_mb: null, memory_reserved_mb: 2048,
  };
  const html = workerView(worker, { sandboxes: [] });
  assert.match(html, /память не измеряется/);
  assert.match(html, /зарезервировано 2 ГБ из 8 ГБ/);
  assert.match(html, /w-mem-reserved/);
  assert.doesNotMatch(html, /w-mem-used/);
});

test("sortWorkers orders coders, then reviewers, then offline workers", () => {
  const list = [
    { name: "off-coder", role: "coder", online: false },
    { name: "reviewer", role: "reviewer", online: true },
    { name: "coder-b", role: "coder", online: true },
    { name: "coder-a", role: "coder", online: true },
    { name: "off-reviewer", role: "reviewer", online: false },
  ];
  assert.deepEqual(sortWorkers(list).map(w => w.name), [
    "coder-a", "coder-b", "reviewer", "off-coder", "off-reviewer",
  ]);
});

const validForm = {
  name: "rust", models: ["model-a"], default_model: "model-a", memory_mb: 1024, cpus: 2,
};

test("sandbox form validation accepts a valid form", () => {
  assert.deepEqual(validateSandboxForm(validForm), { ok: true });
  assert.deepEqual(validateSandboxForm({ ...validForm, memory_mb: 256, cpus: 0.1 }), { ok: true });
});

test("sandbox form validation requires a name", () => {
  for (const name of ["", "   "]) {
    const res = validateSandboxForm({ ...validForm, name });
    assert.equal(res.ok, false);
    assert.equal(res.field, "name");
    assert.equal(res.tab, "basic");
  }
});

test("sandbox form validation requires at least one model", () => {
  const res = validateSandboxForm({ ...validForm, models: [] });
  assert.equal(res.ok, false);
  assert.equal(res.field, "models");
  assert.equal(res.tab, "basic");
});

test("sandbox form validation requires the default model from the selected models", () => {
  for (const default_model of ["other", ""]) {
    const res = validateSandboxForm({ ...validForm, default_model });
    assert.equal(res.ok, false);
    assert.equal(res.field, "default_model");
    assert.equal(res.tab, "basic");
  }
});

test("sandbox form validation requires memory of at least 256 MB", () => {
  for (const memory_mb of [255, 0, -1, "", "abc"]) {
    const res = validateSandboxForm({ ...validForm, memory_mb });
    assert.equal(res.ok, false);
    assert.equal(res.field, "memory_mb");
    assert.equal(res.tab, "resources");
  }
});

test("sandbox form validation requires positive CPU", () => {
  for (const cpus of [0, -1, "", "abc"]) {
    const res = validateSandboxForm({ ...validForm, cpus });
    assert.equal(res.ok, false);
    assert.equal(res.field, "cpus");
    assert.equal(res.tab, "resources");
  }
});

test("workerView for a built-in reviewer uses 128 MB and slots", () => {
  const worker = {
    name: "review-01", role: "reviewer", version: "1", online: true, conflict: false,
    last_seen_sec: 1, slots_total: 6, slots_busy: 0,
    memory_capacity_mb: 16000, memory_used_mb: 0, memory_reserved_mb: 0,
  };
  const html = workerView(worker, { review: { engine: "builtin", memory_mb: 1536 }, sandboxes: [] });
  assert.match(html, /0\.1 ГБ на ревью/);
  assert.match(html, /→ 6/);
});

test("review settings card shows only the fields of the chosen mode", async () => {
  const { checkCardHtml } = await import("../js/settings.mjs");
  const base = { enabled: true, model: "rev", max_rounds: 2, timeout_min: 10, memory_mb: 512, cpus: 1, engine: "builtin", max_steps: 40, effort: null };
  const capacity = { rev: { keys: 1 } };
  const builtin = checkCardHtml("review", capacity, ["rev"], base, null);
  assert.match(builtin, /name="max_steps"/);
  assert.match(builtin, /data-check-engine="review"/);
  assert.match(builtin, /Читает код без контейнера/);
  assert.equal((builtin.match(/data-open-only hidden/g) || []).length, 2);
  assert.equal(builtin.indexOf("data-builtin-only hidden"), -1);
  const open = checkCardHtml("review", capacity, ["rev"], { ...base, engine: "opencode" }, null);
  assert.match(open, /Полный агент, занимает память ниже на каждое ревью/);
  assert.equal(open.indexOf("data-open-only hidden"), -1);
  assert.match(open, /name="memory_mb"/);
  assert.equal((open.match(/data-builtin-only hidden/g) || []).length, 1);
  assert.match(open, /data-builtin-only hidden><span class="label">Максимум шагов/);
});
