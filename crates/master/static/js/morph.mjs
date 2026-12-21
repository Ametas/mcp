/* morph(root, html): see docs/design/admin-ui.md, section 6. */
export function matchPlan(oldNodes, newNodes) {
  const pairs = new Array(newNodes.length).fill(-1);
  const oldKeyed = new Uint8Array(oldNodes.length), byKey = new Map();
  for (let i = 0; i < oldNodes.length; i++) {
    const key = oldNodes[i].key;
    if (key != null && !byKey.has(key)) { byKey.set(key, i); oldKeyed[i] = 1; }
  }
  const unkeyed = new Map();
  for (let i = 0; i < oldNodes.length; i++) {
    if (oldKeyed[i]) continue;
    const tag = oldNodes[i].tag, list = unkeyed.get(tag);
    if (list) list.push(i); else unkeyed.set(tag, [i]);
  }
  const used = new Uint8Array(oldNodes.length), cursor = new Map(), seen = new Set();
  for (let i = 0; i < newNodes.length; i++) {
    const { key, tag } = newNodes[i];
    if (key != null && !seen.has(key)) {
      seen.add(key);
      const oi = byKey.get(key);
      if (oi !== undefined && oldNodes[oi].tag === tag && !used[oi]) { pairs[i] = oi; used[oi] = 1; }
      continue;
    }
    const list = unkeyed.get(tag);
    if (!list) continue;
    let p = cursor.get(tag) || 0;
    while (p < list.length && used[list[p]]) p++;
    if (p < list.length) { pairs[i] = list[p]; used[list[p]] = 1; p++; }
    cursor.set(tag, p);
  }
  const removed = [];
  for (let i = 0; i < oldNodes.length; i++) if (!used[i]) removed.push(i);
  return { pairs, removed };
}
const isLeaving = (node) => node.nodeType === 1 && node.classList.contains("is-leave");
const animationsOf = (el) => (typeof el.getAnimations === "function" ? el.getAnimations() : []);
function childrenOf(parent, skipLeaving) {
  const list = Array.from(parent.childNodes).filter((n) => !(skipLeaving && isLeaving(n)));
  const elements = list.filter((n) => n.nodeType === 1);
  if (!elements.length) return list;
  const ignored = new Set(), doc = parent.ownerDocument;
  if (doc && doc.createTreeWalker) {
    const walker = doc.createTreeWalker(parent, 4);
    for (let n = walker.nextNode(); n; n = walker.nextNode()) if (n.data.trim() === "") ignored.add(n);
  } else {
    for (const el of elements) {
      for (let n = el.firstChild; n; n = n.nextSibling) if (n.nodeType === 3 && n.data.trim() === "") ignored.add(n);
    }
  }
  return list.filter((n) => !ignored.has(n));
}
const describe = (node) => node.nodeType === 1
  ? { key: node.getAttribute("data-key"), tag: node.localName || node.tagName.toLowerCase() }
  : { key: null, tag: node.nodeType === 3 ? "#text" : `#${node.nodeType}` };
