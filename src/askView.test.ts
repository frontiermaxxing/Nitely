// Runs with `npm test` (scripts/test.mjs: tsc, then node:test).

import { test } from "node:test";
import assert from "node:assert/strict";
import { answerOf, answeredWith, askView, bringBack, foldRepeats, isLater, laterLast, pickedOf, putOff, sendLabel, toggled } from "./askView.ts";
import type { AskBrief } from "./types.ts";

const words = (question: string, options: string[] = []) => askView({ question, options });
const brief = (b: Partial<AskBrief>, options = ["EUR", "USD", "GBP"]) => askView({ question: "Which currencies?", options, brief: { kind: "choice", why_you: "Pricing.", ...b } });

test("a short question in words shows as it is, with nothing added", () => {
  const v = words("Keep the old export?", ["Yes", "No"]);
  assert.deepEqual([v.question, v.lead, v.recommendation, v.kind, v.picked, v.details], ["Keep the old export?", null, null, null, [], []]);
  assert.ok(v.choices.every((c) => !c.recommended), "the first option is not a recommendation");
});

test("a long question in words leads with what it asks and keeps all of its text one click away", () => {
  const text =
    "The new builder saves edits as a draft. Publishing an event publishes the draft with it. Two other ways an event goes public do not: the old editor's switch, and the scheduled job when someone edits the page after scheduling. Today the newer edits stay a draft. Should those two also publish the draft?";
  const v = words(text);
  assert.equal(v.question, "Should those two also publish the draft?");
  assert.match(v.lead!, /^The new builder saves edits as a draft\./);
  assert.ok(v.lead!.length <= 240);
  assert.deepEqual(v.details, [{ title: "The full question", text }]);
});

test("every question of a multi-part one shows, and a list stays in the full text", () => {
  const v = words("The repo has no remote, so submit has nowhere to push.\nWill you add a private remote? And should main stay the integration branch?\n- option one of the list\n(1) another item?");
  assert.equal(v.question, "Will you add a private remote? And should main stay the integration branch?");
  assert.equal(v.lead, "The repo has no remote, so submit has nowhere to push.");
  assert.match(v.details[0].text, /option one of the list/);
});

test("a question that asks for leave to act keeps every sentence of what it covers in view", () => {
  const rest = "I would drop the old table with its rows, delete the rows that carry an account and deploy the service without its routes. The deploy carries only this change. Until it runs, older versions still send an account and a time for each task. The deleted rows cannot be brought back except from a backup.";
  const v = words(`Can I remove the old tracking now? ${rest}`, ["Yes, remove it", "Not yet"]);
  assert.equal(v.question, "Can I remove the old tracking now?");
  assert.equal(v.lead, rest);
  assert.deepEqual([v.kind, v.picked], [null, []], "it is not labelled a permission, and nothing starts picked");
});

test("a recommendation in words is marked only where the words name one option", () => {
  const marked = words("Which way?", ["Leave it (recommended)", "Change it (not recommended)"]);
  assert.deepEqual(marked.choices.map((c) => [c.label, c.recommended]), [["Leave it", true], ["Change it (not recommended)", false]]);
  assert.equal(marked.choices[0].value, "Leave it (recommended)", "the answer keeps the agent's own words");
  assert.deepEqual(marked.picked, [], "it could be a permission, so nothing starts picked");

  const pad = "Recording a payment is refused, so that work can never happen unattended. ".repeat(3);
  const named = words(`${pad}Which change do you want? Recommendation: A plus B.`, ["A plus B: release the act once", "A only: keep the rest", "Leave it"]);
  assert.deepEqual(named.choices.map((c) => c.recommended), [true, false, false]);
  assert.equal(named.recommendation, "Recommendation: A plus B.");

  // Named by no option, or by two: the sentence shows, and no option claims it.
  const loose = words(`${pad}May I upload it? I recommend uploading version 1.2 so you can review it.`, ["Upload", "Keep it local"]);
  assert.equal(loose.recommendation, "I recommend uploading version 1.2 so you can review it.");
  assert.ok(loose.choices.every((c) => !c.recommended));
  assert.ok(words("Which? Recommendation: A.", ["A now", "A later"]).choices.every((c) => !c.recommended));
  assert.equal(words(`${pad}Which way? I do not recommend waiting.`).recommendation, null);
});

