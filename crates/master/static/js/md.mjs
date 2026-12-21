import { esc } from "./core.mjs";

const trimStart = s => s.trimStart();

function isBlank(line) {
  for (let i = 0; i < line.length; i++) {
    const c = line.charCodeAt(i);
    if (c !== 32 && c !== 9 && c !== 13) return false;
  }
  return true;
}

function isWordCode(c) {
  return (c >= 48 && c <= 57) || (c >= 65 && c <= 90) || (c >= 97 && c <= 122) || c === 95 || c > 127;
}

function isHttpAt(s, i) {
  const n = s.length;
  const c0 = s.charCodeAt(i);
  if (c0 !== 104 && c0 !== 72) return 0;
  if ((s.charCodeAt(i + 1) | 32) !== 116) return 0;
  if ((s.charCodeAt(i + 2) | 32) !== 116) return 0;
  if ((s.charCodeAt(i + 3) | 32) !== 112) return 0;
  let k = i + 4;
  if (k < n && (s.charCodeAt(k) | 32) === 115) {
    if (s.charCodeAt(k + 1) !== 58 || s.charCodeAt(k + 2) !== 47 || s.charCodeAt(k + 3) !== 47) return 0;
    return 8;
  }
  if (s.charCodeAt(k) !== 58 || s.charCodeAt(k + 1) !== 47 || s.charCodeAt(k + 2) !== 47) return 0;
  return 7;
}

function safeUrl(raw) {
  const u = raw.trim();
  if (!u || isHttpAt(u, 0) === 0) return null;
  return u;
}

function findCodeSpans(s) {
  const n = s.length;
  const starts = [];
  const lens = [];
  for (let i = 0; i < n;) {
    if (s.charCodeAt(i) === 96) {
      let j = i + 1;
      while (j < n && s.charCodeAt(j) === 96) j++;
      starts.push(i);
      lens.push(j - i);
      i = j;
    } else i++;
  }
  const pending = new Map();
  const pairClose = new Map();
  for (let k = 0; k < starts.length; k++) {
    const L = lens[k];
    if (pending.has(L)) {
      pairClose.set(pending.get(L), k);
      pending.delete(L);
    } else pending.set(L, k);
  }
  const codeStarts = [];
  const contentStarts = [];
  const contentEnds = [];
  const ends = [];
  let k = 0;
  while (k < starts.length) {
    const c = pairClose.get(k);
    if (c !== undefined) {
      codeStarts.push(starts[k]);
      contentStarts.push(starts[k] + lens[k]);
      contentEnds.push(starts[c]);
      ends.push(starts[c] + lens[c]);
      k = c + 1;
    } else k++;
  }
  return { codeStarts, contentStarts, contentEnds, ends };
}

function matchBrackets(s, spans) {
  const n = s.length;
  const match = new Int32Array(n).fill(-1);
  const stack = [];
  const starts = spans.codeStarts;
  const ends = spans.ends;
  let iv = 0;
  for (let i = 0; i < n;) {
    while (iv < starts.length && i >= ends[iv]) iv++;
    if (iv < starts.length && i >= starts[iv]) {
      i = ends[iv];
      continue;
    }
    const c = s.charCodeAt(i);
    if (c === 91) stack.push(i);
    else if (c === 93 && stack.length) match[stack.pop()] = i;
    i++;
  }
  return match;
}

