//! A question for the person as a short decision (NIT-803): the question in one line, what is at
//! stake, why it needs them, the options with what each leads to, and the recommendation, with the
//! long evidence apart so the Inbox can fold it. A question asked in words only has no brief, and
//! the Inbox shows it as it was written: nothing here is ever guessed for it.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The longest question, in characters: one the person takes in at a glance.
pub const QUESTION_CHARS: usize = 300;
const LINE_CHARS: usize = 300;
const OPTION_CHARS: usize = 160;
const EVIDENCE_CHARS: usize = 8000;
/// The Inbox picks options with the keys 1 to 9.
const MAX_OPTIONS: usize = 9;

/// What the person is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AskKind {
    /// Between ways to go: scope, wording, what to build.
    Choice,
    /// To let an agent do something it may not do alone: spend, publish, delete, send.
    Permission,
    /// To do something only they can: sign in, sign, plug a device in.
    Task,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AskBrief {
    /// None when nobody said (triage hands a question on without knowing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<AskKind>,
    /// What depends on the answer; for a permission, exactly what a yes covers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stake: Option<String>,
    /// Why an agent cannot decide it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_you: Option<String>,
    /// What each option leads to, in the options' order; empty where the agent did not say.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<String>,
    /// The options the agent recommends, by their words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommended: Vec<String>,
    /// Why it recommends them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Several options can be picked together.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multiple: bool,
    /// The long part, in Markdown: folded until the person opens it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// A question as an agent asks it, read and checked.
#[derive(Debug, Clone, PartialEq)]
pub struct NewAsk {
    pub question: String,
    pub options: Vec<String>,
    pub brief: Option<AskBrief>,
}

impl NewAsk {
    /// Reads the `ask` tool's arguments: `question`, `options` (words, or objects with `label`,
    /// `effect` and `recommended`), `kind`, `stake`, `why_you`, `reason`, `multiple`, `evidence`.
    pub fn read(args: &Value) -> Result<NewAsk> {
        let question = text(args, "question")?.context("an ask needs a question")?;
        if question.contains('\n') || question.chars().count() > QUESTION_CHARS {
            bail!("the question is what the person reads first: put it in one line of up to {QUESTION_CHARS} characters, and the background in `evidence`, which the Inbox folds");
        }
        let (mut options, mut effects, mut recommended) = (Vec::<String>::new(), Vec::new(), Vec::new());
        let listed = match args.get("options") {
            None | Some(Value::Null) => &[][..],
            Some(Value::Array(a)) => a.as_slice(),
            Some(_) => bail!("options is a list"),
        };
        for o in listed {
            let (label, effect, pick) = match o {
                Value::String(s) => (s.trim().to_string(), None, false),
                Value::Object(_) => (
                    text(o, "label")?.context("an option needs a label")?,
                    line(o, "effect")?,
                    flag(o, "recommended")?,
                ),
                _ => bail!("an option is its words, or an object with label, effect and recommended"),
            };
            if label.is_empty() || label.contains('\n') || label.chars().count() > OPTION_CHARS {
                bail!("an option is one line of up to {OPTION_CHARS} characters; what it leads to goes in its `effect`");
            }
            if options.iter().any(|x| x.eq_ignore_ascii_case(&label)) {
                bail!("two options say \"{label}\"");
            }
            if pick {
                recommended.push(label.clone());
            }
            options.push(label);
            effects.push(effect.unwrap_or_default());
        }
        if options.len() > MAX_OPTIONS {
            bail!("give up to {MAX_OPTIONS} options");
        }
        if effects.iter().all(String::is_empty) {
            effects.clear();
        }
        let mut brief = AskBrief {
            kind: match text(args, "kind")?.as_deref() {
                None => None,
                Some("choice") => Some(AskKind::Choice),
                Some("permission") => Some(AskKind::Permission),
                Some("task") => Some(AskKind::Task),
                Some(other) => bail!("kind is choice, permission or task, not {other}"),
            },
            stake: line(args, "stake")?,
            why_you: line(args, "why_you")?,
            effects,
            recommended,
            reason: line(args, "reason")?,
            multiple: flag(args, "multiple")?,
            evidence: text(args, "evidence")?,
        };
        if brief == AskBrief::default() {
            return Ok(NewAsk { question, options, brief: None });
        }
        let kind = *brief.kind.get_or_insert(AskKind::Choice);
        if brief.why_you.is_none() {
            bail!("say in `why_you` why only the person can decide this; what an agent can find out goes to triage");
        }
        if brief.evidence.as_ref().is_some_and(|e| e.chars().count() > EVIDENCE_CHARS) {
            bail!("keep the evidence under {EVIDENCE_CHARS} characters and link the rest");
        }
        if brief.multiple && options.len() < 2 {
            bail!("several can be picked only from two or more options");
        }
        if brief.recommended.len() > 1 && !brief.multiple {
            bail!("recommend one option, or set `multiple` when they go together");
        }
        if brief.recommended.is_empty() != brief.reason.is_none() {
            bail!("a recommendation is an option marked `recommended` and the `reason` for it, both");
        }
        match kind {
            AskKind::Choice => {}
            AskKind::Permission if brief.stake.is_none() => bail!("say in `stake` exactly what a yes covers, and what cannot be undone"),
            AskKind::Permission if options.len() < 2 => bail!("a permission needs an option to refuse beside the one to allow"),
            AskKind::Permission => {}
            AskKind::Task if brief.multiple || !brief.recommended.is_empty() => bail!("a task is something to do: it has nothing to recommend or pick several of"),
            AskKind::Task => {}
        }
        Ok(NewAsk { question, options, brief: Some(brief) })
    }
}

fn text(v: &Value, name: &str) -> Result<Option<String>> {
    match v.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim().to_string()).filter(|s| !s.is_empty())),
        Some(_) => bail!("{name} is text"),
    }
}

