import test from "node:test";
import assert from "node:assert/strict";
import { noticeTtlPayload, reminderDelayPayload } from "../js/settings.mjs";

test("notice TTL form posts minutes as a number", () => {
  assert.deepEqual(noticeTtlPayload("60"), { minutes: 60 });
  assert.deepEqual(noticeTtlPayload("0"), { minutes: 0 });
  assert.deepEqual(noticeTtlPayload("2820"), { minutes: 2820 });
  assert.equal(typeof noticeTtlPayload("60").minutes, "number");
});

test("reminder delay form posts minutes as a number and accepts zero", () => {
  assert.deepEqual(reminderDelayPayload("30"), { minutes: 30 });
  assert.deepEqual(reminderDelayPayload("0"), { minutes: 0 });
  assert.deepEqual(reminderDelayPayload("1440"), { minutes: 1440 });
  assert.equal(typeof reminderDelayPayload("30").minutes, "number");
});

test("reminder delay form submits zero to the reminder-delay route", async () => {
  const listeners = new Map();
  const input = { value: "0", defaultValue: "30" };
  const element = (form) => (name, fn) => {
    if (form && name === "submit") listeners.set(form, fn);
  };
  const reminderForm = {
    elements: { minutes: input },
    addEventListener: element("reminderDelayForm"),
  };
  const otherForm = () => ({ elements: {}, addEventListener: element(null) });
  const ids = {
    reminderDelayForm: reminderForm,
    currencyForm: otherForm(),
    noticeTtlForm: otherForm(),
    "reminder-delay-input": input,
    reminderDelayErr: { textContent: "" },
  };
  const stub = () => {
    const target = function () {};
    target.addEventListener = () => {};
    return new Proxy(target, {
      get: (_, key) => {
        if (key === Symbol.toPrimitive) return () => "";
        if (key === "then") return undefined;
        if (key === "constructor") return Object;
        return stub();
      },
      set: () => true,
    });
  };
  const previous = {};
  for (const name of ["window", "document", "localStorage"]) previous[name] = globalThis[name];
  globalThis.window = stub();
  globalThis.localStorage = { getItem: () => null, setItem: () => {} };
  globalThis.document = {
    getElementById: id => ids[id] || stub(),
    addEventListener: () => {},
    querySelectorAll: () => [],
    createElement: () => stub(),
    body: stub(),
  };
  const calls = [];
  const realFetch = globalThis.fetch;
  globalThis.fetch = async (url, opts) => {
    calls.push({ url, opts });
    return { ok: true, text: async () => "" };
  };
  try {
    const { mount } = await import("../js/settings.mjs");
    mount({ innerHTML: "", querySelector: () => null, addEventListener: () => {} });
    const submit = listeners.get("reminderDelayForm");
    assert.ok(submit, "reminder form has a submit handler");
    await submit({ preventDefault: () => {}, target: reminderForm });
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, "api/reminder-delay");
    assert.equal(calls[0].opts.method, "POST");
    assert.deepEqual(JSON.parse(calls[0].opts.body), { minutes: 0 });
    assert.equal(input.defaultValue, "0");
  } finally {
    globalThis.fetch = realFetch;
    for (const [name, value] of Object.entries(previous)) {
      if (value === undefined) delete globalThis[name];
      else globalThis[name] = value;
    }
  }
});