function inline(s, allowLinks = true) {
  const n = s.length;
  if (!n) return "";
  const spans = findCodeSpans(s);
  const codeStarts = spans.codeStarts;
  const contentStarts = spans.contentStarts;
  const contentEnds = spans.contentEnds;
  const codeEnds = spans.ends;
  let bracketMatch = null;
  let nextParen = null;
  if (allowLinks) {
    bracketMatch = matchBrackets(s, spans);
    nextParen = new Int32Array(n + 1);
    nextParen[n] = -1;
    for (let k = n - 1; k >= 0; k--) {
      nextParen[k] = s.charCodeAt(k) === 41 ? k : nextParen[k + 1];
    }
  }
  const tokens = [];
  const stack = [];
  let buf = "";
  const flush = () => {
    if (buf) {
      tokens.push(buf);
      buf = "";
    }
  };
  let i = 0;
  let ci = 0;
  while (i < n) {
    const c = s.charCodeAt(i);
    if (c === 10) {
      flush();
      tokens.push("<br>");
      i++;
      continue;
    }
    if (c === 96) {
      while (ci < codeStarts.length && codeEnds[ci] <= i) ci++;
      if (ci < codeStarts.length && codeStarts[ci] === i) {
        flush();
        tokens.push(`<code>${s.slice(contentStarts[ci], contentEnds[ci])}</code>`);
        i = codeEnds[ci];
        ci++;
        continue;
      }
      let j = i + 1;
      while (j < n && s.charCodeAt(j) === 96) j++;
      buf += s.slice(i, j);
      i = j;
      continue;
    }
    if (allowLinks && c === 91) {
      const close = bracketMatch[i];
      if (close !== -1 && close + 1 < n && s.charCodeAt(close + 1) === 40) {
        const closeParen = nextParen[close + 2];
        if (closeParen !== -1) {
          const url = safeUrl(s.slice(close + 2, closeParen));
          flush();
          if (url !== null) {
            const inner = inline(s.slice(i + 1, close), false);
            tokens.push(`<a href="${url}" target="_blank" rel="noopener noreferrer">${inner}</a>`);
          } else {
            tokens.push(s.slice(i, closeParen + 1));
          }
          i = closeParen + 1;
          continue;
        }
      }
      buf += "[";
      i++;
      continue;
    }
    if (allowLinks && (c === 104 || c === 72)) {
      const plen = isHttpAt(s, i);
      if (plen && (i === 0 || !isWordCode(s.charCodeAt(i - 1)))) {
        let j = i + plen;
        while (j < n) {
          const cc = s.charCodeAt(j);
          if (cc <= 32 || cc === 41 || cc === 93 || cc === 96 || cc === 42) break;
          if (cc === 38 && (s.startsWith("&lt;", j) || s.startsWith("&gt;", j) || s.startsWith("&quot;", j) || s.startsWith("&#39;", j))) break;
          j++;
        }
        while (j > i + plen) {
          const cc = s.charCodeAt(j - 1);
          if (cc === 46 || cc === 44 || cc === 59 || cc === 58 || cc === 33 || cc === 63) j--;
          else break;
        }
        const url = s.slice(i, j);
        flush();
        tokens.push(`<a href="${url}" target="_blank" rel="noopener noreferrer">${url}</a>`);
        i = j;
        continue;
      }
    }
    if (c === 42 || c === 95) {
      const ch = c === 42 ? "*" : "_";
      let j = i + 1;
      while (j < n && s.charCodeAt(j) === c) j++;
      const count = j - i;
      const prev = i > 0 ? s.charCodeAt(i - 1) : -1;
      const next = j < n ? s.charCodeAt(j) : -1;
      const prevSpace = prev === -1 || prev === 32 || prev === 9 || prev === 10 || prev === 13;
      const nextSpace = next === -1 || next === 32 || next === 9 || next === 10 || next === 13;
      let canOpen, canClose;
      if (c === 42) {
        canOpen = !nextSpace;
        canClose = !prevSpace;
      } else {
        canOpen = !nextSpace && (i === 0 || !isWordCode(prev));
        canClose = !prevSpace && (j >= n || !isWordCode(next));
      }
      if (!canOpen && !canClose) {
        buf += s.slice(i, j);
        i = j;
        continue;
      }
      flush();
      const tok = { type: "delim", ch, count, canOpen, canClose, openTags: "", closeTags: "" };
      if (canClose) {
        while (tok.count > 0 && stack.length) {
          const top = stack[stack.length - 1];
          if (top.ch !== ch) break;
          const use = top.count >= 2 && tok.count >= 2 ? 2 : 1;
          if (use === 2) {
            // Pairs close from the inside out, so a later tag opens before the earlier ones.
            top.openTags = "<strong>" + top.openTags;
            tok.closeTags += "</strong>";
          } else {
            top.openTags = "<em>" + top.openTags;
            tok.closeTags += "</em>";
          }
          top.count -= use;
          tok.count -= use;
          if (top.count === 0) stack.pop();
        }
      }
      if (tok.count > 0 && tok.canOpen) stack.push(tok);
      tokens.push(tok);
      i = j;
      continue;
    }
    let j = i + 1;
    while (j < n) {
      const cc = s.charCodeAt(j);
      if (cc === 10 || cc === 96 || cc === 42 || cc === 95 || (allowLinks && (cc === 91 || cc === 104 || cc === 72))) break;
      j++;
    }
    buf += s.slice(i, j);
    i = j;
  }
  flush();
  let out = "";
  for (const t of tokens) {
    if (typeof t === "string") out += t;
    else {
      if (t.closeTags) out += t.closeTags;
      if (t.count > 0) out += t.ch.repeat(t.count);
      if (t.openTags) out += t.openTags;
    }
  }
  return out;
}