function inFocusedSelect(el) {
  const select = el.localName === "select" ? el : el.closest && el.closest("select");
  return !!select && select.ownerDocument.activeElement === select;
}
function syncClass(oldEl, newEl) {
  const oldList = Array.from(oldEl.classList);
  const newList = Array.from(newEl.classList).filter((c) => !c.startsWith("is-"));
  const wanted = new Set(newList), desired = oldList.filter((c) => c.startsWith("is-") || wanted.has(c));
  const have = new Set(desired);
  for (const c of newList) if (!have.has(c)) desired.push(c);
  if (desired.length === oldList.length && desired.every((c, i) => c === oldList[i])) return false;
  if (desired.length) oldEl.setAttribute("class", desired.join(" ")); else oldEl.removeAttribute("class");
  return true;
}
function syncAttributes(oldEl, newEl) {
  let changed = false;
  const focused = oldEl.ownerDocument.activeElement === oldEl, tag = oldEl.localName;
  const skipField = focused && (tag === "input" || tag === "textarea" || tag === "select");
  const skipOpen = tag === "details" || tag === "dialog", skipSelected = inFocusedSelect(oldEl);
  const skip = (name) => name === "class" || (skipField && (name === "value" || name === "checked")) ||
    (skipOpen && name === "open") || (skipSelected && name === "selected");
  for (const a of Array.from(oldEl.attributes)) {
    if (!skip(a.name) && !newEl.hasAttribute(a.name)) { oldEl.removeAttribute(a.name); changed = true; }
  }
  for (const a of Array.from(newEl.attributes)) {
    if (!skip(a.name) && oldEl.getAttribute(a.name) !== a.value) { oldEl.setAttribute(a.name, a.value); changed = true; }
  }
  return syncClass(oldEl, newEl) || changed;
}
function syncFieldsBefore(oldEl, newEl) {
  const tag = oldEl.localName;
  if (oldEl.ownerDocument.activeElement === oldEl) return false;
  if (tag === "input") {
    let changed = false;
    if (oldEl.checked !== newEl.checked) { oldEl.checked = newEl.checked; changed = true; }
    if (oldEl.type !== "file" && oldEl.value !== newEl.value) { oldEl.value = newEl.value; changed = true; }
    return changed;
  }
  if (tag === "textarea" && oldEl.value !== newEl.value) { oldEl.value = newEl.value; return true; }
  if (tag === "option" && !inFocusedSelect(oldEl) && oldEl.selected !== newEl.selected) { oldEl.selected = newEl.selected; return true; }
  return false;
}
function syncFieldsAfter(oldEl, newEl) {
  if (oldEl.localName !== "select" || oldEl.ownerDocument.activeElement === oldEl) return false;
  const oldOpts = oldEl.options, newOpts = newEl.options;
  if (oldOpts.length !== newOpts.length) return false;
  let changed = false;
  if (newEl.multiple) {
    for (let i = 0; i < oldOpts.length; i++) {
      if (oldOpts[i].selected !== newOpts[i].selected) { oldOpts[i].selected = newOpts[i].selected; changed = true; }
    }
  } else {
    let index = newEl.selectedIndex;
    if (index < 0 && newOpts.length) index = 0;
    if (oldEl.selectedIndex !== index) { oldEl.selectedIndex = index; changed = true; }
  }
  return changed;
}
function collectAdded(node, ctx) {
  if (node.nodeType !== 1) return;
  if (node.getAttribute("data-key") !== null) {
    ctx.added.add(node);
    if (ctx.animateEnter) { node.classList.add("is-enter"); ctx.enters.push(node); }
  }
  for (const child of node.children) collectAdded(child, ctx);
}
function collectRemoved(node, ctx) {
  if (node.nodeType !== 1 || isLeaving(node)) return;
  if (node.getAttribute("data-key") !== null) ctx.removed.add(node);
  for (const child of node.children) collectRemoved(child, ctx);
}
function afterAnimations(el, fn) {
  const anims = animationsOf(el);
  if (!anims.length) fn(); else Promise.allSettled(anims.map((a) => a.finished)).then(fn);
}
function removeNode(node, ctx) {
  collectRemoved(node, ctx);
  if (node.nodeType !== 1 || node.getAttribute("data-key") === null) { node.remove(); return; }
  node.classList.add("is-leave");
  node.setAttribute("inert", "");
  let done = false, timer = 0;
  const finish = () => { if (done) return; done = true; clearTimeout(timer); node.remove(); };
  timer = setTimeout(finish, 400);
  afterAnimations(node, finish);
}
function place(parent, target, doc) {
  const ignored = new Set();
  const doc0 = parent.ownerDocument;
  if (target.some((n) => n.nodeType === 1) && doc0 && doc0.createTreeWalker) {
    const walker = doc0.createTreeWalker(parent, 4);
    for (let n = walker.nextNode(); n; n = walker.nextNode()) if (n.data.trim() === "") ignored.add(n);
  }
  const active = (n) => !!n && !isLeaving(n) && !ignored.has(n);
  const focused = doc.activeElement;
  const pinned = focused && focused !== parent
    ? target.findIndex((n) => n.nodeType === 1 && (n === focused || n.contains(focused)))
    : -1;
  const nextActive = (node) => {
    let next = node.nextSibling;
    while (next && !active(next)) next = next.nextSibling;
    return next;
  };
  let moved = false;
  const ensure = (node, next) => {
    if (node.parentNode !== parent || nextActive(node) !== next) { parent.insertBefore(node, next); moved = true; }
  };
  let next = null;
  for (let i = target.length - 1; i > pinned; i--) { ensure(target[i], next); next = target[i]; }
  if (pinned >= 0) {
    next = target[pinned];
    for (let i = pinned - 1; i >= 0; i--) { ensure(target[i], next); next = target[i]; }
  }
  return moved;
}
function morphChildren(oldParent, newParent, ctx) {
  const oldNodes = childrenOf(oldParent, true), newNodes = childrenOf(newParent, false);
  const plan = matchPlan(oldNodes.map(describe), newNodes.map(describe));
  const target = new Array(newNodes.length);
  let changed = false;
  for (let i = 0; i < newNodes.length; i++) {
    const newNode = newNodes[i], oldIndex = plan.pairs[i];
    if (oldIndex >= 0) {
      const oldNode = oldNodes[oldIndex];
      target[i] = oldNode;
      if (oldNode.nodeType === 1) { if (morphElement(oldNode, newNode, ctx)) changed = true; }
      else if ((oldNode.nodeType === 3 || oldNode.nodeType === 8) && oldNode.data !== newNode.data) {
        oldNode.data = newNode.data; changed = true;
      }
    } else {
      const clone = newNode.cloneNode(true);
      target[i] = clone; changed = true; collectAdded(clone, ctx);
    }
  }
  for (const oldIndex of plan.removed) { changed = true; removeNode(oldNodes[oldIndex], ctx); }
  if (place(oldParent, target, ctx.doc)) changed = true;
  return changed;
}
function morphElement(oldEl, newEl, ctx) {
  const skip = oldEl.hasAttribute("data-morph-skip") || newEl.hasAttribute("data-morph-skip");
  let changed = syncAttributes(oldEl, newEl);
  if (syncFieldsBefore(oldEl, newEl)) changed = true;
  if (!skip) {
    if (morphChildren(oldEl, newEl, ctx)) changed = true;
    if (syncFieldsAfter(oldEl, newEl)) changed = true;
  }
  if (changed && oldEl.getAttribute("data-key") !== null) ctx.changed.add(oldEl);
  return changed;
}
export function morph(root, html) {
  const doc = root.ownerDocument || document, template = doc.createElement("template");
  template.innerHTML = html;
  const ctx = { doc, animateEnter: root.children.length > 0, added: new Set(), removed: new Set(),
    changed: new Set(), enters: [], order: new Map() };
  let rank = 0;
  const indexOld = (el) => { ctx.order.set(el, rank++); for (const child of el.children) indexOld(child); };
  indexOld(root);
  morphChildren(root, template.content, ctx);
  for (const el of ctx.enters) afterAnimations(el, () => el.classList.remove("is-enter"));
  const keys = (set) => {
    const out = [], walk = (parent) => {
      for (const child of parent.children) {
        if (set.has(child)) { const key = child.getAttribute("data-key"); if (key !== null) out.push(key); }
        walk(child);
      }
    };
    walk(root); return out;
  };
  const removedEls = Array.from(ctx.removed)
    .sort((a, b) => (ctx.order.get(a) ?? Infinity) - (ctx.order.get(b) ?? Infinity));
  const removed = [];
  for (const el of removedEls) { const key = el.getAttribute("data-key"); if (key !== null) removed.push(key); }
  return { added: keys(ctx.added), removed, changed: keys(ctx.changed) };
}
