// The delivery of notifications over time: restarts, an OS that refuses, refreshes in between. The
// clock, the storage and the OS are the test's own, so nothing waits and no toast is shown.

import { test } from "node:test";
import assert from "node:assert/strict";
import type { Decision } from "./decisions.ts";
import { Notifier, type View } from "./notifier.ts";
import { DEFAULT_SETTINGS, MAX_ATTEMPTS, parseLedger, type Ledger, type NotifySettings } from "./notify.ts";
import type { IssueDetail } from "./types.ts";

/** 15:00 local time, so quiet hours can be set around it. */
const START = new Date(2026, 9, 16, 15, 0).getTime() / 1000;

const ask = (id: number, since = START): Decision =>
  ({ id: `ask-${id}`, kind: "ask", issue: null, row: null, repo: null, since, urgency: 3, ask: { id, issue_key: `APP-${id}`, question: `Question ${id}?`, options: [], asked_by: "agent", asked_at: since, answer: null, answered_at: null } });
const approval = (key: string): Decision => ({ id: `approve-${key}`, kind: "approve", issue: { key, title: `Title ${key}` }, row: null, repo: null, ask: null, since: START, urgency: 3 }) as unknown as Decision;
const detail = { timeline: [] } as unknown as IssueDetail;

type Os = "takes" | "refuses" | "hangs";

/** A PC: its clock, what it stored, and what its OS was asked to show. */
class Pc {
  now = START;
  stored: string | null = "{}";
  os: Os = "takes";
  asked: { at: number; title: string; body: string }[] = [];
  view: View = { decisions: [], details: new Map(), settings: DEFAULT_SETTINGS, inboxInView: false };
  private timers: { at: number; fn: () => void }[] = [];
  private notifier: Notifier | null = null;

  get ledger(): Ledger {
    return parseLedger(JSON.parse(this.stored ?? "null"), null) ?? {};
  }
  get bodies() {
    return this.asked.map((a) => a.body);
  }
  /** Starts the app; one already running is gone as in a crash, its timers with it. */
  start(view: Partial<View> = {}) {
    this.timers = [];
    this.notifier = new Notifier({
      load: () => parseLedger(this.stored && JSON.parse(this.stored), null),
      save: (l) => void (this.stored = JSON.stringify(l)),
      now: () => this.now,
      after: (ms, fn) => {
        const t = { at: this.now + ms / 1000, fn };
        this.timers.push(t);
        return () => void (this.timers = this.timers.filter((x) => x !== t));
      },
      send: ({ title, body }) => {
        this.asked.push({ at: this.now - START, title, body });
        return this.os === "hangs" ? new Promise(() => {}) : this.os === "takes" ? Promise.resolve() : Promise.reject(new Error("refused"));
      },
    });
    this.see(view);
  }
  crash() {
    this.timers = [];
    this.notifier = null;
  }
  see(view: Partial<View> = {}) {
    this.view = { ...this.view, ...view };
    this.notifier!.look(this.view);
    this.notifier!.step();
  }
  /** Lets `secs` go by, running each timer at its time and the OS's answers after it. */
  async pass(secs: number) {
    const end = this.now + secs;
    await settled();
    for (;;) {
      const t = this.timers.filter((x) => x.at <= end).sort((a, b) => a.at - b.at)[0];
      if (!t) break;
      this.timers = this.timers.filter((x) => x !== t);
      this.now = Math.max(this.now, t.at);
      t.fn();
      await settled();
    }
    this.now = end;
  }
}
const settled = () => new Promise((r) => setImmediate(r));

test("an app that stops in the batch's four seconds tells it on the next start, once", async () => {
  const pc = new Pc();
  pc.start({ decisions: [ask(1)] });
  await pc.pass(2);
  assert.equal(pc.ledger["ask-1"].state, "queued");
  assert.doesNotMatch(pc.stored!, /Question/, "the question's words are not stored");
  pc.crash();
  await pc.pass(3600);
  assert.equal(pc.asked.length, 0);
  // What was asked while the app was closed comes in the same notification.
  pc.start({ decisions: [ask(1), ask(2, pc.now - 60)] });
  await pc.pass(10);
  assert.deepEqual(pc.asked.map((a) => a.title), ["2 decisions waiting"]);
  pc.start();
  await pc.pass(3600);
  assert.equal(pc.asked.length, 1);
});

test("a restart long after does not tell again what was delivered and still waits", async () => {
  const pc = new Pc();
  pc.start({ decisions: [ask(1)] });
  await pc.pass(5);
  assert.equal(pc.ledger["ask-1"].state, "delivered");
  pc.crash();
  await pc.pass(12 * 3600);
  pc.start();
  await pc.pass(3600);
  assert.equal(pc.asked.length, 1);
});

