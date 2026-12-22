import { ApprovalSolution } from "../ApprovalSolution";
import { approvalSolution, automatedReviewEvidence } from "../approvalEvidence";
import type { ApprovalGate, AskBrief, SolutionSummary } from "../types";
import { HAND_BACK, answerOf, askView, bringBack, foldRepeats, isLater, laterLast, putOff, sendLabel, storeLater, storedLater, toggled } from "../askView";
import "../ask-decision.css";
import { useCallback, useEffect, useRef, useState } from "react";
import { signedGet, signedPost, unreachable } from "./api";
import { keyProject, phoneProjects, shownIndex, type Shown } from "./select";
import { plain } from "./plain";
import { Rich } from "./Rich";
import { LastDay } from "./Report";
import { acceptMessage, answerMessage, approvalMessage, sendBackMessage, sign, type Device } from "./keys";
import { StationTrack } from "../ui/StationTrack";
import { SeverityMark } from "../ui/SeverityMark";
import { Select } from "../ui/Select";
import { VENDOR_LABEL, vendorOf } from "../ui/agents";
import { describeTrack, type Track } from "../ui/lifecycle";
import "../ui/ui.css";

interface PhoneIssue {
  key: string;
  title: string;
  kind: string;
  priority: number;
  state: string;
  track: Track;
}

/** A decision the phone can make (crates/nitely-core/src/phone.rs `decisions`). */
export interface PhoneDecision {
  kind: "ask" | "approve";
  id: string;
  since: number;
  issue: PhoneIssue | null;
  ask?: { id: number; question: string; options: string[]; asked_by: string; finding?: { priority: number; text: string } | null; brief?: AskBrief | null };
  /** The same question asked again in the same words: the answer goes to these too. */
  repeats?: number[];
  patch_id?: string;
  commit_sha?: string;
  solution?: SolutionSummary | null;
  gate?: ApprovalGate | null;
  pr_url?: string | null;
  reasons?: string[];
  review?: { reviewer: string; verdict: string; note: string; findings: { priority: number; text: string; carried?: boolean }[] };
}

/** The decisions with a question asked again in the same words shown once (`foldRepeats`). */
function folded(decisions: PhoneDecision[]): PhoneDecision[] {
  const asks = decisions.flatMap((d) => (d.ask ? [{ ...d.ask, issue_key: d.issue?.key ?? null }] : []));
  const repeats = new Map(foldRepeats(asks).map((f) => [f.ask.id, f.repeats]));
  return decisions.flatMap((d) => (!d.ask ? [d] : repeats.has(d.ask.id) ? [{ ...d, repeats: repeats.get(d.ask.id) }] : []));
}

interface Decisions {
  decisions: PhoneDecision[];
  at_pc: number;
}

const nowSecs = () => Math.floor(Date.now() / 1000);
const who = (actorOrVendor: string) => {
  const v = vendorOf(actorOrVendor);
  return v === "other" ? "An agent" : VENDOR_LABEL[v];
};

