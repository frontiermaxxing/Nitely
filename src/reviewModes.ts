/** The four Development modes, and Tracking: a project whose changes nothing checks (NIT-739). */
export type ReviewMode = "fast" | "careful" | "release" | "custom" | "tracking";
export interface BackstopOptions { enabled: boolean; landings: number; delay_seconds: number }
export interface PeriodicOptions {
  enabled: boolean;
  every_landings: number;
  max_delay_seconds: number;
  reviewer: string;
  findings_strategy: string;
}
export interface ModeOptions {
  test_depth: "off" | "basic" | "risk" | "full" | null;
  pre_review: "off" | "individual" | "batched" | null;
  land_batch: boolean | null;
  shared_lanes: boolean | null;
  full_backstop: BackstopOptions | null;
  audit_percent: number | null;
  periodic: PeriodicOptions | null;
  goal_branches: boolean | null;
  item_review: "off" | "advisory" | "blocking" | null;
  checkpoint: CheckpointOptions | null;
  /** Whether an agent's goal plan starts by itself (NIT-550): approve each, the ones the person asked for, or all. */
  goal_plans: "approve" | "asked" | "all" | null;
  /** What review rounds that stop converging come to (NIT-568): the agent splits the change, or each open finding is put to you. Neither pauses the agent. */
  stalled_reviews: "fix" | "ask" | null;
  /** How many review rounds in a row may ask for changes before they stall (NIT-751); presets use 5. */
  review_rounds: number | null;
}
/** The review rounds a preset allows before they stall, and the range Custom may choose from. */
export const REVIEW_ROUNDS = 5;
export const REVIEW_ROUNDS_RANGE = [2, 20] as const;
/** When a goal branch lands into main: a coherent slice, else after `items` item lands, else daily. */
export interface CheckpointOptions { items: number; daily: boolean }
export interface ModePreset { mode: ReviewMode; options: ModeOptions }
export interface ProjectReviewMode {
  project: string;
  mode: ReviewMode;
  revision: number;
  overrides: ModeOptions;
  presets: ModePreset[];
  explicit: boolean;
  /** The retired mode (yolo, fast, balanced, thorough) the migration moved this project from. */
  migrated_from: string | null;
  migration_changes: string[];
}
export const INHERITED_OPTIONS: ModeOptions = { test_depth: null, pre_review: null, land_batch: null, shared_lanes: null, full_backstop: null, audit_percent: null, periodic: null, goal_branches: null, item_review: null, checkpoint: null, goal_plans: null, stalled_reviews: null, review_rounds: null };
export interface ModeDraft { mode: ReviewMode; overrides: ModeOptions }
export const MODE_LABEL: Record<ReviewMode, string> = { fast: "Fast", careful: "Careful", release: "Release", custom: "Custom", tracking: "Tracking" };
/** The Development modes, in the order Settings offers them. */
export const DEVELOPMENT_MODES: ReviewMode[] = ["fast", "careful", "release", "custom"];
export const MODE_DESCRIPTION: Record<ReviewMode, string> = {
  fast: "Quick checks before landing. Goals land through a goal branch, with one full run and one review per checkpoint.",
  careful: "Quick checks, and every change is reviewed. Goal items are reviewed without blocking.",
  release: "The full suite and a blocking review for every change, landing alone on main.",
  custom: "Choose every setting. Only Custom can turn a safety net off.",
  tracking: "Nitely is the board and nothing more: no worktrees, tests, review or pull requests of its own. Agents make and land changes the way your project says.",
};
/** Development checks changes before and after they land; Tracking only coordinates the agents. */
export type ProjectKind = "development" | "tracking";
export const kindOf = (mode: ReviewMode): ProjectKind => (mode === "tracking" ? "tracking" : "development");
/** The mode a switch of kind lands on: Tracking, or back to the Development mode last chosen (Fast if none). */
export function modeForKind(kind: ProjectKind, lastDevelopment: ReviewMode | null): ReviewMode {
  if (kind === "tracking") return "tracking";
  return lastDevelopment && lastDevelopment !== "tracking" ? lastDevelopment : "fast";
}
/** What the retired modes were called, for the migration notice. */
export const RETIRED_LABEL: Record<string, string> = { yolo: "YOLO", fast: "Fast", balanced: "Balanced", thorough: "Thorough" };
export function optionsFor(mode: ReviewMode, presets: ModePreset[], custom: ModeOptions): ModeOptions {
  if (mode === "custom") return structuredClone(custom);
  const preset = presets.find((p) => p.mode === mode);
  if (!preset) throw new Error(`The ${MODE_LABEL[mode]} preset is unavailable. Reload project settings.`);
  return structuredClone(preset.options);
}
export function editMode(draft: ModeDraft, edit: Partial<ModeOptions>): ModeDraft {
  return { mode: "custom", overrides: { ...structuredClone(draft.overrides), ...structuredClone(edit) } };
}
export function modeSave(draft: ModeDraft): ModeDraft {
  // Preset policy belongs to the backend; only Custom submits overrides.
  return { mode: draft.mode, overrides: structuredClone(draft.mode === "custom" ? draft.overrides : INHERITED_OPTIONS) };
}
export function modeValidation(options: ModeOptions): string | null {
  const positive = (n: number) => Number.isSafeInteger(n) && n > 0;
  const p = options.periodic;
  if (p && (!positive(p.every_landings) || p.every_landings > 1000 || !Number.isSafeInteger(p.max_delay_seconds) || p.max_delay_seconds < 0 || p.max_delay_seconds > 604800))
    return "Periodic review needs at least one merge, up to 1,000. Its time limit must be between zero (no time limit) and 10,080 minutes.";
  const b = options.full_backstop;
  if (b && (!positive(b.landings) || b.landings > 1000 || !positive(b.delay_seconds) || b.delay_seconds > 86400))
    return "Full-suite checks need 1–1,000 merges and a time interval greater than zero, up to 1,440 minutes.";
  const c = options.checkpoint;
  if (c && (!positive(c.items) || c.items > 100))
    return "A checkpoint needs between 1 and 100 items.";
  if (options.audit_percent !== null && (!Number.isSafeInteger(options.audit_percent) || (options.audit_percent !== 0 && (options.audit_percent < 10 || options.audit_percent > 100))))
    return "Audit sampling must be off (0%) or between 10% and 100%.";
  const r = options.review_rounds;
  if (r !== null && (!Number.isSafeInteger(r) || r < REVIEW_ROUNDS_RANGE[0] || r > REVIEW_ROUNDS_RANGE[1]))
    return `Review rounds before they stall must be between ${REVIEW_ROUNDS_RANGE[0]} and ${REVIEW_ROUNDS_RANGE[1]}.`;
  return null;
}
export interface PeriodicFinding { priority: number; text: string; issue_key: string | null; action: string }
export interface PeriodicJob {
  id: number; base: string; head: string; state: string; attempt: number;
  created_at: number; completed_at: number | null; reviewer: string | null;
  error: string | null; findings: PeriodicFinding[];
}
export interface PeriodicStatus {
  repo: string; project: string; cursor: string | null; baseline: string;
  observed_head: string; pending_landings: number; pending_since: number | null;
  last_success_at: number | null; error: string | null; jobs: PeriodicJob[];
}
export interface EffectiveRepository { repo: string; options: ModeOptions; warnings: string[]; backstop_off: boolean; flags_wait?: string; tracking?: boolean }
