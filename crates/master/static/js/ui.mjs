/* Dialogs and inputs: see docs/design/admin-ui.md, section 5.3. */
export function openDialog(dialog) {
  const form = dialog.querySelector("form");
  const snapshot = form ? new FormData(form) : null;
  if (!dialog._dismissBound) {
    dialog._dismissBound = true;
    let down = false;
    dialog.addEventListener("pointerdown", e => {
      down = e.target === dialog;
    });
    dialog.addEventListener("click", e => {
      const onBackdrop = down && e.target === dialog;
      down = false;
      if (!onBackdrop) return;
      if (dialog._snapshot && formChanged(dialog, dialog._snapshot)) return;
      dialog.close();
    });
  }
  dialog._snapshot = snapshot;
  if (!dialog.open) dialog.showModal();
}

function formChanged(dialog, snapshot) {
  const form = dialog.querySelector("form");
  if (!form) return false;
  const current = new FormData(form);
  const sig = fd => [...fd].filter(([, v]) => typeof v === "string").map(([k, v]) => k + "\u0000" + v).join("\u0001");
  return sig(current) !== sig(snapshot);
}

function ensureConfirmDialog() {
  let dialog = document.getElementById("confirmDialog");
  if (dialog) return dialog;
  dialog = document.createElement("dialog");
  dialog.id = "confirmDialog";
  dialog.className = "confirm";

  const head = document.createElement("div");
  head.className = "dlg-head";
  const title = document.createElement("h3");
  title.id = "confirmTitle";
  head.appendChild(title);

  const text = document.createElement("p");
  text.id = "confirmText";

  const buttons = document.createElement("div");
  buttons.className = "buttons";
  const cancel = document.createElement("button");
  cancel.type = "button";
  cancel.className = "btn-ghost";
  cancel.textContent = "Отмена";
  const action = document.createElement("button");
  action.type = "button";
  action.className = "btn";
  buttons.append(cancel, action);

  dialog.append(head, text, buttons);
  dialog.setAttribute("aria-labelledby", title.id);
  dialog.setAttribute("aria-describedby", text.id);
  document.body.appendChild(dialog);

  dialog._parts = { title, text, cancel, action };
  return dialog;
}

/* Puts every `.menu` popover next to its button, inside the window. Called once. */
export function initMenus() {
  document.addEventListener("toggle", (e) => {
    const menu = e.target;
    if (e.newState !== "open" || !menu.matches?.(".menu[popover]")) return;
    const button = document.querySelector(`[popovertarget="${CSS.escape(menu.id)}"]`);
    if (!button) return;
    const at = button.getBoundingClientRect(), gap = 6, edge = 8;
    const w = menu.offsetWidth, h = menu.offsetHeight;
    const below = at.bottom + gap;
    menu.style.left = Math.max(edge, Math.min(innerWidth - w - edge, at.right - w)) + "px";
    menu.style.top = (below + h > innerHeight - edge ? Math.max(edge, at.top - h - gap) : below) + "px";
  }, true);
}

/* Closes a modal on Esc, a backdrop click or a late native close event.
   Returns a detach function; the callback is not called twice. */
export function bindDialogDismiss(dialog, dismiss) {
  let down = false;
  let active = true;
  const call = () => {
    if (!active) return;
    active = false;
    dismiss();
  };
  const onDown = e => { down = e.target === dialog; };
  const onClick = e => {
    const backdrop = down && e.target === dialog;
    down = false;
    if (backdrop) call();
  };
  const onCancel = e => { e.preventDefault(); call(); };
  const onClose = () => { if (!dialog.open) call(); };
  dialog.addEventListener("pointerdown", onDown);
  dialog.addEventListener("click", onClick);
  dialog.addEventListener("cancel", onCancel);
  dialog.addEventListener("close", onClose);
  return () => {
    active = false;
    dialog.removeEventListener("pointerdown", onDown);
    dialog.removeEventListener("click", onClick);
    dialog.removeEventListener("cancel", onCancel);
    dialog.removeEventListener("close", onClose);
  };
}

export function confirmDialog({ title, text, action, danger = false } = {}) {
  return new Promise(resolve => {
    const dialog = ensureConfirmDialog();
    if (dialog._finish) dialog._finish(false);
    const p = dialog._parts;
    p.title.textContent = title ?? "";
    p.text.textContent = text ?? "";
    p.action.textContent = action ?? "OK";
    p.action.className = danger ? "btn-danger" : "btn";
    let done = false;
    let detach = () => {};
    const finish = result => {
      if (done) return;
      done = true;
      detach();
      if (dialog._finish === finish) dialog._finish = null;
      if (dialog.open) dialog.close();
      resolve(result);
    };
    // The close event comes late: one from the previous question must not answer this one.
    detach = bindDialogDismiss(dialog, () => finish(false));
    const onClick = e => {
      if (e.target === p.action) finish(true);
      else if (e.target === p.cancel) finish(false);
    };
    dialog._finish = finish;
    dialog.addEventListener("click", onClick);
    const dismiss = detach;
    detach = () => { dismiss(); dialog.removeEventListener("click", onClick); };

    dialog.showModal();
    p.cancel.focus();
  });
}