function fenceInfo(line) {
  let i = 0;
  while (i < line.length && i < 4 && line.charCodeAt(i) === 32) i++;
  if (i > 3) return null;
  const ch = line.charCodeAt(i);
  if (ch !== 96 && ch !== 126) return null;
  let k = i;
  while (k < line.length && line.charCodeAt(k) === ch) k++;
  const len = k - i;
  if (len < 3) return null;
  const rest = trimStart(line.slice(k));
  if (rest === "") return { ch, len, lang: "", isClose: true };
  let e = 0;
  while (e < rest.length && rest.charCodeAt(e) > 32) e++;
  return { ch, len, lang: rest.slice(0, e), isClose: false };
}

function headingLevel(line) {
  let i = 0;
  while (i < line.length && i < 4 && line.charCodeAt(i) === 32) i++;
  if (i > 3) return 0;
  let k = i;
  while (k < line.length && line.charCodeAt(k) === 35) k++;
  const n = k - i;
  if (n < 1 || n > 4) return 0;
  if (k < line.length && line.charCodeAt(k) !== 32 && line.charCodeAt(k) !== 9) return 0;
  return n;
}

function isHr(line) {
  const t = line.trim();
  if (t.length < 3) return false;
  const c = t.charCodeAt(0);
  if (c !== 45 && c !== 42 && c !== 95) return false;
  for (let i = 1; i < t.length; i++) if (t.charCodeAt(i) !== c) return false;
  return true;
}

function quoteContent(line) {
  let i = 0;
  while (i < line.length && (line.charCodeAt(i) === 32 || line.charCodeAt(i) === 9)) i++;
  if (i > 3) return null;
  if (!line.startsWith("&gt;", i)) return null;
  let s = line.slice(i + 4);
  if (s.startsWith(" ")) s = s.slice(1);
  return s;
}

function listItem(line) {
  let idx = 0;
  let indent = 0;
  while (idx < line.length) {
    const cc = line.charCodeAt(idx);
    if (cc === 32) indent++;
    else if (cc === 9) indent += 4;
    else break;
    idx++;
  }
  if (idx >= line.length) return null;
  const c = line.charCodeAt(idx);
  if (c === 45 || c === 42 || c === 43) {
    const next = line.charCodeAt(idx + 1);
    if (idx + 1 < line.length && next !== 32 && next !== 9) return null;
    return makeListItem(indent, false, trimStart(line.slice(idx + 1)));
  }
  if (c >= 48 && c <= 57) {
    let k = idx;
    while (k < line.length && line.charCodeAt(k) >= 48 && line.charCodeAt(k) <= 57) k++;
    if (k > idx && line.charCodeAt(k) === 46) {
      const next = line.charCodeAt(k + 1);
      if (k + 1 < line.length && next !== 32 && next !== 9) return null;
      return { ...makeListItem(indent, true, trimStart(line.slice(k + 1))), number: Number(line.slice(idx, Math.min(k, idx + 9))) };
    }
  }
  return null;
}

