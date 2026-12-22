// Telling the person, outside the window, that a decision waits on them. The decisions are the
// Inbox's own (decisionsOf in src/decisions.ts), so a notification and the Inbox never disagree.
// This file decides what is new, what to say and where each one's delivery stands; src/notifier.ts
// batches, sends and retries, and src-tauri/src/notify.rs shows it.

import { askView } from "./askView.ts";
import { projectOf, sessionOf, type Decision } from "./decisions.ts";
import type { IssueDetail } from "./types";
import { plain } from "./phone/plain.ts";
import { VENDOR_LABEL, vendorOf } from "./ui/agents.ts";

/** What a notification can be about; each can be turned off. */
export type NotifyKind = "ask" | "approval" | "crew" | "land" | "waiting";

export const NOTIFY_KINDS: { kind: NotifyKind; label: string }[] = [
  { kind: "ask", label: "An agent asks you something" },
  { kind: "approval", label: "An issue waits for your approval" },
  { kind: "crew", label: "The crew gave up on an issue" },
  { kind: "land", label: "A land stopped, on a conflict or a failure" },
  { kind: "waiting", label: "An agent waits for input in its terminal" },
];

export interface NotifySettings {
  kinds: Record<NotifyKind, boolean>;
  /** Nothing notifies between `from` and `to` (local "HH:MM"; across midnight when from > to). */
  quiet: { on: boolean; from: string; to: string };
}

export const DEFAULT_SETTINGS: NotifySettings = {
  kinds: { ask: true, approval: true, crew: true, land: true, waiting: true },
  quiet: { on: false, from: "22:00", to: "08:00" },
};

/**
 * Where telling the person about a decision stands: `queued` until the OS takes the notification,
 * then `delivered`; `read` once the Inbox showed it to them; `skipped` when it was never to be told
 * (the first run, quiet hours, a kind turned off, their own work); `failed` when every attempt was
 * refused. Only `queued` is ever sent.
 */
export type DeliveryState = "queued" | "delivered" | "read" | "skipped" | "failed";

export interface Delivery {
  state: DeliveryState;
  /** When the decision was last seen waiting (unix seconds). */
  last: number;
  /** Times it was handed to the OS, counted before each one, so a crash while sending counts too. */
  attempts: number;
  /** When a queued one may be sent next (unix seconds). */
  due: number;
}

/**
 * Every decision's delivery, by `seenId`. It is stored, so it holds no words of the decision: the
 * notification is written from the decision itself when it is sent.
 */
export type Ledger = Record<string, Delivery>;

/** Decisions that arrive within this long of each other become one notification. */
export const BATCH_SECS = 4;
/** How long to wait after each refused attempt; one more refusal than these gives up. */
export const RETRY_SECS = [15, 60, 5 * 60, 15 * 60];
export const MAX_ATTEMPTS = RETRY_SECS.length + 1;
/** How long an attempt may go unanswered before it counts as refused. */
export const ANSWER_SECS = 60;

/** A decision that went away comes back as a new one only after this long (a stale board can drop and re-add it). */
export const FORGET_SECS = 10 * 60;

/**
 * What "seen" remembers a decision by: its id, except that an issue waiting on the person is one
 * thing whether it shows as an approval or as their own work (it can change from one to the other
 * once its detail is read).
 */
export const seenId = (d: Decision) => (d.issue && (d.kind === "approve" || d.kind === "own") ? `waits-${d.issue.key}` : d.id);

/** True when the issue reached Needs You because the crew stopped trying (crates/nitely-crew/src/crew.rs). */
function crewGaveUp(detail: IssueDetail | undefined): boolean {
  const moved = detail?.timeline.filter((e) => e.kind === "issue_moved" && e.summary?.includes("→ Needs You")).pop();
  return !!moved?.summary && /the crew (tried it|could not)/.test(moved.summary);
}

/** The kind a decision notifies as, or null when it never does (the person's own work is theirs to pick up). */
export function kindOf(d: Decision, detail?: IssueDetail): NotifyKind | null {
  switch (d.kind) {
    case "ask":
      return "ask";
    case "approve":
      return crewGaveUp(detail) ? "crew" : "approval";
    case "conflict":
    case "land":
      return "land";
    case "input":
      return "waiting";
    case "own":
      return null;
  }
}

