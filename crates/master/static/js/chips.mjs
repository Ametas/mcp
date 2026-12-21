/* Input for a list of names shown as chips: see docs/design/admin-ui.md, section 5.3. */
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
  const doc = el.ownerDocument || document;
  const root = doc.createElement("div");
  root.className = "chip-input";
  const listId = `chip-list-${Math.random().toString(36).slice(2, 9)}`;
  const dataList = doc.createElement("datalist");
  dataList.id = listId;
  const input = doc.createElement("input");
  input.type = "text";
  input.placeholder = placeholder;
  input.setAttribute("aria-label", label);
  input.setAttribute("list", listId);
  const listeners = new Set();
  let items = parseChips((value || []).join(","));

  const effective = () => {
    const typed = parseChips(input.value);
    if (!typed.length) return items.slice();
    const seen = new Set(items);
    const out = items.slice();
    for (const t of typed) {
      if (seen.has(t)) continue;
      seen.add(t);
      out.push(t);
    }
    return out;
  };
  const notify = () => {
    for (const fn of listeners) fn(effective());
  };
  const syncSuggestions = () => {
    const chosen = new Set(effective());
    dataList.replaceChildren();
    for (const s of (typeof suggestions === "function" ? suggestions() : suggestions) || []) {
      if (chosen.has(s)) continue;
      const opt = doc.createElement("option");
      opt.value = s;
      dataList.appendChild(opt);
    }
  };
  const focusChipButton = (index) => {
    const buttons = root.querySelectorAll(".chip button");
    const btn = buttons[index];
    if (btn) btn.focus();
    else input.focus();
  };
  // The input stays in the document: taking it out would drop the focus while typing.
  root.append(input, dataList);
  const render = () => {
    for (const chip of root.querySelectorAll(".chip")) chip.remove();
    items.forEach((name, i) => {
      const chip = doc.createElement("span");
      chip.className = "chip";
      const text = doc.createElement("span");
      text.textContent = name;
      const remove = doc.createElement("button");
      remove.type = "button";
      remove.setAttribute("aria-label", `Убрать ${name}`);
      remove.textContent = "×";
      remove.addEventListener("click", () => {
        items.splice(i, 1);
        render();
        syncSuggestions();
        focusChipButton(i);
        notify();
      });
      chip.appendChild(text);
      chip.appendChild(remove);
      root.insertBefore(chip, input);
    });
    syncSuggestions();
  };

  const add = (text) => {
    const next = parseChips(text);
    if (!next.length) return false;
    const seen = new Set(items);
    let changed = false;
    for (const n of next) {
      if (seen.has(n)) continue;
      seen.add(n);
      items.push(n);
      changed = true;
    }
    return changed;
  };
  const commit = (text) => {
    const changed = add(text);
    if (changed) render();
    else syncSuggestions();
    if (changed) notify();
  };

  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      const pending = input.value;
      if (pending.trim()) {
        input.value = "";
        commit(pending);
        input.focus();
      }
    } else if (e.key === "Backspace" && input.value === "" && items.length) {
      items.pop();
      render();
      input.focus();
      notify();
    }
  });
  input.addEventListener("input", () => {
    const pending = input.value;
    const parts = pending.split(/[,;\r\n]+/);
    const trailing = /[,;\r\n]$/.test(pending);
    const tail = trailing ? "" : parts.pop();
    const committed = add(parts.join(","));
    input.value = tail || "";
    if (committed) render();
    else syncSuggestions();
    notify();
  });
  input.addEventListener("blur", () => {
    const pending = input.value;
    if (pending.trim()) {
      input.value = "";
      commit(pending);
    }
  });
  input.addEventListener("paste", (e) => {
    const text = e.clipboardData && e.clipboardData.getData("text");
    if (text && /[,;\r\n]/.test(text)) {
      e.preventDefault();
      const pending = input.value;
      input.value = "";
      commit((pending ? pending + "," : "") + text);
    }
  });

  render();
  el.replaceChildren(root);

  return {
    get value() {
      return effective();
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
