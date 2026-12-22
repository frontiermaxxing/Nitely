// A question as the short decision the Inbox and the phone show (NIT-803). One asked with a brief
// (crates/nitely-core/src/ask_brief.rs) shows what its agent said. One asked in words only, as every
// question before briefs was, is only rearranged: its own question first, a sentence or two of its
// own words, and the whole text folded under them. Nothing is added to it: no kind, no
// recommendation it does not state, and no option it does not offer.

import type { Ask, AskBrief } from "./types";

/** What the view reads of an ask; the phone's has no more. */
export type AskWords = Pick<Ask, "question" | "options"> & { brief?: AskBrief | null };

export interface AskChoice {
  /** The words that go back as the answer: the option as the agent wrote it. */
  value: string;
  label: string;
  effect: string | null;
  recommended: boolean;
}

export interface AskView {
  kind: "choice" | "permission" | "task" | null;
  /** The decision, in one line (Markdown inline). */
  question: string;
  /** For a long question asked in words: the start of its own explanation. */
  lead: string | null;
  stake: string | null;
  why: string | null;
  choices: AskChoice[];
  multiple: boolean;
  /** Why the marked options are recommended, or the agent's own sentence when it names no option. */
  recommendation: string | null;
  /** What is picked before the person touches it. */
  picked: string[];
  /** The long parts, folded: a title and Markdown. */
  details: { title: string; text: string }[];
}

/** A question in words up to this long shows as it is. */
const SHORT = 200;
/** How much of a long question's explanation stays in view. */
const LEAD = 240;

/**
 * Words that ask for leave to act. What such a question covers, and what cannot be undone, can be in
 * any sentence of it, so all of them stay in view; the question is still not called a permission.
 */
const ASKS_LEAVE = /\b(?:may|can|could|shall|should) (?:I|we|agents)\b|\b(?:do you approve|approve|allow|let me)\b/i;

const TRIAGE = /^([\s\S]*?)\n\nTriage looked first \(([\s\S]*?)\): ([\s\S]*)$/;
const MARKED = /\s*\(recommended\)/i;
const RECOMMENDS = /(?:^|[.!?]\s+|\n\s*)((?:(?:I|we) recommend\b|My recommendation\b|Recommendation:|Recommended:)[^\n]*?[.!?](?=\s|$)|(?:(?:I|we) recommend\b|My recommendation\b|Recommendation:|Recommended:)[^\n]*)/i;

export function askView(ask: AskWords): AskView {
  return ask.brief ? briefView(ask, ask.brief) : wordsView(ask);
}

function briefView(ask: AskWords, b: AskBrief): AskView {
  const recommended = new Set(b.recommended ?? []);
  const choices = ask.options.map((value, i) => ({ value, label: value, effect: b.effects?.[i] || null, recommended: recommended.has(value) }));
  // A task asks for one thing: that it is done.
  if (b.kind === "task" && choices.length === 0) choices.push({ value: "Done", label: "I have done it", effect: null, recommended: false });
  // Triage hands on a question as its agent worded it, which can be long.
  const words = condense(ask.question);
  return {
    kind: b.kind ?? null,
    question: words.question,
    lead: words.lead,
    stake: b.stake ?? null,
    why: b.why_you ?? null,
    choices,
    multiple: !!b.multiple,
    recommendation: b.reason ?? null,
    // Only a choice starts on its recommendation: a permission is always the person's own pick.
    picked: b.kind === "choice" ? choices.filter((c) => c.recommended).map((c) => c.value) : [],
    details: [...(words.full ? [{ title: "The full question", text: words.full }] : []), ...(b.evidence ? [{ title: "Evidence", text: b.evidence }] : [])],
  };
}

