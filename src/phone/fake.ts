// The browser preview's stand-in for the phone server (`/phone.html?fixtures`), so the phone's
// screens can be checked without a PC: pairing is confirmed a few seconds after it is asked, and a
// question, a review finding to accept and two approvals wait. Deciding takes them off the list until reload.
import { setFake } from "./api";
import { pairingCode } from "./keys";
import type { PhoneDecision } from "./Inbox";
import type { GoalReport } from "../types";

const NOW = () => Math.floor(Date.now() / 1000);
const track = (station: string, reached: Record<string, number>) => ({ station, reached, rounds: 0, stuck: null, asking: false, closed: null, backlog: false });

let decisions: PhoneDecision[] = [
  {
    kind: "ask",
    id: "ask-12",
    since: NOW() - 900,
    issue: { key: "SHOP-3", title: "Show prices in the visitor's currency", kind: "feature", priority: 3, state: "In Progress", track: track("working", { todo: NOW() - 9000, started: NOW() - 8000, working: NOW() - 7000 }) as never },
    ask: { id: 12, question: "Which currencies should the price page offer at launch? It decides the rounding in [DEMO-1](nitely://issue/DEMO-1) and the `currency` setting.", options: ["EUR and USD", "EUR, USD and GBP", "Every currency Stripe supports"], asked_by: "claude:c:/code/demo-worktrees/demo-3" },
  },
  {
    kind: "ask",
    id: "ask-13",
    since: NOW() - 700,
    issue: { key: "SHOP-3", title: "Show prices in the visitor's currency", kind: "feature", priority: 3, state: "In Progress", track: track("working", { todo: NOW() - 9000, started: NOW() - 8000, working: NOW() - 7000 }) as never },
    ask: {
      id: 13, question: "Which currencies should the price page offer first?", options: ["EUR", "USD", "GBP"], asked_by: "claude:c:/code/demo-worktrees/demo-3",
      brief: { kind: "choice", multiple: true, stake: "What visitors see from day one.", why_you: "It is a pricing promise.", effects: ["Most visitors.", "A quarter of them.", "Needs a second bank account."], recommended: ["EUR", "USD"], reason: "Both work with the account you have.", evidence: "Visits last month:\n- EUR 61%\n- USD 25%\n- GBP 6%" },
    },
  },
  {
    kind: "ask",
    id: "ask-15",
    since: NOW() - 650,
    issue: { key: "SHOP-3", title: "Show prices in the visitor's currency", kind: "feature", priority: 3, state: "In Progress", track: track("working", { todo: NOW() - 9000, started: NOW() - 8000, working: NOW() - 7000 }) as never },
    ask: {
      id: 15, question: "May I publish the new price page?", options: ["Publish it", "Hold it"], asked_by: "claude:c:/code/demo-worktrees/demo-3",
      brief: { kind: "permission", stake: "The page goes live for every visitor. Old links keep working.", why_you: "It is public.", recommended: ["Publish it"], reason: "Every check passed." },
    },
  },
  {
    kind: "ask",
    id: "ask-14",
    since: NOW() - 600,
    issue: { key: "DEMO-4", title: "Keep each shop's settings apart", kind: "bug", priority: 1, state: "Needs You", track: track("needs", { todo: NOW() - 30000, started: NOW() - 28000, working: NOW() - 27000, gate: NOW() - 3000, review: NOW() - 2000, needs: NOW() - 600 }) as never },
    ask: {
      id: 14,
      question: "You decided not to migrate old shop settings: there are no outside users yet. The reviewer keeps raising it; fixing it means copying settings between shops, which this change stops.",
      options: [],
      asked_by: "codex:c:/code/demo-worktrees/demo-4",
      finding: { priority: 1, text: "No migration for existing shops: src/settings.ts, load: a shop set up before this starts with empty settings" },
    },
    patch_id: "patch-demo-4",
  },
  {
    kind: "approve",
    id: "approve-DEMO-1",
    since: NOW() - 3600,
    issue: { key: "DEMO-1", title: "Round invoice totals to the cent", kind: "feature", priority: 1, state: "Needs You", track: track("needs", { todo: NOW() - 20000, started: NOW() - 18000, working: NOW() - 17000, gate: NOW() - 9000, review: NOW() - 8000, "needs": NOW() - 3600 }) as never },
    patch_id: "patch-demo-1",
    commit_sha: "a1b2c3d",
    solution: { title: "Calculate invoice totals in integer cents", summary: "Sum line items in cents and round tax once at the invoice boundary. This avoids fractional-cent drift across multiple items." },
    gate: { commit: "a1b2c3d", passed: true, results: [{ command: "cargo test billing", ok: true }] },
    pr_url: "https://github.com/example/acme/pull/1",
    reasons: ["billing and money: src/billing/invoice.rs"],
    review: { reviewer: "codex", verdict: "pass", note: "", findings: [{ priority: 3, text: "Rename `amt` to `amount` in invoice.rs" }] },
  },
  {
    kind: "approve",
    id: "approve-SHOP-2",
    since: NOW() - 1800,
    issue: { key: "SHOP-2", title: "Retry webhook deliveries with backoff", kind: "feature", priority: 2, state: "Needs You", track: track("needs", { todo: NOW() - 20000, started: NOW() - 18000, working: NOW() - 15000, gate: NOW() - 4000, "needs": NOW() - 1800 }) as never },
    patch_id: "patch-demo-2",
    reasons: ["the change touches the release process"],
    review: { reviewer: "", verdict: "disabled", note: "Review disabled for this project", findings: [] },
  },
];

