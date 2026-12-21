import test from "node:test";
import assert from "node:assert/strict";
import { md } from "../js/md.mjs";

test("md handles null and undefined", () => {
  assert.equal(md(null), "");
  assert.equal(md(undefined), "");
  assert.equal(md(""), "");
});

test("md renders headings as h3..h6", () => {
  assert.equal(md("# one"), "<h3>one</h3>");
  assert.equal(md("## two"), "<h4>two</h4>");
  assert.equal(md("### three"), "<h5>three</h5>");
  assert.equal(md("#### four"), "<h6>four</h6>");
  assert.equal(md("##### not a heading"), "<p>##### not a heading</p>");
});

test("md renders paragraphs and soft line breaks", () => {
  assert.equal(md("first line\nsecond line"), "<p>first line<br>second line</p>");
  assert.equal(md("one\n\ntwo"), "<p>one</p><p>two</p>");
});

test("md renders unordered and ordered lists with nesting", () => {
  assert.equal(md("- a\n- b"), "<ul><li>a</li><li>b</li></ul>");
  assert.equal(md("* a\n* b"), "<ul><li>a</li><li>b</li></ul>");
  assert.equal(md("1. a\n2. b"), "<ol><li>a</li><li>b</li></ol>");
  assert.equal(
    md("- a\n  - nested one\n  - nested two\n- b"),
    "<ul><li>a<ul><li>nested one</li><li>nested two</li></ul></li><li>b</li></ul>",
  );
});

test("md renders checkboxes as disabled inputs", () => {
  const out = md("- [ ] todo\n- [x] done");
  assert.match(out, /<input type="checkbox" disabled> todo/);
  assert.match(out, /<input type="checkbox" disabled checked> done/);
  assert.ok(out.startsWith("<ul>"));
  assert.ok(out.endsWith("</ul>"));
});

test("md renders fenced code with optional language and no inline parsing", () => {
  const out = md("```js\nconst a = **<b>**;\n```");
  assert.equal(out, '<pre><code data-lang="js">const a = **&lt;b&gt;**;</code></pre>');
  assert.equal(md("```\nplain\n```"), "<pre><code>plain</code></pre>");
  assert.ok(!out.includes("<strong>"));
  assert.ok(!out.includes("<b>"));
});

test("md renders blockquotes", () => {
  assert.equal(
    md("> quoted **text**\n> second"),
    "<blockquote><p>quoted <strong>text</strong><br>second</p></blockquote>",
  );
});

test("md renders pipe tables in a wrapper", () => {
  const out = md("| a | b |\n| --- | --- |\n| c | **d** |");
  assert.ok(out.startsWith('<div class="md-table"><table>'));
  assert.ok(out.includes("<th>a</th><th>b</th>"));
  assert.ok(out.includes("<td>c</td><td><strong>d</strong></td>"));
  assert.ok(out.endsWith("</table></div>"));
});

test("md renders horizontal rules", () => {
  assert.equal(md("---"), "<hr>");
  assert.equal(md("before\n\n---\n\nafter"), "<p>before</p><hr><p>after</p>");
});

test("md renders inline code, bold and italic", () => {
  assert.equal(md("`a < b`"), "<p><code>a &lt; b</code></p>");
  assert.equal(md("**bold** and *italic* and _also_"), "<p><strong>bold</strong> and <em>italic</em> and <em>also</em></p>");
  assert.equal(md("**bold *nested***"), "<p><strong>bold <em>nested</em></strong></p>");
});

test("md does not treat underscores inside words as emphasis", () => {
  assert.equal(md("snake_case_name"), "<p>snake_case_name</p>");
  assert.equal(md("foo_bar_baz and _real_"), "<p>foo_bar_baz and <em>real</em></p>");
});

