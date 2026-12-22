import { useState, type MutableRefObject, type ReactNode } from "react";
import { HAND_BACK, answerOf, pickedOf, sendLabel, toggled, type AskView } from "./askView";
import { Markdown } from "./ui/Markdown";
import "./ask-decision.css";

/** A question's kind in words: a permission or a task never passes for a plain question. */
export const ASK_KIND: Record<"choice" | "permission" | "task" | "none", string> = {
  choice: "Your choice",
  permission: "Permission",
  task: "Only you can do this",
  none: "Question",
};

/**
 * What a question says before its answers: the question, then a line each for what is at stake and
 * why it needs the person. Everything long is folded in `AskDetails`, under the answers.
 */
export function AskWhat(props: { view: AskView; repeats: number; onOpenIssue: (key: string) => void }) {
  const { view: v } = props;
  return (
    <div className="ask-what">
      <div className="ask-headline" role="heading" aria-level={2}>
        <Markdown src={v.question} onOpenIssue={props.onOpenIssue} />
      </div>
      {v.lead && <Markdown src={v.lead} onOpenIssue={props.onOpenIssue} />}
      {(v.stake || v.why) && (
        <dl className="ask-facts">
          {v.stake && <Fact name={v.kind === "permission" ? "A yes covers" : "At stake"}>{v.stake}</Fact>}
          {v.why && <Fact name="Why you">{v.why}</Fact>}
        </dl>
      )}
      {props.repeats > 0 && <p className="muted small">Asked {props.repeats + 1} times in the same words. Your answer goes to each.</p>}
    </div>
  );
}

const Fact = (props: { name: string; children: ReactNode }) => (
  <div>
    <dt>{props.name}</dt>
    <dd>{props.children}</dd>
  </div>
);

/** The long parts of a question, each folded until opened. */
export function AskDetails(props: { view: AskView; onOpenIssue?: (key: string) => void }) {
  return (
    <>
      {props.view.details.map((d) => (
        <details key={d.title} className="ask-more">
          <summary>{d.title}</summary>
          <Markdown src={d.text} onOpenIssue={props.onOpenIssue} />
        </details>
      ))}
    </>
  );
}

/** Answers being made, by ask, so looking at another decision and coming back keeps them. */
const drafts = new Map<number, { picked: string[]; words: string }>();
export const dropDraft = (id: number) => drafts.delete(id);

/**
 * The answers to a question and the one button that sends: a click picks, the button says what goes
 * back and sends it. A recommended choice is picked already, so taking it is one click; a permission
 * never is.
 */
export function AskAnswer(props: {
  askId: number;
  view: AskView;
  busy: boolean;
  /** The answer as the agent reads it, and as the card says it back. */
  onAnswer: (value: string, shown: string) => void;
  /** Where the Inbox looks for what 1 to 9 pick. */
  onKeys: MutableRefObject<{ option?: (i: number) => void }>;
}) {
  const { view: v } = props;
  const [draft, setDraft] = useState(() => drafts.get(props.askId) ?? { picked: v.picked, words: "" });
  const set = (next: typeof draft) => {
    setDraft(next);
    drafts.set(props.askId, next);
  };
  const picked = pickedOf(v, draft.picked);
  const answer = answerOf(v, picked, draft.words);
  const pick = (value: string) => set({ ...draft, picked: toggled(v, picked, value) });
  props.onKeys.current.option = (i) => {
    const choice = v.choices[i];
    if (!choice) return;
    pick(choice.value);
    // The key picks and Enter sends, so one key alone never answers.
    requestAnimationFrame(() => (document.querySelector<HTMLElement>(".ask-send:not(:disabled)") ?? document.querySelectorAll<HTMLElement>(".ask-choice")[i])?.focus());
  };
  return (
    <form
      className="ask-answers"
      onSubmit={(e) => {
        e.preventDefault();
        if (!answer || props.busy) return;
        const labels = v.choices.filter((c) => picked.includes(c.value)).map((c) => c.label);
        props.onAnswer(answer, [...labels, draft.words.trim()].filter(Boolean).join(", "));
      }}
    >
      {v.choices.length > 0 && (
        <div className="ask-choices" role="group" aria-label={v.multiple ? "Answers, pick one or more" : "Answers"}>
          {v.multiple && <p className="muted small">Pick any that apply.</p>}
          {v.choices.map((c, i) => (
            <button key={c.value} type="button" className={`ask-choice${v.multiple ? " many" : ""}`} aria-pressed={picked.includes(c.value)} disabled={props.busy} onClick={() => pick(c.value)} title={i < 9 ? `Pick (${i + 1})` : undefined}>
              <span className="ask-choice-mark" aria-hidden="true" />
              <span className="ask-choice-text">
                <span>
                  {c.label} {c.recommended && <span className="ask-recommended">Recommended</span>}
                </span>
                {c.effect && <span className="ask-effect">{c.effect}</span>}
              </span>
              {i < 9 && <kbd>{i + 1}</kbd>}
            </button>
          ))}
        </div>
      )}
      {v.recommendation && (
        <p className="ask-reason">
          <strong>The agent’s reasoning:</strong> {v.recommendation}
        </p>
      )}
      <div className="dd-words">
        <textarea
          rows={draft.words.length > 70 || draft.words.includes("\n") ? 3 : 1}
          value={draft.words}
          disabled={props.busy}
          onKeyDown={(e) => {
            // Enter sends, as the button says; Shift and Enter starts a line.
            if (e.key !== "Enter" || e.shiftKey || e.nativeEvent.isComposing) return;
            e.preventDefault();
            e.currentTarget.form?.requestSubmit();
          }}
          onChange={(e) => set({ ...draft, words: e.target.value })}
          aria-label={picked.length ? "Add a note" : "Your answer in words"}
          placeholder={picked.length ? "Add a note…" : v.choices.length ? "Or answer in your words…" : "Your answer…"}
        />
      </div>
      <div className="ask-sends">
        <button className="btn primary ask-send" disabled={props.busy || !answer}>
          {sendLabel(v, picked, draft.words)}
        </button>
        <button className="link small" type="button" disabled={props.busy} onClick={() => set({ picked: [], words: HAND_BACK })} title="Writes an answer that hands it back. You see it before you send it.">
          Not mine to decide
        </button>
      </div>
    </form>
  );
}
