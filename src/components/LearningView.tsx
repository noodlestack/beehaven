import { useEffect, useState } from "react";
import { api } from "../lib/ipc";
import { useAppStore } from "../store/useAppStore";
import type {
  CuratorReport,
  PlaybookRecord,
  RepoMemoryFiles,
  TrajectoryRecord,
} from "../types/models";

export function LearningView() {
  const activeRepoId = useAppStore((s) => s.activeRepoId);
  const showToast = useAppStore((s) => s.showToast);
  const setError = useAppStore((s) => s.setError);

  const [query, setQuery] = useState("");
  const [trajectories, setTrajectories] = useState<TrajectoryRecord[]>([]);
  const [playbooks, setPlaybooks] = useState<PlaybookRecord[]>([]);
  const [includeArchived, setIncludeArchived] = useState(false);
  const [selectedSlug, setSelectedSlug] = useState<string | null>(null);
  const [selectedBody, setSelectedBody] = useState<string>("");
  const [memory, setMemory] = useState<RepoMemoryFiles | null>(null);
  const [memoryDraft, setMemoryDraft] = useState("");
  const [userDraft, setUserDraft] = useState("");
  const [curatorReport, setCuratorReport] = useState<CuratorReport | null>(null);

  const [distillOpen, setDistillOpen] = useState(false);
  const [newTitle, setNewTitle] = useState("");
  const [newSummary, setNewSummary] = useState("");
  const [newPatterns, setNewPatterns] = useState("src/*");
  const [newSteps, setNewSteps] = useState("");
  const [busy, setBusy] = useState(false);

  const loadAll = async (repoId: string, q: string, archived: boolean) => {
    try {
      const [traj, pbs, mem] = await Promise.all([
        api.trajectoriesSearch(repoId, q, 25),
        api.playbooksList(repoId, archived),
        api.memoryGet(repoId),
      ]);
      setTrajectories(traj);
      setPlaybooks(pbs);
      setMemory(mem);
      setMemoryDraft(mem.memory_md);
      setUserDraft(mem.user_md);
    } catch (err) {
      setError(err);
    }
  };

  useEffect(() => {
    if (!activeRepoId) return;
    void loadAll(activeRepoId, "", includeArchived);
  }, [activeRepoId, includeArchived]);

  if (!activeRepoId) {
    return (
      <div className="p-6 text-sm" style={{ color: "var(--bh-muted)" }}>
        Open a repository first to use Beehaven&apos;s Hermes-style self-improving memory and playbooks.
      </div>
    );
  }

  const handleSearch = async (e: React.FormEvent) => {
    e.preventDefault();
    try {
      const hits = await api.trajectoriesSearch(activeRepoId, query, 25);
      setTrajectories(hits);
    } catch (err) {
      setError(err);
    }
  };

  const handleSaveMemory = async () => {
    setBusy(true);
    try {
      const saved = await api.memorySave(activeRepoId, memoryDraft, userDraft);
      setMemory(saved);
      showToast("✔ Saved .beehaven/MEMORY.md and USER.md");
    } catch (err) {
      setError(err);
    } finally {
      setBusy(false);
    }
  };

  const handleOpenPlaybook = async (slug: string) => {
    setSelectedSlug(slug);
    try {
      const body = await api.playbookRead(activeRepoId, slug);
      setSelectedBody(body);
    } catch (err) {
      setError(err);
    }
  };

  const handleDistill = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newTitle.trim() || !newSteps.trim()) return;
    setBusy(true);
    try {
      const patterns = newPatterns
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      const created = await api.playbookDistill(
        activeRepoId,
        newTitle.trim(),
        newSummary.trim() || newTitle.trim(),
        patterns,
        newSteps.trim()
      );
      setDistillOpen(false);
      setNewTitle("");
      setNewSummary("");
      setNewSteps("");
      await loadAll(activeRepoId, query, includeArchived);
      showToast(`✔ Distilled SKILL.md playbook "${created.title}"`);
    } catch (err) {
      setError(err);
    } finally {
      setBusy(false);
    }
  };

  const handleCurate = async () => {
    setBusy(true);
    try {
      const report = await api.curatorRun(activeRepoId, 1);
      setCuratorReport(report);
      await loadAll(activeRepoId, query, includeArchived);
      showToast(`✔ ${report.summary}`);
    } catch (err) {
      setError(err);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="flex h-full flex-col gap-4 overflow-y-auto p-5">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h1 className="m-0 text-lg font-semibold">
            Self-Improving Integration Memory &amp; Playbooks
          </h1>
          <p className="m-0 mt-1 text-xs" style={{ color: "var(--bh-muted)" }}>
            Hermes-style closed learning loop: SQLite FTS5 trajectory recall, bounded{" "}
            <code className="bh-mono">.beehaven/MEMORY.md</code> &amp;{" "}
            <code className="bh-mono">USER.md</code>, progressive-disclosure{" "}
            <code className="bh-mono">SKILL.md</code> playbooks, and automatic Curator archiving.
          </p>
        </div>
        <div className="flex flex-wrap gap-2">
          <button
            type="button"
            className="bh-btn bh-btn-primary"
            onClick={() => setDistillOpen((v) => !v)}
          >
            + Distill Playbook
          </button>
          <button
            type="button"
            className="bh-btn"
            disabled={busy}
            onClick={() => void handleCurate()}
          >
            ✦ Run Curator
          </button>
        </div>
      </div>

      {curatorReport && (
        <div
          role="status"
          style={{
            backgroundColor: "var(--bh-surface-elevated)",
            borderColor: "var(--bh-info)",
            borderRadius: "var(--bh-radius-control)",
          }}
          className="border p-3 text-xs"
        >
          <strong>✦ Curator Summary:</strong> {curatorReport.summary}
        </div>
      )}

      {distillOpen && (
        <form
          onSubmit={(e) => void handleDistill(e)}
          style={{
            backgroundColor: "var(--bh-surface)",
            borderColor: "var(--bh-accent)",
            borderRadius: "var(--bh-radius-panel)",
          }}
          className="flex flex-col gap-3 border p-4 text-xs"
        >
          <div className="font-semibold">
            Distill or Patch a Reusable <code className="bh-mono">SKILL.md</code> Playbook
          </div>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <label className="flex flex-col gap-1">
              <span>Playbook Title</span>
              <input
                required
                type="text"
                className="bh-input"
                placeholder="e.g. Pricing Contract Verification"
                value={newTitle}
                onChange={(e) => setNewTitle(e.target.value)}
              />
            </label>
            <label className="flex flex-col gap-1">
              <span>File Patterns (comma-separated)</span>
              <input
                type="text"
                className="bh-input bh-mono"
                value={newPatterns}
                onChange={(e) => setNewPatterns(e.target.value)}
              />
            </label>
          </div>
          <label className="flex flex-col gap-1">
            <span>One-line Summary (used for progressive disclosure)</span>
            <input
              type="text"
              className="bh-input"
              placeholder="Guard shared pricing calculations against semantic merge conflicts"
              value={newSummary}
              onChange={(e) => setNewSummary(e.target.value)}
            />
          </label>
          <label className="flex flex-col gap-1">
            <span>Verified Procedure (Markdown)</span>
            <textarea
              required
              rows={3}
              className="bh-input bh-mono"
              placeholder="1. Run `beehaven-cli verify` before merging concurrent edits to pricing.rs."
              value={newSteps}
              onChange={(e) => setNewSteps(e.target.value)}
            />
          </label>
          <div className="flex justify-end gap-2">
            <button
              type="button"
              className="bh-btn"
              onClick={() => setDistillOpen(false)}
            >
              Cancel
            </button>
            <button type="submit" disabled={busy} className="bh-btn bh-btn-primary">
              Save SKILL.md
            </button>
          </div>
        </form>
      )}

      <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
        {/* Left: FTS5 Trajectory Recall */}
        <section
          style={{
            backgroundColor: "var(--bh-surface)",
            borderColor: "var(--bh-border)",
            borderRadius: "var(--bh-radius-panel)",
          }}
          className="flex flex-col gap-3 border p-4"
        >
          <div className="flex items-center justify-between gap-2">
            <h2 className="m-0 text-sm font-semibold">
              FTS5 Trajectory Recall ({trajectories.length})
            </h2>
          </div>
          <form onSubmit={(e) => void handleSearch(e)} className="flex gap-2">
            <input
              type="text"
              aria-label="Search past integration trajectories"
              className="bh-input text-xs"
              placeholder="Search past semantic conflicts, tamper alerts, or files…"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
            <button type="submit" className="bh-btn shrink-0 text-xs">
              Recall
            </button>
          </form>

          {trajectories.length === 0 ? (
            <div className="text-xs" style={{ color: "var(--bh-muted)" }}>
              No matching trajectories yet. Run Speculative Semantic Verification on the Conflicts screen to populate automatic incident memory.
            </div>
          ) : (
            <div className="flex max-h-72 flex-col gap-2 overflow-y-auto">
              {trajectories.map((t) => (
                <div
                  key={t.id}
                  style={{
                    backgroundColor: "var(--bh-surface-elevated)",
                    borderColor: "var(--bh-border)",
                    borderRadius: "var(--bh-radius-control)",
                  }}
                  className="border p-2.5 text-xs"
                >
                  <div className="flex items-center justify-between gap-2">
                    <strong className="truncate">{t.title}</strong>
                    <span
                      style={{
                        color:
                          t.kind === "SemanticConflict" || t.kind === "TamperAlert"
                            ? "var(--bh-attention)"
                            : "var(--bh-info)",
                      }}
                      className="shrink-0 font-semibold"
                    >
                      ◆ {t.kind}
                    </span>
                  </div>
                  <p className="m-0 mt-1" style={{ color: "var(--bh-muted)" }}>
                    {t.summary}
                  </p>
                  {t.resolution && (
                    <div className="mt-1" style={{ color: "var(--bh-success)" }}>
                      ✓ Lesson: {t.resolution}
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}
        </section>

        {/* Right: Progressive-Disclosure Playbooks */}
        <section
          style={{
            backgroundColor: "var(--bh-surface)",
            borderColor: "var(--bh-border)",
            borderRadius: "var(--bh-radius-panel)",
          }}
          className="flex flex-col gap-3 border p-4"
        >
          <div className="flex items-center justify-between gap-2">
            <h2 className="m-0 text-sm font-semibold">
              SKILL.md Playbooks ({playbooks.length})
            </h2>
            <label className="flex items-center gap-1.5 text-xs" style={{ color: "var(--bh-muted)" }}>
              <input
                type="checkbox"
                checked={includeArchived}
                onChange={(e) => setIncludeArchived(e.target.checked)}
              />
              Show archived
            </label>
          </div>

          {playbooks.length === 0 ? (
            <div className="text-xs" style={{ color: "var(--bh-muted)" }}>
              No playbooks distilled yet. Click <strong>+ Distill Playbook</strong> or run Speculative Verification to auto-create reusable <code className="bh-mono">SKILL.md</code> recipes.
            </div>
          ) : (
            <div className="flex max-h-56 flex-col gap-2 overflow-y-auto">
              {playbooks.map((pb) => {
                const badgeColor =
                  pb.status === "Active"
                    ? "var(--bh-success)"
                    : pb.status === "Stale"
                    ? "var(--bh-attention)"
                    : "var(--bh-muted)";
                const badgeShape =
                  pb.status === "Active" ? "●" : pb.status === "Stale" ? "▲" : "■";
                return (
                  <button
                    key={pb.slug}
                    type="button"
                    onClick={() => void handleOpenPlaybook(pb.slug)}
                    style={{
                      backgroundColor: "var(--bh-surface-elevated)",
                      borderColor:
                        selectedSlug === pb.slug
                          ? "var(--bh-accent)"
                          : "var(--bh-border)",
                      borderRadius: "var(--bh-radius-control)",
                    }}
                    className="flex flex-col gap-1 border p-2.5 text-left text-xs cursor-pointer"
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="font-semibold" style={{ color: "var(--bh-text)" }}>
                        {pb.title}
                      </span>
                      <span style={{ color: badgeColor }} className="shrink-0 font-semibold">
                        {badgeShape} {pb.status} · {pb.hits} hits
                      </span>
                    </div>
                    <span style={{ color: "var(--bh-muted)" }}>{pb.summary}</span>
                  </button>
                );
              })}
            </div>
          )}

          {selectedSlug && selectedBody && (
            <pre
              style={{
                backgroundColor: "var(--bh-surface-elevated)",
                borderColor: "var(--bh-border)",
                borderRadius: "var(--bh-radius-control)",
              }}
              className="bh-mono m-0 max-h-40 overflow-auto border p-2.5 text-[11px] whitespace-pre-wrap"
            >
              {selectedBody}
            </pre>
          )}
        </section>
      </div>

      {/* Bounded MEMORY.md & USER.md Editors */}
      <section
        style={{
          backgroundColor: "var(--bh-surface)",
          borderColor: "var(--bh-border)",
          borderRadius: "var(--bh-radius-panel)",
        }}
        className="flex flex-col gap-3 border p-4"
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h2 className="m-0 text-sm font-semibold">
              Bounded Repo &amp; Operator Memory (<code className="bh-mono">.beehaven/MEMORY.md</code> &amp;{" "}
              <code className="bh-mono">USER.md</code>)
            </h2>
            {memory && (
              <span className="text-xs" style={{ color: "var(--bh-muted)" }}>
                MEMORY.md: {memoryDraft.length}/{memory.max_bytes} B · USER.md:{" "}
                {userDraft.length}/{memory.max_bytes} B
              </span>
            )}
          </div>
          <button
            type="button"
            disabled={busy}
            className="bh-btn bh-btn-primary text-xs"
            onClick={() => void handleSaveMemory()}
          >
            Save Memory Files
          </button>
        </div>

        <div className="grid grid-cols-1 gap-3 lg:grid-cols-2">
          <label className="flex flex-col gap-1 text-xs">
            <span className="font-semibold">MEMORY.md (Repo Integration Quirks)</span>
            <textarea
              rows={6}
              className="bh-input bh-mono"
              value={memoryDraft}
              onChange={(e) => setMemoryDraft(e.target.value)}
            />
          </label>
          <label className="flex flex-col gap-1 text-xs">
            <span className="font-semibold">USER.md (Operator Preferences &amp; Rules)</span>
            <textarea
              rows={6}
              className="bh-input bh-mono"
              value={userDraft}
              onChange={(e) => setUserDraft(e.target.value)}
            />
          </label>
        </div>
      </section>
    </div>
  );
}