function makeListItem(indent, ordered, rest) {
  let checkbox = null;
  let content = rest;
  if (rest.length >= 3 && rest.charCodeAt(0) === 91 && rest.charCodeAt(2) === 93) {
    const mark = rest.charCodeAt(1);
    if (mark === 32 || mark === 120 || mark === 88) {
      const after = rest.charCodeAt(3);
      if (rest.length === 3 || after === 32 || after === 9) {
        checkbox = mark !== 32;
        content = trimStart(rest.slice(3));
      }
    }
  }
  return { indent, ordered, rest, checkbox, content };
}

function splitRow(line) {
  let s = line.trim();
  if (s.startsWith("|")) s = s.slice(1);
  if (s.endsWith("|") && !s.endsWith("\\|")) s = s.slice(0, -1);
  if (!s.includes("\\|") && !s.includes("`")) return s.split("|").map(c => c.trim());
  // A pipe inside a code span or after a backslash belongs to the cell.
  const { codeStarts, ends } = findCodeSpans(s);
  const cells = [];
  let cell = "";
  let ci = 0;
  for (let i = 0; i < s.length; i++) {
    if (codeStarts[ci] === i) {
      cell += s.slice(i, ends[ci]);
      i = ends[ci++] - 1;
    } else if (s[i] === "\\" && s[i + 1] === "|") {
      cell += "|";
      i++;
    } else if (s[i] === "|") {
      cells.push(cell.trim());
      cell = "";
    } else cell += s[i];
  }
  cells.push(cell.trim());
  return cells;
}

function isSepCell(c) {
  if (!c) return false;
  let a = 0;
  let b = c.length;
  if (c.charCodeAt(a) === 58) a++;
  if (b > a && c.charCodeAt(b - 1) === 58) b--;
  if (b <= a) return false;
  for (let k = a; k < b; k++) if (c.charCodeAt(k) !== 45) return false;
  return true;
}

function isTableStart(lines, i) {
  if (i + 1 >= lines.length) return false;
  const header = lines[i];
  const sep = lines[i + 1];
  if (!header.includes("|") || !sep.includes("|")) return false;
  const hc = splitRow(header);
  const sc = splitRow(sep);
  if (!hc.length || sc.length !== hc.length) return false;
  for (let k = 0; k < sc.length; k++) if (!isSepCell(sc[k])) return false;
  return true;
}

function startsNewBlock(lines, i) {
  const line = lines[i];
  if (isBlank(line)) return true;
  if (fenceInfo(line)) return true;
  if (headingLevel(line)) return true;
  if (isHr(line)) return true;
  if (quoteContent(line) !== null) return true;
  if (isTableStart(lines, i)) return true;
  return false;
}

function renderTable(lines, start) {
  const header = splitRow(lines[start]);
  let j = start + 2;
  const rows = [];
  while (j < lines.length) {
    const line = lines[j];
    if (isBlank(line) || !line.includes("|")) break;
    if (fenceInfo(line) || headingLevel(line) || isHr(line) || quoteContent(line) !== null || listItem(line)) break;
    const cells = splitRow(line);
    if (cells.length !== header.length) break;
    rows.push(cells);
    j++;
  }
  let html = '<div class="md-table"><table><thead><tr>';
  for (const c of header) html += `<th>${inline(c)}</th>`;
  html += "</tr></thead>";
  if (rows.length) {
    html += "<tbody>";
    for (const r of rows) {
      html += "<tr>";
      for (const c of r) html += `<td>${inline(c)}</td>`;
      html += "</tr>";
    }
    html += "</tbody>";
  }
  html += "</table></div>";
  return { html, next: j };
}

