import rawTokens from "../../design/tokens.json";
import type { TaskState } from "../types/models";

export const designTokens = rawTokens;

export type ThemeMode = "dark" | "light";

export function resolveEffectiveTheme(setting: string): ThemeMode {
  if (setting === "light") return "light";
  if (setting === "dark") return "dark";
  if (
    typeof window !== "undefined" &&
    window.matchMedia &&
    window.matchMedia("(prefers-color-scheme: light)").matches
  ) {
    return "light";
  }
  return "dark";
}

export function applyThemeTokens(mode: ThemeMode): void {
  if (typeof document === "undefined") return;
  const palette = designTokens.themes[mode];
  const root = document.documentElement;
  root.dataset.theme = mode;

  root.style.setProperty("--bh-font-ui", designTokens.typography.fontFamilyUi);
  root.style.setProperty("--bh-font-mono", designTokens.typography.fontFamilyMono);
  root.style.setProperty("--bh-radius-control", designTokens.radii.control);
  root.style.setProperty("--bh-radius-panel", designTokens.radii.panel);

  root.style.setProperty("--bh-bg", palette.background);
  root.style.setProperty("--bh-surface", palette.surface);
  root.style.setProperty("--bh-surface-elevated", palette.surfaceElevated);
  root.style.setProperty("--bh-text", palette.text);
  root.style.setProperty("--bh-muted", palette.mutedText);
  root.style.setProperty("--bh-border", palette.border);
  root.style.setProperty("--bh-accent", palette.accent);
  root.style.setProperty("--bh-info", palette.info);
  root.style.setProperty("--bh-attention", palette.attention);
  root.style.setProperty("--bh-success", palette.success);
  root.style.setProperty("--bh-danger", palette.danger);
}

export interface StatusMeta {
  mark: string;
  label: string;
  role: "muted" | "info" | "attention" | "success" | "danger";
}

export function getStatusMeta(state: TaskState): StatusMeta {
  const vocab = designTokens.statusVocabulary[state];
  return {
    mark: vocab.mark,
    label: vocab.label,
    role: vocab.role as StatusMeta["role"],
  };
}
