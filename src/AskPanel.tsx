import { useEffect, useRef, useState } from "react";
import { invoke } from "./backend";
import type { Ask } from "./types";
import { agentLabel, agentTitle, ago } from "./util";
import { Loading } from "./ui";
import { Markdown } from "./ui/Markdown";
import { DecideFinding, drafts } from "./Inbox";
import { AskAnswer, dropDraft, AskDetails, AskWhat } from "./AskDecision";
import { answeredWith, askView } from "./askView";
import "./issue.css";

export { askIdOf } from "./askToken";

/**
 * One ask as its link opens it (NIT-546): the question, its options, the answer and when, who it
 * reached, and its issue. An answered ask shows as answered, not as missing from the Inbox.
 */
export function AskPanel(props: { id: number; now: number; version: number; onChanged: () => void; onClose: () => void; onOpenIssue: (key: string) => void }) {
  const [ask, setAsk] = useState<Ask | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const [copy, setCopy] = useState("Copy link");
  const pending = useRef(false);
  const read = useRef(0);
  const [revision, refresh] = useState(0);
  useEffect(() => {
    const request = ++read.current;
    invoke<Ask>("ask_detail", { id: props.id }).then(
      (a) => {
        if (request !== read.current || a.id !== props.id) return;
        setAsk(a);
        setError(null);
        if (a.answer != null || (a.closed && !a.reconciliation)) {
          dropDraft(a.id);
          drafts.delete(a.id);
          setFailure(null);
        }
      },
      (e) => request === read.current && setError(String(e)),
    );
    return () => { read.current++; };
  }, [props.id, props.version, revision]);

  async function reply(value: string, accept?: boolean) {
    const text = value.trim();
    if (pending.current || !ask || ask.id !== props.id || (ask.closed && !ask.reconciliation) || ask.answer != null || !text) return;
    if (!!ask.finding !== (accept !== undefined)) return;
    const id = ask.id;
    pending.current = true;
    read.current++;
    setBusy(true);
    setFailure(null);
    try {
      if (accept === undefined) await invoke("answer_ask", { id, answer: text });
      else if (accept) await invoke("accept_finding", { id, reason: text });
      else await invoke("decline_finding", { id, why: text });
      drafts.delete(id);
      dropDraft(id);
      setAsk(null);
      props.onChanged();
    } catch (e) {
      setFailure(String(e));
    } finally {
      pending.current = false;
      read.current++;
      refresh((n) => n + 1);
      setBusy(false);
    }
  }
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && props.onClose();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [props.onClose]);

  return (
    <>
      <div className="panel-veil" onMouseDown={props.onClose} aria-hidden="true" />
      <aside className="panel ask-panel" aria-label={`Ask ${props.id}`} tabIndex={-1}>
        <div className="panel-main">
          <div className="panel-head">
            <span className="panel-crumb">
              {ask?.issue_key && <span className="mono">{ask.issue_key}</span>}
              {ask?.issue_key && <span>/</span>}
              <span className="mono">ask {props.id}</span>
            </span>
            <button className="link small" onClick={async () => {
              try {
                await navigator.clipboard.writeText("http://127.0.0.1:7423/a/" + props.id);
                setCopy("Copied");
              } catch { setCopy("Unable to copy"); }
            }}>{copy}</button>
            <button className="btn ghost" onClick={props.onClose} title="Close (Esc)">
              ✕
            </button>
          </div>
          {error && <p className="error" role="alert">{error} <button className="link" onClick={() => refresh((n) => n + 1)}>Retry</button></p>}
          {failure && <p className="error" role="alert">{failure}</p>}
          {!ask && !error && <Loading />}
          {ask && (
            <div className="ask-body">
              <p className="ask-meta muted small">
                <span title={agentTitle(ask.asked_by)}>{agentLabel(ask.asked_by)}</span> asked {ago(props.now, ask.asked_at)}
              </p>
              <AskWords ask={ask} onOpenIssue={props.onOpenIssue} />
              {(ask.answer != null || ask.closed) && <AskOutcome ask={ask} now={props.now} />}
              {ask.answer == null && (!ask.closed || ask.reconciliation) && (ask.finding ? (
                <>
                  <p><b>P{ask.finding.priority}</b> {ask.finding.text}</p>
                  <p className="muted small">Accepting signs this decision and removes this finding as a blocker. Send it back to request a fix.</p>
                  <DecideFinding askId={ask.id} busy={busy || !!error} onDecide={(accept, line) => void reply(line, accept)} />
                </>
              ) : (
                <AskAnswer askId={ask.id} view={askView(ask)} busy={busy || !!error} onAnswer={(line) => void reply(line)} />
              ))}
              {ask.issue_key && (
                <p className="ask-issue">
                  About{" "}
                  <button className="link mono" onClick={() => props.onOpenIssue(ask.issue_key!)}>
                    {ask.issue_key}
                  </button>
                </p>
              )}
            </div>
          )}
        </div>
      </aside>
    </>
  );
}

/** The question as the Inbox showed it, with the options picked marked. A finding's is the agent's reasoning, shown whole. */
function AskWords({ ask, onOpenIssue }: { ask: Ask; onOpenIssue: (key: string) => void }) {
  if (ask.finding) return <div className="ask-question"><Markdown src={ask.question} onOpenIssue={onOpenIssue} /></div>;
  const view = askView(ask);
  const chosen = answeredWith(ask.options, ask.answer);
  return (
    <>
      <AskWhat view={view} onOpenIssue={onOpenIssue} />
      {(ask.answer != null || (ask.closed && !ask.reconciliation)) && ask.options.length > 0 && (
        <ul className="ask-options" aria-label="Options">
          {view.choices.map((c) => (
            <li key={c.value} className={chosen.includes(c.value) ? "chosen" : undefined}>
              {c.label}
              {c.recommended && " (recommended)"}
              {chosen.includes(c.value) && <span className="muted"> · your answer</span>}
            </li>
          ))}
        </ul>
      )}
      <AskDetails view={view} onOpenIssue={onOpenIssue} />
    </>
  );
}

/** Where the ask stands: answered (and who the answer reached), closed unanswered, or waiting. */
function AskOutcome({ ask, now }: { ask: Ask; now: number }) {
  if (ask.answer != null) {
    return (
      <div className="ask-answer">
        <span className="muted small">You answered {ask.answered_at ? ago(now, ask.answered_at) : ""}</span>
        <p className="ask-answer-words">{ask.answer}</p>
        <span className="muted small">
          {ask.delivered_to
            ? `It reached ${agentLabel(ask.delivered_to)}${ask.delivered_at ? ` ${ago(now, ask.delivered_at)}` : ""}.`
            : "No agent has picked the answer up yet."}
        </span>
      </div>
    );
  }
  const kept = ask.reconciliation;
  if (kept) {
    return (
      <div className="ask-answer">
        <span className="muted small">
          {agentLabel(kept.recorded_by)} {kept.outcome === "decision" ? "recorded that you decided this in chat" : "withdrew this as obsolete"} {ago(now, kept.recorded_at)}. You did not answer it here.
        </span>
        <p>{kept.decision}</p>
        {kept.original_wording && <p className="muted small">Quoted: “{kept.original_wording}”{kept.said_at ? `, ${ago(now, kept.said_at)}` : ""}</p>}
        <p className="muted small">Scope: {kept.scope}</p>
        <p className="muted small">Source: {kept.source_thread}</p>
        <p className="muted small">Evidence: {kept.evidence}</p>
      </div>
    );
  }
  if (ask.closed) return <p className="ask-answer muted">Closed without an answer: {ask.closed}.</p>;
  return null;
}
