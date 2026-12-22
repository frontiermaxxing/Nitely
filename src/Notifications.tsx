// Notifications for decisions that wait on the person (the rules are in src/notify.ts, the sending
// in src/notifier.ts): batched, tried again when the OS refuses one, not in quiet hours or while the
// Inbox is in view, and the count on the taskbar. Where each delivery stands and the settings live
// in this machine's app storage.

import { useEffect, useState } from "react";
import { invoke } from "./backend";
import type { Decision } from "./decisions";
import { Notifier } from "./notifier";
import { DEFAULT_SETTINGS, NOTIFY_KINDS, parseLedger, type NotifySettings } from "./notify";
import type { IssueDetail } from "./types";
import { SettingsRow, Switch, TextField } from "./ui";

const SETTINGS_KEY = "nitely.notify.settings";
const LEDGER_KEY = "nitely.notify.ledger";
/** What versions before the ledger stored; read once, then removed. */
const SEEN_KEY = "nitely.notify.seen";
const SETTINGS_EVENT = "nitely:notify-settings";

function read<T>(key: string): T | null {
  try {
    const raw = localStorage.getItem(key);
    return raw ? (JSON.parse(raw) as T) : null;
  } catch {
    return null;
  }
}

function write(key: string, value: unknown): boolean {
  try {
    localStorage.setItem(key, JSON.stringify(value));
    return true;
  } catch {
    // Storage can be off (a private window); notifications then start fresh each run.
    return false;
  }
}

export function loadSettings(): NotifySettings {
  const s = read<Partial<NotifySettings>>(SETTINGS_KEY);
  return { kinds: { ...DEFAULT_SETTINGS.kinds, ...s?.kinds }, quiet: { ...DEFAULT_SETTINGS.quiet, ...s?.quiet } };
}

/** The settings, kept in step across every place that shows or uses them. */
export function useNotifySettings(): [NotifySettings, (s: NotifySettings) => void] {
  const [settings, setSettings] = useState(loadSettings);
  useEffect(() => {
    const on = () => setSettings(loadSettings());
    window.addEventListener(SETTINGS_EVENT, on);
    return () => window.removeEventListener(SETTINGS_EVENT, on);
  }, []);
  const save = (s: NotifySettings) => {
    write(SETTINGS_KEY, s);
    setSettings(s);
    window.dispatchEvent(new Event(SETTINGS_EVENT));
  };
  return [settings, save];
}

const newNotifier = () =>
  new Notifier({
    load: () => parseLedger(read(LEDGER_KEY), read(SEEN_KEY)),
    save: (ledger) => {
      if (write(LEDGER_KEY, ledger)) localStorage.removeItem(SEEN_KEY);
    },
    send: (message) => invoke("notify", message),
    now: () => Date.now() / 1000,
    after: (ms, fn) => {
      const id = window.setTimeout(fn, ms);
      return () => clearTimeout(id);
    },
  });

/**
 * Notifies about new decisions and keeps the taskbar count. `decisions` is null until the board
 * has loaded; `inboxInView` is true while the window has focus on the Inbox, which lists them all.
 */
export function useNotifications(decisions: Decision[] | null, details: Map<string, IssueDetail>, now: number, inboxInView: boolean, inboxProject: string | null = null) {
  const [settings] = useNotifySettings();
  const [notifier] = useState(newNotifier);
  // Every render, so a notification that goes out later says what is true then.
  useEffect(() => notifier.look(decisions && { decisions, details, settings, inboxInView, inboxProject }));

  const ids = decisions?.map((d) => d.id).join(" ") ?? null;
  const detailIds = [...details.keys()].join(" ");
  // At least once a minute, so a decision that keeps waiting stays seen and is never told again.
  const minute = Math.floor(now / 60);
  // Runs when the list, its details or the settings change, not on every render.
  useEffect(() => notifier.step(), [ids, detailIds, settings, inboxInView, inboxProject, minute]);
  useEffect(() => () => notifier.stop(), []);

  const count = decisions?.length ?? 0;
  useEffect(() => {
    if (decisions === null) return;
    const size = 32;
    invoke("set_badge", { count, rgba: count > 0 ? badgePixels(count, size) : null, size }).catch(() => {});
    // Only the count matters.
  }, [count, decisions === null]);
}

/** The taskbar overlay: the count in a filled attention circle, as RGBA for the backend. */
function badgePixels(count: number, size: number): number[] | null {
  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = size;
  const g = canvas.getContext("2d");
  if (!g) return null;
  const css = getComputedStyle(document.documentElement);
  g.fillStyle = css.getPropertyValue("--attention").trim() || "#d9902b";
  g.beginPath();
  g.arc(size / 2, size / 2, size / 2, 0, Math.PI * 2);
  g.fill();
  const text = count > 99 ? "99+" : String(count);
  g.fillStyle = css.getPropertyValue("--on-attention").trim() || "#1b1b1a";
  g.font = `700 ${text.length > 2 ? 12 : text.length > 1 ? 16 : 20}px sans-serif`;
  g.textAlign = "center";
  g.textBaseline = "middle";
  g.fillText(text, size / 2, size / 2 + 1);
  return Array.from(g.getImageData(0, 0, size, size).data);
}

/** Which decisions notify, and quiet hours: Settings' Notifications section. */
export function NotifySettingsPanel() {
  const [settings, save] = useNotifySettings();
  const quiet = (q: Partial<NotifySettings["quiet"]>) => save({ ...settings, quiet: { ...settings.quiet, ...q } });
  return (
    <>
      {NOTIFY_KINDS.map(({ kind, label }) => (
        <SettingsRow key={kind} label={label}>
          <Switch checked={settings.kinds[kind]} onChange={(on) => save({ ...settings, kinds: { ...settings.kinds, [kind]: on } })} aria-label={label} />
        </SettingsRow>
      ))}
      <SettingsRow label="Quiet hours" why="Nothing notifies in quiet hours; the Inbox and its count still update.">
        <span className="setting-inline">
          <Switch checked={settings.quiet.on} onChange={(on) => quiet({ on })} aria-label="Quiet hours" />
          <TextField className="setting-time" type="time" value={settings.quiet.from} disabled={!settings.quiet.on} onChange={(e) => quiet({ from: e.target.value })} aria-label="Quiet from" />
          <span className="setting-unit">to</span>
          <TextField className="setting-time" type="time" value={settings.quiet.to} disabled={!settings.quiet.on} onChange={(e) => quiet({ to: e.target.value })} aria-label="Quiet until" />
        </span>
      </SettingsRow>
    </>
  );
}