test("what triage found is told apart from the question it handed on", () => {
  const v = words("Is the change ready?\n\nTriage looked first (a release decision): It is. Is anything left? No.");
  assert.equal(v.question, "Is the change ready?");
  assert.deepEqual(v.details, [{ title: "What triage found", text: "It is. Is anything left? No.\n\nWhy it came to you: a release decision" }]);
});

test("a choice starts on its recommendation, and a permission never does", () => {
  const said = { recommended: ["USD"], reason: "Most pay in it.", effects: ["", "Ships today.", ""] };
  const choice = brief(said);
  assert.deepEqual(choice.picked, ["USD"]);
  assert.equal(choice.choices[1].effect, "Ships today.");
  assert.equal(choice.choices[0].effect, null);
  const permission = brief({ ...said, kind: "permission", stake: "Charges the card." });
  assert.deepEqual(permission.picked, []);
  assert.equal(permission.choices[1].recommended, true);
  assert.equal(sendLabel(permission, [], ""), "Pick an answer");
  assert.equal(sendLabel(permission, ["USD"], ""), "Confirm: USD");
});

test("one option goes back in its exact words; several go back as a list, with a note after them", () => {
  const one = brief({});
  assert.deepEqual(toggled(one, ["EUR"], "USD"), ["USD"], "one at a time");
  assert.equal(answerOf(one, ["USD"], ""), "USD");
  assert.equal(answerOf(one, [], "  Neither, ask in May. "), "Neither, ask in May.");
  assert.equal(answerOf(one, [], " "), null);

  const many = brief({ multiple: true });
  const picked = toggled(many, toggled(many, [], "GBP"), "EUR");
  assert.deepEqual(picked, ["EUR", "GBP"], "in the options' order");
  assert.deepEqual(toggled(many, picked, "EUR"), ["GBP"]);
  const answer = answerOf(many, picked, "GBP from May");
  assert.equal(answer, "- EUR\n- GBP\nNote: GBP from May");
  assert.deepEqual(answeredWith(["EUR", "USD", "GBP"], answer), picked);
  assert.deepEqual(answeredWith(["EUR", "USD"], "USD\nNote: EUR"), ["USD"]);
});

test("a decision that changed drops the picks it no longer offers", () => {
  const now = brief({ multiple: true }, ["EUR", "CHF"]);
  assert.deepEqual(pickedOf(now, ["EUR", "GBP"]), ["EUR"]);
  assert.equal(answerOf(now, ["GBP"], ""), null);
});

test("a task asks only whether it is done", () => {
  const v = askView({ question: "Plug the phone in.", options: [], brief: { kind: "task", why_you: "It is on your desk." } });
  assert.deepEqual(v.choices.map((c) => c.value), ["Done"]);
  assert.deepEqual(v.picked, []);
});

test("the same question asked again is one decision; a different scope never is", () => {
  const ask = (id: number, question: string, more: object = {}) => ({ id, issue_key: "APP-1" as string | null, question, options: ["Yes", "No"], ...more });
  const permission: AskBrief = { kind: "permission", why_you: "It is public.", stake: "Publishes 1.2." };
  const folded = foldRepeats([
    ask(4, "Publish  the notes?"),
    ask(1, "Publish the notes?"),
    ask(2, "Publish the notes and the images?"),
    ask(3, "Publish the notes?", { issue_key: "APP-2" }),
    ask(5, "Publish the notes?", { options: ["Yes, everywhere", "No"] }),
    ask(6, "Publish the notes?", { issue_key: null }),
    ask(7, "Publish the notes?", { issue_key: null }),
    ask(8, "Publish 1.2?", { brief: permission }),
    ask(9, "Publish 1.2?", { brief: permission }),
  ]);
  assert.deepEqual(folded.map((f) => [f.ask.id, f.repeats]), [[1, [4]], [2, []], [3, []], [5, []], [6, []], [7, []], [8, []], [9, []]]);
});

test("later goes last, stays in the list, and comes back by itself", () => {
  const items = ["a", "b", "c"].map((id) => ({ id }));
  const later = putOff({}, "a", 1000);
  assert.deepEqual(laterLast(items, later, 1001).map((d) => d.id), ["b", "c", "a"]);
  assert.equal(isLater(later, "a", 1000 + 24 * 3600), false);
  assert.deepEqual(laterLast(items, bringBack(later, "a"), 1001), items);
});