function wordsView(ask: AskWords): AskView {
  const triage = TRIAGE.exec(ask.question.trim());
  const asked = triage ? triage[1] : ask.question.trim();
  const words = condense(asked);
  const said = RECOMMENDS.exec(asked)?.[1].trim() ?? null;
  const named = recommendedOption(ask.options, said);
  return {
    // Whether it asks for a permission is not known, so nothing starts picked.
    kind: null,
    question: words.question,
    lead: words.lead,
    stake: null,
    why: null,
    choices: ask.options.map((value) => ({ value, label: value.replace(MARKED, "").trim() || value, effect: null, recommended: value === named })),
    multiple: false,
    // A short question already says it in view.
    recommendation: words.full ? said : null,
    picked: [],
    details: [
      ...(words.full ? [{ title: "The full question", text: words.full }] : []),
      ...(triage ? [{ title: "What triage found", text: `${triage[3].trim()}\n\nWhy it came to you: ${triage[2].trim()}` }] : []),
    ],
  };
}

/** The one option the agent's words name as recommended; null when they name none, or more than one could be meant. */
function recommendedOption(options: string[], said: string | null): string | null {
  const marked = options.filter((o) => MARKED.test(o));
  if (marked.length) return marked.length === 1 ? marked[0] : null;
  const name = /^(?:Recommendation|Recommended):\s*(.+?)[.!]?$/i.exec(said ?? "")?.[1].toLowerCase();
  if (!name) return null;
  const named = options.filter((o) => o.toLowerCase().startsWith(name) && !/^\w/.test(o.slice(name.length)));
  return named.length === 1 ? named[0] : null;
}