test("md renders http and https links only", () => {
  const out = md("[site](https://example.com/a?x=1&y=2)");
  assert.ok(out.includes('href="https://example.com/a?x=1&amp;y=2"'));
  assert.ok(out.includes('target="_blank"'));
  assert.ok(out.includes('rel="noopener noreferrer"'));
  assert.ok(out.includes(">site</a>"));

  const bare = md("see http://example.com/path.");
  assert.ok(bare.includes('<a href="http://example.com/path" target="_blank" rel="noopener noreferrer">http://example.com/path</a>.'));
});

test("md rejects non-http(s) links", () => {
  for (const url of ["javascript:alert(1)", "data:text/html,<script>alert(1)</script>", "JaVaScRiPt:alert(1)"]) {
    const out = md(`[click](${url})`);
    assert.ok(!out.includes("<a "), `unexpected link for ${url}: ${out}`);
    assert.ok(!out.toLowerCase().includes('href="'));
    assert.ok(out.includes("[click]"));
  }
});

test("md escapes HTML in text, headings, table cells, link text and code", () => {
  const payload = '<img src=x onerror=alert(1)>';
  const escaped = "&lt;img src=x onerror=alert(1)&gt;";
  const cases = [
    md(payload),
    md(`# ${payload}`),
    md(`| a |\n| --- |\n| ${payload} |`),
    md(`[${payload}](https://example.com)`),
    md("`" + payload + "`"),
    md("```\n" + payload + "\n```"),
  ];
  for (const out of cases) {
    assert.ok(!out.includes("<img"), `raw img tag in: ${out}`);
    assert.ok(out.includes(escaped), `missing escaped payload in: ${out}`);
  }
});

test("md keeps quotes inside URLs inside the attribute", () => {
  const out = md('[x](https://example.com/" onmouseover="alert(1))');
  assert.ok(!out.includes('" onmouseover="'), out);
  assert.ok(!out.includes('onmouseover="alert'), out);
  assert.ok(out.includes("&quot; onmouseover=&quot;"), out);
});

test("md renders malformed markdown as readable text without throwing", () => {
  const unclosedFence = md("```js\nconst x = 1;");
  assert.ok(unclosedFence.includes("const x = 1;"));
  assert.ok(unclosedFence.includes("```js"));
  assert.ok(!unclosedFence.includes("<pre>"));

  assert.equal(md("**unbalanced"), "<p>**unbalanced</p>");

  const brokenTable = md("| a | b |\n| --- |\n| c | d |");
  assert.ok(brokenTable.includes("| a | b |"));
  assert.ok(!brokenTable.includes("<table>"));

  const extraCells = md("| a | b |\n| --- | --- |\n| one | two | IMPORTANT |");
  assert.ok(extraCells.includes("</table></div>"));
  assert.ok(extraCells.includes("<p>| one | two | IMPORTANT |</p>"));

  assert.doesNotThrow(() => md("|".repeat(1000)));
  assert.doesNotThrow(() => md("[".repeat(1000)));
  assert.doesNotThrow(() => md("`".repeat(1000)));
  assert.doesNotThrow(() => md("*".repeat(1000)));
});

test("md renders 200 KB adversarial inputs quickly", () => {
  const cases = [
    "*".repeat(200000),
    "[".repeat(200000),
    "`".repeat(200000),
    "|".repeat(200000),
    "*a".repeat(100000),
    "`a".repeat(100000),
    "| a | b |\n| --- | --- |\n" + "| c |\n".repeat(30000),
  ];
  for (const input of cases) {
    const start = performance.now();
    const out = md(input);
    const elapsed = performance.now() - start;
    assert.equal(typeof out, "string");
    assert.ok(elapsed < 1000, `took ${elapsed}ms for ${JSON.stringify(input.slice(0, 8))}...`);
  }
});

test("bold italic nests, pipes stay in their cell, numbering continues", () => {
  assert.equal(md("***x***"), "<p><em><strong>x</strong></em></p>");
  assert.match(md("| a | b |\n|---|---|\n| `x|y` | p \\| q |"), /<td><code>x\|y<\/code><\/td><td>p \| q<\/td>/);
  assert.match(md("1. a\n```\nc\n```\n2. b"), /<ol start="2"><li>b/);
});
