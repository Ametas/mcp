/* Dialogs and inputs: see docs/design/admin-ui.md, section 5.3. */
export {};

/* ---------- chip input ---------- */

export function parseChips(text) {
  if (text == null) return [];
  const seen = new Set();
  const out = [];
  for (const raw of String(text).split(/[,;\r\n]+/)) {
    const item = raw.trim();
    if (!item || seen.has(item)) continue;
    seen.add(item);
    out.push(item);
  }
  return out;
}

export function chipInput(el, { value = [], suggestions = [], placeholder = "", label = "" } = {}) {
  const root = document.createElement("div");
  root.className = "chip-input";
  const listId = `chip-list-${Math.random().toString(36).slice(2, 9)}`;
  const dataList = document.createElement("datalist");
  dataList.id = listId;
  const input = document.createElement("input");
  input.type = "text";
  input.placeholder = placeholder;
  input.setAttribute("aria-label", label);
  input.setAttribute("list", listId);
  const listeners = new Set();
  let items = parseChips((value || []).join(","));
  let focusAfterRender = null;

  const notify = () => {
    for (const fn of listeners) fn(items.slice());
  };
  const syncSuggestions = () => {
    const chosen = new Set(items);
    dataList.replaceChildren();
    for (const s of suggestions || []) {
      if (chosen.has(s)) continue;
      const opt = document.createElement("option");
      opt.value = s;
      dataList.appendChild(opt);
    }
  };
  const render = (focusTarget) => {
    const btn = focusTarget === "input" ? input : focusTarget;
    root.replaceChildren();
    items.forEach((name, i) => {
      const chip = document.createElement("span");
      chip.className = "chip";
      const text = document.createElement("span");
      text.textContent = name;
      const remove = document.createElement("button");
      remove.type = "button";
      remove.setAttribute("aria-label", `Убрать ${name}`);
      remove.textContent = "×";
      remove.addEventListener("click", () => {
        items.splice(i, 1);
        const next = items[i] ? root.querySelectorAll(".chip button")[i] : "input";
        render(next);
        notify();
      });
      chip.appendChild(text);
      chip.appendChild(remove);
      root.appendChild(chip);
    });
    root.appendChild(input);
    root.appendChild(dataList);
    syncSuggestions();
    if (btn === input) input.focus();
    else if (btn) btn.focus();
  };

  const add = (text) => {
    const next = parseChips(text);
    if (!next.length) return;
    const seen = new Set(items);
    let changed = false;
    for (const n of next) {
      if (seen.has(n)) continue;
      seen.add(n);
      items.push(n);
      changed = true;
    }
    if (changed) {
      render();
      notify();
    }
  };

  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      if (input.value.trim()) {
        add(input.value);
        input.value = "";
        syncSuggestions();
      }
    } else if (e.key === "Backspace" && input.value === "" && items.length) {
      items.pop();
      render(input);
      notify();
    }
  });
  input.addEventListener("input", () => {
    if (/[,;\r\n]/.test(input.value)) {
      const trailing = /[,;\r\n]$/.test(input.value);
      const parts = input.value.split(/[,;\r\n]+/);
      const tail = trailing ? "" : parts.pop();
      add(parts.filter(Boolean).join(","));
      input.value = tail || "";
    }
    syncSuggestions();
  });
  input.addEventListener("blur", () => {
    if (input.value.trim()) {
      add(input.value);
      input.value = "";
      syncSuggestions();
    }
  });
  input.addEventListener("paste", (e) => {
    const text = e.clipboardData && e.clipboardData.getData("text");
    if (text && /[,;\r\n]/.test(text)) {
      e.preventDefault();
      add((input.value ? input.value + "," : "") + text);
      input.value = "";
      syncSuggestions();
    }
  });

  render();
  el.replaceChildren(root);

  return {
    get value() {
      const typed = parseChips(input.value);
      const seen = new Set(items);
      const out = items.slice();
      for (const t of typed) {
        if (!seen.has(t)) {
          seen.add(t);
          out.push(t);
        }
      }
      return out;
    },
    set value(list) {
      items = parseChips((list || []).join(","));
      input.value = "";
      render();
    },
    onChange(fn) {
      if (typeof fn === "function") listeners.add(fn);
    },
  };
}