test("a refused notification is tried again and told once taken, whatever refreshes come between", async () => {
  const pc = new Pc();
  pc.os = "refuses";
  pc.start({ decisions: [ask(1)] });
  for (let i = 0; i < 10; i++) {
    await pc.pass(1);
    pc.see();
  }
  assert.deepEqual(pc.asked.map((a) => a.at), [4]);
  pc.os = "takes";
  for (let i = 0; i < 60; i++) {
    await pc.pass(60);
    pc.see();
  }
  assert.deepEqual(pc.asked.map((a) => a.at), [4, 19]);
  assert.equal(pc.ledger["ask-1"].state, "delivered");
});

test("an OS that always refuses is asked a limited number of times, restarts included", async () => {
  const pc = new Pc();
  pc.os = "refuses";
  pc.start({ decisions: [ask(1)] });
  for (let i = 0; i < 40; i++) {
    await pc.pass(120);
    pc.start();
  }
  assert.equal(pc.asked.length, MAX_ATTEMPTS);
  assert.equal(pc.ledger["ask-1"].state, "failed");
});

test("a crash during each send still counts against the limit", async () => {
  const pc = new Pc();
  pc.os = "hangs";
  for (let i = 0; i < 20; i++) {
    pc.start({ decisions: [ask(1)] });
    await pc.pass(61);
    pc.crash();
  }
  assert.equal(pc.asked.length, MAX_ATTEMPTS);
  assert.equal(pc.ledger["ask-1"].state, "failed");
});

test("one waiting to be tried again is not told once resolved, viewed, muted or in quiet hours", async () => {
  const muted: NotifySettings = { ...DEFAULT_SETTINGS, kinds: { ...DEFAULT_SETTINGS.kinds, ask: false } };
  const quiet: NotifySettings = { ...DEFAULT_SETTINGS, quiet: { on: true, from: "14:00", to: "16:00" } };
  const cases: [string, Partial<View>, string | undefined][] = [
    ["resolved", { decisions: [] }, undefined],
    ["viewed", { inboxInView: true }, "read"],
    ["muted", { settings: muted }, "skipped"],
    ["quiet", { settings: quiet }, "skipped"],
  ];
  for (const [what, then, state] of cases) {
    const pc = new Pc();
    pc.os = "refuses";
    pc.start({ decisions: [ask(1)] });
    await pc.pass(5);
    pc.os = "takes";
    pc.see(then);
    await pc.pass(700);
    // Back as it was, except that a resolved one stays resolved.
    pc.see({ settings: DEFAULT_SETTINGS, inboxInView: false });
    await pc.pass(3600);
    assert.equal(pc.asked.length, 1, what);
    assert.equal(pc.ledger["ask-1"]?.state, state, what);
  }
});

test("a decision a stale board drops for a moment is still told", async () => {
  const pc = new Pc();
  pc.start({ decisions: [ask(1)] });
  pc.see({ decisions: [] });
  await pc.pass(30);
  assert.equal(pc.asked.length, 0);
  pc.see({ decisions: [ask(1)] });
  await pc.pass(30);
  assert.deepEqual(pc.bodies, ["APP-1 asks: Question 1?"]);
});

test("a queued approval waits after a restart until its detail is read again", async () => {
  const pc = new Pc();
  const read = new Map([["APP-7", detail]]);
  pc.start({ decisions: [approval("APP-7")], details: read });
  await pc.pass(1);
  pc.crash();
  await pc.pass(3600);
  pc.start({ details: new Map() });
  await pc.pass(30);
  assert.equal(pc.asked.length, 0);
  pc.see({ details: read });
  await pc.pass(30);
  assert.deepEqual(pc.bodies, ["APP-7 waits for your approval: Title APP-7"]);
});

test("reading it while the OS is still answering leaves it read", async () => {
  const pc = new Pc();
  pc.os = "refuses";
  pc.start({ decisions: [ask(1)] });
  pc.now += 4;
  pc.see();
  pc.see({ inboxInView: true });
  await pc.pass(3600);
  assert.equal(pc.asked.length, 1);
  assert.equal(pc.ledger["ask-1"].state, "read");
});

test("what earlier versions stored counts as told, and a damaged entry is left out", async () => {
  const told = parseLedger(null, { "ask-1": START - 5, "ask-2": "x" });
  assert.deepEqual(Object.keys(told!), ["ask-1"]);
  assert.equal(parseLedger(null, null), null);
  const pc = new Pc();
  pc.stored = JSON.stringify({ ...told, "ask-3": { state: "queued" }, "ask-4": null });
  pc.start({ decisions: [ask(1)] });
  await pc.pass(60);
  assert.equal(pc.asked.length, 0);
  assert.deepEqual(Object.keys(pc.ledger), ["ask-1"]);
});
