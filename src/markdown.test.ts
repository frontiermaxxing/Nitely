// Runs with `npm test` (scripts/test.mjs: tsc, then node:test).

import { test } from "node:test";
import assert from "node:assert/strict";
import { issueKeyOf, linkTargetOf, parseInline, parseMarkdown } from "./markdown.ts";

test("NIT-228: an issue link in either form names its issue", () => {
  assert.equal(issueKeyOf("nitely://issue/nit-12"), "NIT-12");
  assert.equal(issueKeyOf("http://127.0.0.1:7423/i/NIT-12"), "NIT-12");
  assert.equal(issueKeyOf("http://localhost:7425/i/app-3/"), "APP-3");
  assert.equal(issueKeyOf("http://example.com:7423/i/NIT-12"), null);
  assert.equal(issueKeyOf("https://github.com/o/r/pull/12"), null);
});

test("NIT-812: ask and goal links route by their token, from loopback or the app's scheme only", () => {
  assert.equal(linkTargetOf("nitely://goal/27"), "goal:27");
  assert.equal(linkTargetOf("http://127.0.0.1:7423/g/27/"), "goal:27");
  assert.equal(linkTargetOf("http://localhost:7423/a/69"), "ask:69");
  assert.equal(linkTargetOf("nitely://ask/69"), "ask:69");
  assert.equal(linkTargetOf("http://127.0.0.1:7423/i/nit-12"), "NIT-12");
  for (const href of ["http://example.com:7423/g/27", "https://127.0.0.1:7423/g/27", "http://127.0.0.1:7423/g/0", "http://127.0.0.1:7423/g/27/x", "nitely://goal/x", "javascript:goal/27"]) {
    assert.equal(linkTargetOf(href), null, href);
  }
});

test("NIT-812: a goal or ask named by its number, or a bare Nitely link, is a link", () => {
  assert.deepEqual(parseInline("Goal 27 waits on ask #69."), [
    { t: "link", s: "Goal 27", href: "nitely://goal/27" },
    { t: "text", s: " waits on " },
    { t: "link", s: "ask #69", href: "nitely://ask/69" },
    { t: "text", s: "." },
  ]);
  assert.deepEqual(parseInline("See http://127.0.0.1:7423/g/27, now"), [
    { t: "text", s: "See " },
    { t: "link", s: "http://127.0.0.1:7423/g/27", href: "http://127.0.0.1:7423/g/27" },
    { t: "text", s: ", now" },
  ]);
  assert.deepEqual(parseInline("[goal 27](http://127.0.0.1:7423/g/27) `goal 3`"), [
    { t: "link", s: "goal 27", href: "http://127.0.0.1:7423/g/27" },
    { t: "text", s: " " },
    { t: "code", s: "goal 3" },
  ]);
  for (const s of ["goal 90%", "goal 2.5", "goal 0", "goal 3 of 5", "subgoal 4", "the goals 3", "https://example.com/goal 4", "ask 3 people", "task 12", "http://127.0.0.1:7423/g/27/edit"]) {
    assert.deepEqual(parseInline(s), [{ t: "text", s }], s);
  }
});

test("inline code, bold, italics and links", () => {
  assert.deepEqual(parseInline("run `npm ci`, **then** *gate* _now_ [NIT-1](nitely://issue/NIT-1)."), [
    { t: "text", s: "run " },
    { t: "code", s: "npm ci" },
    { t: "text", s: ", " },
    { t: "strong", s: "then" },
    { t: "text", s: " " },
    { t: "em", s: "gate" },
    { t: "text", s: " " },
    { t: "em", s: "now" },
    { t: "text", s: " " },
    { t: "link", s: "NIT-1", href: "nitely://issue/NIT-1" },
    { t: "text", s: "." },
  ]);
});

test("snake_case and arithmetic stars stay text", () => {
  assert.deepEqual(parseInline("setup_completed_at and 2 * 3 * 4"), [{ t: "text", s: "setup_completed_at and 2 * 3 * 4" }]);
});

test("blocks: headings, paragraphs, lists, tasks, quotes, rules, code", () => {
  const md = [
    "# Brief",
    "",
    "The vision, as",
    "read from the code.",
    "- one",
    "  - nested that",
    "    wraps",
    "- [x] done",
    "- [ ] open",
    "1. first",
    "> inferred",
    "---",
    "```",
    "cargo test",
    "```",
  ].join("\n");
  const b = parseMarkdown(md);
  assert.deepEqual(
    b.map((x) => x.t),
    ["h", "p", "list", "list", "quote", "hr", "code"],
  );
  assert.deepEqual(b[1], { t: "p", text: [{ t: "text", s: "The vision, as read from the code." }] });
  const list = b[2];
  assert.ok(list.t === "list" && !list.ordered);
  assert.deepEqual(
    list.items.map((i) => [i.depth, i.done]),
    [
      [0, undefined],
      [1, undefined],
      [0, true],
      [0, false],
    ],
  );
  assert.deepEqual(list.items[1].text, [{ t: "text", s: "nested that" }, { t: "text", s: " " }, { t: "text", s: "wraps" }]);
  assert.ok(b[3].t === "list" && b[3].ordered);
  assert.deepEqual(b[6], { t: "code", s: "cargo test" });
});

test("pipe tables", () => {
  const b = parseMarkdown("| Area | State |\n|---|:--|\n| core | `ok` |\n| ui | rough |\n\nafter");
  assert.equal(b.length, 2);
  const t = b[0];
  assert.ok(t.t === "table");
  assert.deepEqual(t.head, [[{ t: "text", s: "Area" }], [{ t: "text", s: "State" }]]);
  assert.deepEqual(t.rows[0][1], [{ t: "code", s: "ok" }]);
  assert.equal(t.rows.length, 2);
});

test("an unclosed fence keeps the rest as code; CRLF is fine", () => {
  assert.deepEqual(parseMarkdown("```\r\na\r\nb"), [{ t: "code", s: "a\nb" }]);
});