/** The decisions waiting on the person, one per screen, with their actions at the bottom. */
export function Inbox(props: { device: Device; onGone: (why: string) => void }) {
  const { device } = props;
  const [data, setData] = useState<Decisions | null>(null);
  // The decision on screen, by id: a refresh that adds or removes others never swaps it out (and
  // with it a half-written answer). Its position is kept for when it goes.
  const [shown, setShown] = useState<Shown>({ id: null, index: 0 });
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);
  // Bumped on every load, so the report under the decisions reads again with them.
  const [loads, setLoads] = useState(0);

  const load = useCallback(async () => {
    try {
      const r = await signedGet<Decisions>(device, "/phone/api/decisions");
      if (r.status === 401 && /not paired/.test(r.body.error ?? "")) return props.onGone("This phone was removed in the Nitely app.");
      if (r.status !== 200) return setError(r.body.error ?? `The PC answered ${r.status}.`);
      setError(null);
      setData(r.body);
      setLoads((n) => n + 1);
    } catch (e) {
      setError(unreachable(e));
    }
  }, [device]);

  // On open, when the phone comes back to the page, and every 20 seconds while it is shown.
  useEffect(() => {
    load();
    const t = setInterval(() => document.visibilityState === "visible" && load(), 20000);
    const back = () => document.visibilityState === "visible" && load();
    document.addEventListener("visibilitychange", back);
    return () => {
      clearInterval(t);
      document.removeEventListener("visibilitychange", back);
    };
  }, [load]);

  // The project filter (NIT-236): kept on the phone, and back to all once its project has nothing left.
  const [wanted, setWanted] = useState<string | null>(storedProject);
  // What was put off for later goes last; it still waits, and still counts.
  const [later, setLater] = useState(() => storedLater(nowSecs()));
  const all = laterLast(folded(data?.decisions ?? []), later, nowSecs());
  const { counts, project } = phoneProjects(all.map((d) => d.issue?.key), wanted);
  const pickProject = (p: string | null) => {
    setWanted(p);
    storeProject(p);
    setShown({ id: null, index: 0 });
  };
  const list = project ? all.filter((d) => keyProject(d.issue?.key) === project) : all;
  // A project with nothing left is let go of for good: new work in it later does not filter again.
  useEffect(() => {
    if (data && wanted && !project) pickProject(null);
  }, [data, wanted, project]);
  const index = shownIndex(list.map((d) => d.id), shown);
  const current = list[index];
  // Whatever is on screen is pinned by id, the first one included, and its position follows it on
  // every refresh: when it goes, the one after it takes its place.
  useEffect(() => {
    if (current && (current.id !== shown.id || index !== shown.index)) setShown({ id: current.id, index });
  }, [current, shown.id, shown.index, index]);
  const move = (by: number) => {
    const next = Math.max(0, Math.min(list.length - 1, index + by));
    setShown({ id: list[next]?.id ?? null, index: next });
  };

  const onLater = () => {
    const off = !isLater(later, current.id, nowSecs());
    const next = off ? putOff(later, current.id, nowSecs()) : bringBack(later, current.id);
    setLater(next);
    storeLater(next);
    // On to the one after it, unless only it is left.
    if (off) setShown({ id: (list[index + 1] ?? list.find((d) => d.id !== current.id) ?? current).id, index });
  };

  // A clearly sideways swipe moves between decisions; a scroll, or a gesture in a text field, does not.
  const touch = useRef<{ x: number; y: number } | null>(null);
  const swipe = {
    onTouchStart: (e: React.TouchEvent) => {
      const inField = (e.target as HTMLElement).closest("textarea, input");
      touch.current = inField ? null : { x: e.touches[0].clientX, y: e.touches[0].clientY };
    },
    onTouchEnd: (e: React.TouchEvent) => {
      if (!touch.current) return;
      const dx = e.changedTouches[0].clientX - touch.current.x;
      const dy = e.changedTouches[0].clientY - touch.current.y;
      touch.current = null;
      if (Math.abs(dx) > 60 && Math.abs(dx) > 2 * Math.abs(dy)) move(dx < 0 ? 1 : -1);
    },
  };

  // The decided one leaves the list at the next load and the one after it moves into its place.
  // The selection is not touched here: by the time a slow reply arrives the person may be on
  // another decision, writing in it.
  const decided = async (what: string) => {
    setDone(what);
    await load();
  };

  if (!data && !error) return <section className="ph-body ph-quiet-page">Loading…</section>;
  return (
    <section className="ph-body ph-inbox" {...swipe}>
      {error && <p className="ph-error">{error}</p>}
      {done && (
        <p className="ph-done" role="status">
          {done}
        </p>
      )}
      {data && list.length === 0 && (
        <div className="ph-empty">
          <h1>Nothing to decide here</h1>
          <p>{data.at_pc > 0 ? `${data.at_pc} more ${data.at_pc === 1 ? "thing waits" : "things wait"} for you at the PC.` : "No question or approval waits for you."}</p>
          <div className="ph-actions">
            <button className="ph-btn" onClick={load}>
              Check again
            </button>
          </div>
        </div>
      )}
      {/* While filtered, always: it is the way back to every project. */}
      {(counts.length > 1 || project !== null) && (
        <Select
          className="ph-project"
          aria-label="Project"
          value={project ?? ""}
          onChange={(v) => pickProject(v || null)}
          options={[
            { value: "", label: `Every project (${all.length})` },
            ...counts.map((c) => ({ value: c.project, label: `${c.project} (${c.count})` })),
          ]}
        />
      )}
      {current && (
        <>
          <div className="ph-nav">
            <button className="ph-arrow" aria-label="Previous" disabled={index === 0} onClick={() => move(-1)}>
              ‹
            </button>
            <span className="ph-count">
              {index + 1} of {list.length}
              {data && data.at_pc > 0 && <span className="ph-quiet"> · {data.at_pc} at the PC</span>}
            </span>
            <button className="ph-arrow" aria-label="Next" disabled={index === list.length - 1} onClick={() => move(1)}>
              ›
            </button>
          </div>
          <Decision key={current.id} decision={current} device={device} onDecided={decided} onError={setError} later={isLater(later, current.id, nowSecs())} onLater={onLater} />
        </>
      )}
      {data && <LastDay device={device} open={list.length === 0} version={loads} />}
    </section>
  );
}

