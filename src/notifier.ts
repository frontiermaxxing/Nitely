// Sends the notifications src/notify.ts decides on: batched, stored before each step so nothing
// queued is lost when the app stops, and tried again a limited number of times when the OS refuses.
// It holds no React and no Tauri, so node:test drives it with a clock and an OS of its own.

import type { Decision } from "./decisions.ts";
import { answered, messageOf, queued, resume, sending, track, type Ledger, type Watch } from "./notify.ts";
import type { IssueDetail } from "./types";

export interface NotifierIo {
  /** The stored ledger, or null on the first run. Read once: from then on the notifier's own is the truth, stored or not. */
  load: () => Ledger | null;
  save: (ledger: Ledger) => void;
  /** Hands one notification to the OS; rejects when it does not take it. */
  send: (message: ReturnType<typeof messageOf>) => Promise<unknown>;
  /** Unix seconds. */
  now: () => number;
  /** Runs `fn` after `ms`; returns what cancels it. */
  after: (ms: number, fn: () => void) => () => void;
}

export interface View extends Watch {
  decisions: Decision[];
  details: Map<string, IssueDetail>;
}

export class Notifier {
  private io: NotifierIo;
  private ledger: Ledger | null = null;
  private loaded = false;
  private view: View | null = null;
  private cancel: (() => void) | null = null;

  constructor(io: NotifierIo) {
    this.io = io;
  }

  /** What waits and what the person sees, for the next step; `step` acts on it. */
  look(view: View | null) {
    this.view = view;
  }

  /** Takes in what changed, sends what is due and sets the timer for the rest. */
  step() {
    if (!this.view) return;
    const now = this.io.now();
    if (!this.loaded) {
      this.loaded = true;
      const stored = this.io.load();
      this.ledger = stored && resume(stored, now);
    }
    const { decisions, details } = this.view;
    this.ledger = track(this.ledger, decisions, details, this.view, now);
    const batch = queued(this.ledger, decisions, details).filter((f) => f.due <= now);
    const ids = batch.map((f) => f.id);
    if (batch.length > 0) this.ledger = sending(this.ledger, ids, now);
    this.io.save(this.ledger);
    this.schedule();
    if (batch.length === 0) return;
    const settle = (ok: boolean) => {
      this.ledger = answered(this.ledger ?? {}, ids, ok, this.io.now());
      this.io.save(this.ledger);
      this.schedule();
    };
    this.io.send(messageOf(batch)).then(
      () => settle(true),
      () => settle(false),
    );
  }

  /** Stops sending until the next `look` and `step`; what is queued stays queued. */
  stop() {
    this.view = null;
    this.schedule();
  }

  private schedule() {
    this.cancel?.();
    this.cancel = null;
    if (!this.view || !this.ledger) return;
    const waiting = queued(this.ledger, this.view.decisions, this.view.details);
    if (waiting.length === 0) return;
    const ms = Math.max(0, Math.ceil((Math.min(...waiting.map((f) => f.due)) - this.io.now()) * 1000));
    this.cancel = this.io.after(ms, () => this.step());
  }
}