/** A question's own words with the asking first; `full` is the whole text when anything was left out of view. */
function condense(text: string): { question: string; lead: string | null; full: string | null } {
  const whole = text.trim();
  if (whole.length <= SHORT && !whole.includes("\n")) return { question: whole, lead: null, full: null };
  const said = whole
    .split(/\n+/)
    .map((l) => l.trim())
    // A list or a table belongs to the full text.
    .filter((l) => l && !/^([-*+|>#]|\(?\d+[.)]\s|```)/.test(l))
    .flatMap((l) => l.split(/(?<=[.!?]["'”)]?)\s+(?=["'“(`[]?[A-Z0-9])/));
  if (said.length === 0) return { question: whole.split("\n")[0], lead: null, full: whole };
  const asks = said.filter((s) => /\?["'”)]?$/.test(s));
  // Several questions in one all show: an answer to the first alone would leave the rest open.
  const heads = asks.length ? asks : said.slice(0, 1);
  const cap = heads.some((s) => ASKS_LEAVE.test(s)) ? Infinity : LEAD;
  const lead: string[] = [];
  for (const s of said) {
    if (heads.includes(s) || RECOMMENDS.test(s) || /^\([^)]*\)\.?$/.test(s)) continue;
    if (lead.length && [...lead, s].join(" ").length > cap) break;
    lead.push(s);
  }
  const question = heads.join(" ");
  const shown = lead.join(" ") || null;
  return { question, lead: shown, full: whole === question ? null : whole };
}

/** The picks an ask still offers, in its options' order. */
export function pickedOf(view: AskView, picked: string[]): string[] {
  const on = view.choices.filter((c) => picked.includes(c.value)).map((c) => c.value);
  return view.multiple ? on : on.slice(0, 1);
}

/** The picks after a click on `value`: one at a time, or added and removed when several go together. */
export function toggled(view: AskView, picked: string[], value: string): string[] {
  const on = picked.includes(value);
  if (!view.multiple) return on ? [] : [value];
  return pickedOf(view, on ? picked.filter((p) => p !== value) : [...picked, value]);
}

/**
 * The answer the agent reads: one option in its exact words, several as a list, then any words of
 * the person's. Null when there is nothing to send.
 */
export function answerOf(view: AskView, picked: string[], words: string): string | null {
  const on = pickedOf(view, picked);
  const note = words.trim();
  if (on.length === 0) return note || null;
  const chosen = on.length === 1 ? on[0] : on.map((p) => `- ${p}`).join("\n");
  return note ? `${chosen}\nNote: ${note}` : chosen;
}

/** The options an answer picked, to mark them on an answered question. */
export function answeredWith(options: string[], answer: string | null): string[] {
  if (!answer) return [];
  if (options.includes(answer)) return [answer];
  const lines = answer.split("\n").map((l) => l.replace(/^- /, ""));
  const end = lines.findIndex((l) => l.startsWith("Note: "));
  return options.filter((o) => lines.slice(0, end < 0 ? undefined : end).includes(o));
}

/** The one button that sends: it says what goes back, so a permission is never given by a bare "OK". */
export function sendLabel(view: AskView, picked: string[], words: string): string {
  const on = pickedOf(view, picked);
  const label = (v: string) => view.choices.find((c) => c.value === v)!.label;
  if (on.length === 1) return `${view.kind === "permission" ? "Confirm" : "Answer"}: ${label(on[0])}`;
  if (on.length > 1) return `${view.kind === "permission" ? "Confirm" : "Answer with"} these ${on.length}`;
  if (words.trim()) return "Send your answer";
  return view.choices.length ? (view.multiple ? "Pick one or more" : "Pick an answer") : "Write an answer";
}

/** Puts a question back on its agent, as words the person sees before they send them. It must never read as a yes. */
export const HAND_BACK = "This is not a decision I need to make. Look into it yourself, and ask again only for what you cannot settle. This approves nothing.";

/**
 * Questions asked again in the same words on the same issue, as one (NIT-803): the first of each,
 * with the ids of the others, which the same answer goes to. Any difference (a word, an option,
 * what a yes covers) keeps them apart, and so does having no issue to say what they are about. A
 * permission is never folded: each one asked is given on its own.
 */
export function foldRepeats<T extends AskWords & { id: number; issue_key: string | null; finding?: unknown }>(asks: T[]): { ask: T; repeats: number[] }[] {
  const out: { ask: T; repeats: number[] }[] = [];
  const first = new Map<string, { ask: T; repeats: number[] }>();
  for (const ask of [...asks].sort((a, b) => a.id - b.id)) {
    const entry = { ask, repeats: [] as number[] };
    if (ask.issue_key && !ask.finding && ask.brief?.kind !== "permission") {
      const same = JSON.stringify([ask.issue_key.toUpperCase(), ask.question.trim().replace(/\s+/g, " "), ask.options, ask.brief ?? null]);
      const known = first.get(same);
      if (known) {
        known.repeats.push(ask.id);
        continue;
      }
      first.set(same, entry);
    }
    out.push(entry);
  }
  return out;
}

/** How long Later keeps a decision at the end of the list. */
const LATER_SECS = 24 * 3600;

/** Decisions put off, by id, and until when. They still wait, and still count: they only go last. */
export type Later = Record<string, number>;

export const putOff = (later: Later, id: string, now: number): Later => ({ ...later, [id]: now + LATER_SECS });
export const isLater = (later: Later, id: string, now: number): boolean => (later[id] ?? 0) > now;
export function bringBack(later: Later, id: string): Later {
  const { [id]: _, ...rest } = later;
  return rest;
}
/** Those put off after the others, each in the order they had. */
export function laterLast<T extends { id: string }>(items: T[], later: Later, now: number): T[] {
  return [...items.filter((d) => !isLater(later, d.id, now)), ...items.filter((d) => isLater(later, d.id, now))];
}

const LATER_KEY = "nitely.inbox.later";
/** What is put off on this device. Storage can be missing or refuse. */
export function storedLater(now: number): Later {
  try {
    const kept = JSON.parse(localStorage.getItem(LATER_KEY) ?? "{}") as Later;
    return Object.fromEntries(Object.entries(kept).filter(([, until]) => typeof until === "number" && until > now));
  } catch {
    return {};
  }
}
export function storeLater(later: Later) {
  try {
    localStorage.setItem(LATER_KEY, JSON.stringify(later));
  } catch {
    // Not kept: it holds until the page closes.
  }
}