/** The PC's own answer to a call, told apart from not reaching it. */
class Refused extends Error {}

/** What a question asks for, over it: a permission or a task never passes for a plain question. */
const PHONE_KIND: Record<"choice" | "permission" | "task" | "none", (agent: string) => string> = {
  choice: (a) => `${a} needs your choice`,
  permission: (a) => `${a} asks for your permission`,
  task: () => "Only you can do this",
  none: (a) => `${a} asks`,
};

/** Where the phone keeps the project its Inbox is filtered to. Storage can be missing or refuse. */
const PROJECT_KEY = "nitely.phone.project";
function storedProject(): string | null {
  try {
    return localStorage.getItem(PROJECT_KEY) || null;
  } catch {
    return null;
  }
}
function storeProject(project: string | null) {
  try {
    if (project) localStorage.setItem(PROJECT_KEY, project);
    else localStorage.removeItem(PROJECT_KEY);
  } catch {
    // Not kept: the filter holds until the page closes.
  }
}

function IssueHead(props: { issue: PhoneIssue; title?: string }) {
  return (
    <div className="ph-issue">
      <div className="ph-issue-key">{props.issue.key}</div>
      <h1 className="ph-issue-title">{props.title ?? props.issue.title}</h1>
      {/* The compact track and its words: the full one's labels do not fit a phone's width. */}
      <div className="ph-track">
        <StationTrack track={props.issue.track} size="mini" />
        <span>{describeTrack(props.issue.track)}</span>
      </div>
    </div>
  );
}

