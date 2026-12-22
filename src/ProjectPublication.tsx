import { useEffect, useRef, useState } from "react";
import { invoke, isLive } from "./backend";
import { Button, RadioCards, SettingsRow, SettingsSection } from "./ui";

/** Whether a project's landed changes leave this computer, and where each repo's go (publication.rs). */
export interface ProjectPublication {
  project: string;
  local_only: boolean;
  revision: number;
  destinations: { repo: string; branch: string; pushes: boolean; says: string }[];
}

type Where = "origin" | "local";
const whereOf = (p: ProjectPublication): Where => (p.local_only ? "local" : "origin");

/** "Where changes go": pushed to origin once they land, or kept on this computer (NIT-806). */
export function ProjectPublicationSettings({ project, version, onChanged }: { project: string; version: number; onChanged: () => void }) {
  const [value, setValue] = useState<ProjectPublication | null>(null);
  const [draft, setDraft] = useState<Where | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const current = useRef(project);
  current.current = project;

  useEffect(() => {
    let live = true;
    invoke<ProjectPublication>("project_publication", { project })
      .then((v) => { if (live) { setValue(v); setError(null); } })
      .catch((e) => { if (live) { setValue(null); setError(String(e)); } });
    return () => { live = false; };
  }, [project, version]);
  const saved = value?.project === project ? value : null;
  // A choice not saved yet goes when the project or the saved setting changes under it.
  useEffect(() => setDraft(null), [project, saved?.revision]);

  const shown = draft ?? (saved ? whereOf(saved) : null);
  const changed = saved !== null && shown !== whereOf(saved);
  const save = async () => {
    if (!saved || !shown || busy) return;
    setBusy(true);
    setError(null);
    try {
      const next = await invoke<ProjectPublication>("set_project_publication", { project, localOnly: shown === "local", expectedRevision: saved.revision });
      if (current.current === project) setValue(next);
      onChanged();
    } catch (e) {
      if (current.current === project) setError(`Not saved: ${String(e)}`);
    }
    setBusy(false);
  };

  return (
    <SettingsSection title="Where changes go" description="What happens to a change once it lands. Checks, reviews and your approvals are the same either way.">
      <RadioCards<Where>
        aria-label="Where changes go"
        options={[
          { value: "origin", label: "Push to origin", why: "Each land updates the branch on this computer, then pushes it. Submitted changes get a pull request.", isDefault: true },
          { value: "local", label: "Keep on this computer", why: "Changes land here and nothing is pushed: no branches, no pull requests, and no suites in CI or on another machine. Works offline." },
        ]}
        value={shown}
        disabled={!saved || busy || isLive}
        onChange={setDraft}
      />
      {saved?.destinations.map((d) => (
        <SettingsRow key={d.repo} label={d.repo}><span className="setting-value">{d.says}</span></SettingsRow>
      ))}
      {changed && saved.local_only && <p className="setting-note">The next land then pushes everything that landed here meanwhile.</p>}
      {changed && !saved.local_only && <p className="setting-note">What is already on origin stays there. Changes in progress stay here from now on.</p>}
      {error && <p className="error setting-feedback" role="alert">{error}</p>}
      {changed && (
        <div className="setting-actions">
          <Button variant="primary" disabled={busy} onClick={() => void save()}>Save</Button>
          <Button disabled={busy} onClick={() => setDraft(null)}>Cancel</Button>
        </div>
      )}
    </SettingsSection>
  );
}