/// A short line: the part of a decision that always shows.
fn line(v: &Value, name: &str) -> Result<Option<String>> {
    let t = text(v, name)?;
    if t.as_ref().is_some_and(|t| t.contains('\n') || t.chars().count() > LINE_CHARS) {
        bail!("keep `{name}` to one line of up to {LINE_CHARS} characters; longer background goes in `evidence`");
    }
    Ok(t)
}

fn flag(v: &Value, name: &str) -> Result<bool> {
    match v.get(name) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => bail!("{name} is true or false"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn refused(args: Value) -> String {
        NewAsk::read(&args).unwrap_err().to_string()
    }

    #[test]
    fn a_question_in_words_keeps_no_brief_and_guesses_nothing() {
        let a = NewAsk::read(&json!({ "question": " EUR or USD? ", "options": ["EUR", "USD (recommended)"] })).unwrap();
        assert_eq!(a, NewAsk { question: "EUR or USD?".into(), options: vec!["EUR".into(), "USD (recommended)".into()], brief: None });
    }

    #[test]
    fn a_decision_keeps_its_effects_and_recommendation_beside_its_options() {
        let a = NewAsk::read(&json!({
            "question": "Which currencies at launch?", "why_you": "It is a pricing promise.", "stake": "What the price page shows.",
            "options": [{ "label": "EUR", "recommended": true, "effect": "Ships today." }, "USD", { "label": "GBP", "recommended": true }],
            "multiple": true, "reason": "Most visitors pay in these.", "evidence": "## Visits\n- EUR 60%"
        }))
        .unwrap();
        let b = a.brief.unwrap();
        assert_eq!(a.options, ["EUR", "USD", "GBP"]);
        assert_eq!((b.kind, b.multiple), (Some(AskKind::Choice), true));
        assert_eq!(b.effects, ["Ships today.", "", ""]);
        assert_eq!(b.recommended, ["EUR", "GBP"]);
        // What is stored reads back as it was.
        assert_eq!(serde_json::from_str::<AskBrief>(&serde_json::to_string(&b).unwrap()).unwrap(), b);
    }

    #[test]
    fn a_long_question_is_sent_back_to_be_split_into_question_and_evidence() {
        assert!(refused(json!({ "question": "Ship it?\nHere is the history." })).contains("evidence"));
        assert!(refused(json!({ "question": "x".repeat(QUESTION_CHARS + 1) })).contains("evidence"));
    }

    #[test]
    fn a_permission_says_what_a_yes_covers_and_can_be_refused() {
        let ask = |stake: Value, options: Value| json!({ "question": "May I publish 1.2?", "kind": "permission", "why_you": "It is public.", "stake": stake, "options": options });
        assert!(refused(ask(Value::Null, json!(["Publish", "Hold"]))).contains("stake"));
        assert!(refused(ask(json!("Publishes 1.2 to everyone."), json!(["Publish"]))).contains("refuse"));
        assert!(NewAsk::read(&ask(json!("Publishes 1.2 to everyone."), json!(["Publish", "Hold"]))).is_ok());
    }

    #[test]
    fn a_recommendation_needs_its_reason_and_a_single_choice_takes_one() {
        let ask = |options: Value, reason: Value| json!({ "question": "Which?", "why_you": "Taste.", "options": options, "reason": reason });
        assert!(refused(ask(json!([{ "label": "A", "recommended": true }, "B"]), Value::Null)).contains("reason"));
        assert!(refused(ask(json!(["A", "B"]), json!("It is faster."))).contains("recommended"));
        assert!(refused(ask(json!([{ "label": "A", "recommended": true }, { "label": "B", "recommended": true }]), json!("Both."))).contains("multiple"));
        assert!(refused(ask(json!(["A", "a"]), Value::Null)).contains("two options"));
        assert!(refused(json!({ "question": "Which?", "stake": "All of it." })).contains("why_you"));
    }
}