function parseList(lines, start, depthLeft) {
  const first = listItem(lines[start]);
  const baseIndent = first.indent;
  const ordered = first.ordered;
  const items = [];
  let current = null;
  let i = start;
  while (i < lines.length) {
    const line = lines[i];
    if (isBlank(line)) {
      let k = i + 1;
      while (k < lines.length && isBlank(lines[k])) k++;
      if (k < lines.length) {
        const li = listItem(lines[k]);
        if (li && li.indent >= baseIndent) {
          i = k;
          continue;
        }
      }
      break;
    }
    const li = listItem(line);
    if (!li) {
      if (current && !startsNewBlock(lines, i)) {
        current.lines.push(line.trim());
        i++;
        continue;
      }
      break;
    }
    if (li.indent < baseIndent) break;
    if (li.indent >= baseIndent + 2 && current) {
      if (depthLeft > 0) {
        const sub = parseList(lines, i, depthLeft - 1);
        current.children.push(sub.html);
        i = sub.next;
        continue;
      }
    }
    if (li.ordered !== ordered) break;
    current = { lines: [li.content], checkbox: li.checkbox, children: [] };
    items.push(current);
    i++;
  }
  const tag = ordered ? "ol" : "ul";
  let html = ordered && first.number !== 1 ? `<ol start="${first.number}">` : `<${tag}>`;
  for (const item of items) {
    html += "<li>";
    if (item.checkbox !== null) {
      html += `<input type="checkbox" disabled${item.checkbox ? " checked" : ""}>`;
      if (item.lines[0]) html += " ";
    }
    html += inline(item.lines.join("\n"));
    for (const child of item.children) html += child;
    html += "</li>";
  }
  html += `</${tag}>`;
  return { html, next: i };
}

function parseBlocks(escaped, depth) {
  const lines = escaped.split("\n");
  const out = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (isBlank(line)) {
      i++;
      continue;
    }
    const fence = fenceInfo(line);
    if (fence) {
      let j = i + 1;
      while (j < lines.length) {
        const f2 = fenceInfo(lines[j]);
        if (f2 && f2.isClose && f2.ch === fence.ch && f2.len >= fence.len) break;
        j++;
      }
      if (j >= lines.length) {
        out.push(`<p>${lines.slice(i).join("<br>")}</p>`);
        break;
      }
      const code = lines.slice(i + 1, j).join("\n");
      out.push(`<pre><code${fence.lang ? ` data-lang="${fence.lang}"` : ""}>${code}</code></pre>`);
      i = j + 1;
      continue;
    }
    const h = headingLevel(line);
    if (h) {
      const content = trimStart(trimStart(line).slice(h));
      const lvl = h + 2;
      out.push(`<h${lvl}>${inline(content)}</h${lvl}>`);
      i++;
      continue;
    }
    if (isHr(line)) {
      out.push("<hr>");
      i++;
      continue;
    }
    if (quoteContent(line) !== null) {
      const qlines = [];
      while (i < lines.length) {
        const q = quoteContent(lines[i]);
        if (q === null) break;
        qlines.push(q);
        i++;
      }
      const inner = qlines.join("\n");
      if (depth >= 8) out.push(`<blockquote>${inline(inner)}</blockquote>`);
      else out.push(`<blockquote>${parseBlocks(inner, depth + 1)}</blockquote>`);
      continue;
    }
    if (isTableStart(lines, i)) {
      const res = renderTable(lines, i);
      out.push(res.html);
      i = res.next;
      continue;
    }
    if (listItem(line)) {
      const res = parseList(lines, i, 1);
      out.push(res.html);
      i = res.next;
      continue;
    }
    const para = [];
    while (i < lines.length) {
      const l = lines[i];
      if (isBlank(l)) break;
      if (para.length > 0 && (listItem(l) || startsNewBlock(lines, i))) break;
      para.push(l);
      i++;
    }
    out.push(`<p>${inline(para.join("\n"))}</p>`);
  }
  return out.join("");
}

export function md(text) {
  if (text == null) return "";
  const normalized = String(text).replace(/\r\n?/g, "\n");
  return parseBlocks(esc(normalized), 0);
}