function Decision(props: { decision: PhoneDecision; device: Device; onDecided: (what: string) => void; onError: (e: string | null) => void; later: boolean; onLater: () => void }) {
  const { decision: d, device } = props;
  const [busy, setBusy] = useState(false);
  const [writing, setWriting] = useState<"answer" | "sendback" | "accept" | "decline" | null>(null);
  const [text, setText] = useState("");

  const send = async (path: string, body: Record<string, unknown>, what: string) => {
    setBusy(true);
    props.onError(null);
    try {
      const r = await signedPost<{ ok: boolean }>(device, path, body);
      if (r.status === 200) props.onDecided(what);
      else props.onError(r.body.error ?? `The PC answered ${r.status}.`);
    } catch (e) {
      props.onError(unreachable(e));
    }
    setBusy(false);
  };

  const answer = async (value: string) => {
    setBusy(true);
    props.onError(null);
    try {
      // Each question is answered under its own signature, one asked again in the same words too.
      for (const id of [d.ask!.id, ...(d.repeats ?? [])]) {
        const time = nowSecs();
        const r = await signedPost<{ ok: boolean }>(device, "/phone/api/answer", { ask: id, answer: value, time, signature: sign(device.secret, answerMessage(id, value, time)) });
        if (r.status !== 200) throw new Refused(r.body.error ?? `The PC answered ${r.status}.`);
      }
      props.onDecided(`Answered: ${value}`);
    } catch (e) {
      props.onError(e instanceof Refused ? e.message : unreachable(e));
    }
    setBusy(false);
  };
  const approve = () => {
    const key = d.issue!.key;
    const time = nowSecs();
    send("/phone/api/approve", { key, patch: d.patch_id, time, signature: sign(device.secret, approvalMessage(key, d.patch_id!, time)) }, `Approved ${key}.`);
  };
  // A review finding the agent asks the person to accept as it is (NIT-191); the reason goes on
  // one line, as the PC keeps it, so what the phone signs is what is checked later.
  const finding = d.kind === "ask" ? (d.ask!.finding ?? null) : null;
  const view = d.kind === "ask" && !finding ? askView(d.ask!) : null;
  const [picked, setPicked] = useState<string[]>(view?.picked ?? []);
  const reply = view && answerOf(view, picked, text);
  const oneLine = (s: string) => s.trim().split(/\s+/).join(" ");
  const accept = () => {
    const key = d.issue!.key;
    const time = nowSecs();
    const reason = oneLine(text);
    send("/phone/api/accept", { ask: d.ask!.id, patch: d.patch_id, reason, time, signature: sign(device.secret, acceptMessage(key, d.patch_id!, finding!.text, reason, time)) }, `Accepted for ${key}.`);
  };
  const decline = () => {
    const time = nowSecs();
    const why = oneLine(text);
    send("/phone/api/decline", { ask: d.ask!.id, why, time, signature: sign(device.secret, answerMessage(d.ask!.id, why, time)) }, `Sent back: it stays a defect to fix.`);
  };
  const sendBack = () => {
    const key = d.issue!.key;
    const time = nowSecs();
    const reason = text.trim();
    send("/phone/api/sendback", { key, reason, time, signature: sign(device.secret, sendBackMessage(key, reason, time)) }, `Sent ${key} back to the agents.`);
  };

  return (
    <article className="ph-decision">
      <div className={`ph-kind ph-kind-${d.kind}`}>{finding ? "Accept this review finding?" : view ? PHONE_KIND[view.kind ?? "none"](who(d.ask!.asked_by)) : "Approve this change?"}</div>
      {view && d.issue && (
        <p className="ph-about">
          <span className="ph-key">{d.issue.key}</span> {d.issue.title}
        </p>
      )}
      {!view && d.issue && <IssueHead issue={d.issue} title={d.kind === "approve" ? approvalSolution(d).title : undefined} />}

      {finding && (
        <div className="ph-why">
          <ul className="ph-findings">
            <li>
              <SeverityMark priority={finding.priority} /> <Rich text={finding.text} />
            </li>
          </ul>
          <h2>Why {who(d.ask!.asked_by)} asks you to accept it as it is</h2>
        </div>
      )}
      {finding && (
        <p className="ph-question">
          <Rich text={d.ask!.question} />
        </p>
      )}
      {view && (
        <>
          <h1 className="ph-ask">
            <Rich text={view.question} />
          </h1>
          {view.lead && (
            <p>
              <Rich text={view.lead} />
            </p>
          )}
          {view.stake && (
            <p>
              <strong>{view.kind === "permission" ? "A yes covers:" : "At stake:"}</strong> {view.stake}
            </p>
          )}
          {view.why && (
            <p>
              <strong>Why you:</strong> {view.why}
            </p>
          )}
          {!!d.repeats?.length && <p className="ph-quiet">Asked {d.repeats.length + 1} times in the same words. Your answer goes to each.</p>}
          {view.multiple && <p className="ph-quiet">Pick any that apply.</p>}
          <div className="ask-choices" role="group" aria-label="Answers">
            {view.choices.map((c) => (
              <button key={c.value} className={`ask-choice${view.multiple ? " many" : ""}`} aria-pressed={picked.includes(c.value)} disabled={busy} onClick={() => setPicked(toggled(view, picked, c.value))}>
                <span className="ask-choice-mark" aria-hidden="true" />
                <span className="ask-choice-text">
                  <span>
                    {plain(c.label)} {c.recommended && <span className="ask-recommended">Recommended</span>}
                  </span>
                  {c.effect && <span className="ask-effect">{c.effect}</span>}
                </span>
              </button>
            ))}
          </div>
          {view.recommendation && (
            <p>
              <strong>The agent’s reasoning:</strong> <Rich text={view.recommendation} />
            </p>
          )}
          {view.details.map((more) => (
            <details key={more.title} className="ask-more">
              <summary>{more.title}</summary>
              <p className="ph-more">
                <Rich text={more.text} />
              </p>
            </details>
          ))}
        </>
      )}
      {finding && <p className="ph-quiet">Accepting signs your decision: it no longer blocks the land, and the next review is told. Sent back, it stays a defect to fix.</p>}
      {d.kind === "approve" && (
        <div className="ph-why">
          {d.issue && <ApprovalSolution evidence={d} issue={d.issue} />}
          {d.pr_url && /^https?:\/\//i.test(d.pr_url) ? <p><a href={d.pr_url} target="_blank" rel="noreferrer">View submitted changes in PR</a></p> : <p className="ph-quiet">No PR verified for this revision. Open this issue on your PC for details.</p>}
          {(d.reasons ?? []).length > 0 && (
            <>
              <h2>Why it waits for you</h2>
              <ul>
                {d.reasons!.map((r) => (
                  <li key={r}>
                    <Rich text={r} />
                  </li>
                ))}
              </ul>
            </>
          )}
          {d.review && automatedReviewEvidence(d.review).ran ? (
            <>
              <h2>
                {who(d.review.reviewer)}'s review {d.review.verdict === "pass" ? "passed" : "asked for changes"}
                {d.review.note && <span className="ph-quiet"> ({d.review.note})</span>}
              </h2>
              {d.review.findings.length === 0 ? (
                <p className="ph-quiet">No findings.</p>
              ) : (
                <ul className="ph-findings">
                  {d.review.findings.map((f) => (
                    <li key={f.text}>
                      <SeverityMark priority={f.priority} /> <Rich text={f.text} />
                    </li>
                  ))}
                </ul>
              )}
            </>
          ) : <p>{automatedReviewEvidence(d.review).text}</p>}
        </div>
      )}

      <div className="ph-actions">
        {writing ? (
          <>
            <label className="ph-field">
              <span>{writing === "answer" ? (picked.length ? "Your note" : "Your answer") : writing === "accept" ? "Why you accept it, in one line" : writing === "decline" ? "Why not, in one line" : "What should change"}</span>
              <textarea rows={writing === "accept" || writing === "decline" ? 2 : 4} value={text} autoFocus onChange={(e) => setText(e.target.value)} />
            </label>
            <button
              className="ph-btn ph-primary"
              disabled={busy || (writing === "answer" ? !reply : !text.trim())}
              onClick={() => (writing === "answer" ? reply && answer(reply) : writing === "accept" ? accept() : writing === "decline" ? decline() : sendBack())}
            >
              {writing === "answer" && view ? sendLabel(view, picked, text) : writing === "accept" ? "Accept" : "Send back"}
            </button>
            <button className="ph-btn" disabled={busy} onClick={() => (setWriting(null), setText(""))}>
              Cancel
            </button>
          </>
        ) : finding ? (
          <>
            <button className="ph-btn ph-primary" disabled={busy || !d.patch_id} onClick={() => setWriting("accept")}>
              Accept
            </button>
            <button className="ph-btn" disabled={busy} onClick={() => setWriting("decline")}>
              Send back
            </button>
          </>
        ) : view ? (
          <>
            {view.choices.length > 0 && (
              <button className="ph-btn ph-primary ph-send" disabled={busy || !reply} onClick={() => reply && answer(reply)}>
                {plain(sendLabel(view, picked, text))}
              </button>
            )}
            <button className={`ph-btn${view.choices.length ? "" : " ph-primary"}`} disabled={busy} onClick={() => setWriting("answer")}>
              {picked.length ? "Add a note" : view.choices.length ? "Answer in words" : "Answer"}
            </button>
            <button className="ph-btn" disabled={busy} onClick={() => (setPicked([]), setText(HAND_BACK), setWriting("answer"))}>
              Not mine to decide
            </button>
          </>
        ) : (
          <>
            <button className="ph-btn ph-primary" disabled={busy} onClick={approve}>
              Approve change
            </button>
            <button className="ph-btn" disabled={busy} onClick={() => setWriting("sendback")}>
              Send back
            </button>
          </>
        )}
        {!writing && (
          <button className="ph-later" disabled={busy} onClick={props.onLater}>
            {props.later ? "Bring back among the others" : "Later"}
          </button>
        )}
      </div>
    </article>
  );
}