/** The one line a notification says about a decision: which issue, and what it needs. */
export function lineOf(d: Decision, kind: NotifyKind): string {
  const key = d.issue?.key ?? d.ask?.issue_key ?? d.row?.branch ?? d.repo ?? "An agent";
  switch (kind) {
    case "ask":
      return `${key} asks: ${d.ask ? plain(askView(d.ask).question) : "a question"}`;
    case "approval":
      return `${key} waits for your approval: ${d.issue?.title ?? ""}`.replace(/: $/, "");
    case "crew":
      return `The crew gave up on ${key}: ${d.issue?.title ?? ""}`.replace(/: $/, "");
    case "land":
      return d.kind === "conflict" ? `${key}: the rebase stopped on a conflict` : `${key}: the land stopped`;
    case "waiting":
      return `${VENDOR_LABEL[vendorOf(sessionOf(d)?.vendor ?? d.row?.vendor ?? null)]} waits for input on ${key}`;
  }
}

const TITLE: Record<NotifyKind, string> = {
  ask: "A question for you",
  approval: "Waiting for your approval",
  crew: "The crew needs you",
  land: "A land stopped",
  waiting: "An agent is waiting",
};

/** True inside the quiet hours. */
export function inQuiet(settings: NotifySettings, at: Date): boolean {
  if (!settings.quiet.on) return false;
  const mins = (hhmm: string) => {
    const [h, m] = hhmm.split(":").map(Number);
    return (h || 0) * 60 + (m || 0);
  };
  const now = at.getHours() * 60 + at.getMinutes();
  const from = mins(settings.quiet.from);
  const to = mins(settings.quiet.to);
  return from <= to ? now >= from && now < to : now >= from || now < to;
}

export interface Fresh {
  decision: Decision;
  kind: NotifyKind;
  line: string;
}

/** What the person can see now, and what they want to be told. */
export interface Watch {
  settings: NotifySettings;
  inboxInView: boolean;
  inboxProject?: string | null;
}

/**
 * An issue waiting on the person is told as what it is only once its detail is read (whether the
 * crew gave up; whether it is a playbook change to approve or their own work).
 */
const undetailed = (d: Decision, details: Map<string, IssueDetail>) => (d.kind === "approve" || d.kind === "own") && !!d.issue && !details.has(d.issue.key);

const detailOf = (d: Decision, details: Map<string, IssueDetail>) => (d.issue ? details.get(d.issue.key) : undefined);

/**
 * The ledger brought up to date with the decisions waiting now. A decision is queued once: the
 * first time it is seen waiting. On the first run (`ledger` is null) everything already waiting is
 * skipped, so starting the app never floods. One the person has in front of them in the Inbox is
 * read; in quiet hours, or for a kind they turned off, it is skipped, and is not told later either.
 * The same holds for one still queued, however long its delivery has been failing.
 */
export function track(ledger: Ledger | null, decisions: Decision[], details: Map<string, IssueDetail>, watch: Watch, now: number, at = new Date(now * 1000)): Ledger {
  const next: Ledger = {};
  // One that is gone is kept a while, unsent: a stale board can drop a decision and re-add it.
  for (const [id, e] of Object.entries(ledger ?? {})) if (now - e.last < FORGET_SECS) next[id] = e;
  const quiet = inQuiet(watch.settings, at);
  // New ones join the batch that is already waiting to go out for the first time.
  const batchDue = () => Math.min(now + BATCH_SECS, ...Object.values(next).filter((e) => e.state === "queued" && e.attempts === 0 && e.due > now).map((e) => e.due));
  for (const d of decisions) {
    const id = seenId(d);
    let e: Delivery | undefined = next[id];
    const old = ledger?.[id];
    if (!e && old) {
      // Not looked at for a while (the app was closed, the PC slept): it is the same wait when it
      // began before then. A land's beginning is in its issue's detail.
      const unread = undetailed(d, details) || (d.kind === "land" && !detailOf(d, details));
      if (old.state === "queued" || unread || d.since <= old.last) e = old;
      if (unread) {
        next[id] = old;
        continue;
      }
    }
    if (ledger !== null && undetailed(d, details)) {
      if (e) next[id] = { ...e, last: now };
      continue;
    }
    e = e ? { ...e, last: now } : { state: ledger === null ? "skipped" : "queued", last: now, attempts: 0, due: batchDue() };
    if (inView(d, watch)) e.state = "read";
    else if (e.state === "queued") {
      const kind = kindOf(d, detailOf(d, details));
      if (quiet || !kind || !watch.settings.kinds[kind]) e.state = "skipped";
      // The last attempt was never answered (the app stopped during it, or the OS hung).
      else if (e.attempts >= MAX_ATTEMPTS && e.due <= now) e.state = "failed";
      // The clock was set back: nothing waits longer than the longest retry.
      else if (e.due > now + RETRY_SECS[RETRY_SECS.length - 1]) e.due = now + BATCH_SECS;
    }
    next[id] = e;
  }
  return next;
}