export function installFake() {
  const theme = new URLSearchParams(location.search).get("theme");
  if (theme === "light" || theme === "dark") document.documentElement.dataset.theme = theme;
  let askedAt = 0;
  let notifying = false;
  setFake((method, path, body) => {
    if (method === "POST" && path === "/phone/api/pair") {
      askedAt = Date.now();
      const req = JSON.parse(body) as { secret: string; public_key: string };
      return { status: 200, body: { id: "preview0001", code: pairingCode(req.secret, req.public_key) } };
    }
    if (path === "/phone/api/pair/status") return { status: 200, body: { status: Date.now() - askedAt > 4000 ? "paired" : "waiting" } };
    if (path === "/phone/api/hello") return { status: 200, body: { name: "Preview phone", id: "preview0001" } };
    if (path === "/phone/api/push") {
      if (method === "POST") notifying = (JSON.parse(body) as { endpoint: string | null }).endpoint !== null;
      return { status: 200, body: { subscribed: notifying, key: "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8" } };
    }
    if (path === "/phone/api/report") return { status: 200, body: report() };
    if (path === "/phone/api/decisions") return { status: 200, body: { decisions, at_pc: 2 } };
    if (method === "POST" && ["/phone/api/approve", "/phone/api/sendback"].includes(path)) {
      const key = (JSON.parse(body) as { key: string }).key;
      decisions = decisions.filter((d) => d.issue?.key !== key);
      return { status: 200, body: { ok: true } };
    }
    if (method === "POST" && ["/phone/api/answer", "/phone/api/accept", "/phone/api/decline"].includes(path)) {
      const ask = (JSON.parse(body) as { ask: number }).ask;
      decisions = decisions.filter((d) => d.ask?.id !== ask);
      return { status: 200, body: { ok: true } };
    }
    return { status: 404, body: { error: "Not found." } };
  });
}

/** The last day by goal, as /phone/api/report answers. */
function report(): GoalReport & { error?: string } {
  const now = NOW();
  const goal = (id: number, title: string, done: number, total: number) => ({
    id, project: "DEMO", title, outcome: "", target_date: null, state: "active" as const, created_by: "human", created_at: now - 9 * 86400, updated_at: now - 86400,
    progress: { total, done, dropped: 0, open: total - done },
  });
  return {
    since: now - 86400,
    now,
    goals: [
      {
        goal: goal(1, "Invoices people can trust", 5, 9),
        landed: [{ key: "DEMO-6", title: "Show tax per line", ts: now - 30000 }, { key: "DEMO-7", title: "Store totals in cents", ts: now - 9000 }],
        risks: [{ key: "DEMO-1", title: "Round invoice totals to the cent", why: "waits on you" }, { key: "DEMO-9", title: "Credit notes", why: "stuck: the gate failed twice" }],
        finish: { at: now + 4 * 86400, per_day: 1 },
      },
      { goal: goal(2, "Shops in every currency", 1, 6), landed: [], risks: [{ key: "SHOP-3", title: "Show prices in the visitor's currency", why: "asked you something" }], finish: null },
    ],
    other_landed: [{ key: "DEMO-11", title: "Fix a typo on the receipt", ts: now - 4000 }],
    triaged: [{ ts: now - 5000, issue_key: "DEMO-7", question: "Is DEMO-6 done?", answer: "Yes, it landed this morning." }],
    needed: [
      { ts: now - 3600, kind: "approval", issue_key: "DEMO-1", summary: "billing and money: src/billing/invoice.rs", open: true },
      { ts: now - 2000, kind: "asked", issue_key: "DEMO-2", summary: "Keep the old receipt layout?", open: false },
      { ts: now - 900, kind: "asked", issue_key: "SHOP-3", summary: "Which currencies should the price page offer at launch?", open: true },
    ],
  };
}