/** The ledger as a new run takes it up: what was never sent goes out as one batch, with what came while the app was closed. */
export function resume(ledger: Ledger, now: number): Ledger {
  const wait = (e: Delivery) => (e.attempts === 0 ? now + BATCH_SECS : Math.max(e.due, now + BATCH_SECS));
  return Object.fromEntries(Object.entries(ledger).map(([id, e]) => [id, e.state === "queued" ? { ...e, due: wait(e) } : e]));
}

/** The queued decisions that can be told, with when each is due. One that is not waiting now, or whose detail is not read, cannot. */
export function queued(ledger: Ledger, decisions: Decision[], details: Map<string, IssueDetail>): (Fresh & { id: string; due: number })[] {
  return decisions.flatMap((decision) => {
    const id = seenId(decision);
    const e = ledger[id];
    if (e?.state !== "queued" || undetailed(decision, details)) return [];
    const kind = kindOf(decision, detailOf(decision, details));
    return kind ? [{ id, due: e.due, decision, kind, line: lineOf(decision, kind) }] : [];
  });
}

const change = (ledger: Ledger, ids: string[], to: (e: Delivery) => Delivery): Ledger => ({
  ...ledger,
  ...Object.fromEntries(ids.filter((id) => ledger[id]).map((id) => [id, to(ledger[id])])),
});

/** `ids` are about to be handed to the OS. Stored before they are, so attempts stay limited across crashes. */
export const sending = (ledger: Ledger, ids: string[], now: number) => change(ledger, ids, (e) => ({ ...e, attempts: e.attempts + 1, due: now + ANSWER_SECS }));

/** The OS answered for `ids`. What the person read, or turned off, meanwhile stays so. */
export const answered = (ledger: Ledger, ids: string[], ok: boolean, now: number) =>
  change(ledger, ids, (e) => {
    if (ok) return e.state === "queued" || e.state === "failed" ? { ...e, state: "delivered" } : e;
    if (e.state !== "queued") return e;
    return e.attempts >= MAX_ATTEMPTS ? { ...e, state: "failed" } : { ...e, due: now + RETRY_SECS[Math.max(0, e.attempts - 1)] };
  });

const STATES: DeliveryState[] = ["queued", "delivered", "read", "skipped", "failed"];

/**
 * The stored ledger, or null when there is none (the first run). `seen` is what earlier versions
 * stored instead: when each decision was last seen, every one of them taken as told.
 */
export function parseLedger(stored: unknown, seen: unknown): Ledger | null {
  const entries = (v: unknown) => (v && typeof v === "object" && !Array.isArray(v) ? Object.entries(v) : null);
  const ledger = entries(stored);
  if (ledger) {
    const whole = ([, e]: [string, Delivery | null]) => !!e && STATES.includes(e.state) && [e.last, e.attempts, e.due].every(Number.isFinite);
    return Object.fromEntries(ledger.filter(whole));
  }
  const told = entries(seen);
  return told && Object.fromEntries(told.filter(([, ts]) => Number.isFinite(ts)).map(([id, last]) => [id, { state: "delivered", last, attempts: 0, due: 0 }]));
}

/**
 * Whether the person has the decision in front of them: the Inbox is in view and lists it. With the
 * Inbox filtered to a project (NIT-236), another project's decisions are not in view, so they still
 * notify.
 */
export function inView(d: Decision, opts: { inboxInView: boolean; inboxProject?: string | null }): boolean {
  return opts.inboxInView && (!opts.inboxProject || projectOf(d)?.toUpperCase() === opts.inboxProject.toUpperCase());
}

/** One notification for a batch: the decision itself when it is one, else how many and the first two. */
export function messageOf(batch: Fresh[]): { title: string; body: string; decision: string | null } {
  if (batch.length === 1) return { title: TITLE[batch[0].kind], body: batch[0].line, decision: batch[0].decision.id };
  const more = batch.length > 2 ? `\nand ${batch.length - 2} more` : "";
  return { title: `${batch.length} decisions waiting`, body: batch.slice(0, 2).map((f) => f.line).join("\n") + more, decision: null };
}
