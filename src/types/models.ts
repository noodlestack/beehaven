export type TaskState =
  | "Queued"
  | "Running"
  | "WaitingForYou"
  | "NeedsReview"
  | "Approved"
  | "Merging"
  | "Merged"
  | "Failed"
  | "Discarded";

export interface AppErrorPayload {
  code: string;
  message: string;
  details: string | null;
}

export interface Repo {
  id: string;
  name: string;
  path: string;
  base_branch: string;
  test_command: string;
  setup_command: string;
  test_timeout_secs: number;
  worktree_root: string;
  created_at: string;
}

export interface AgentInfo {
  id: string;
  name: string;
  installed: boolean;
  version: string | null;
  supports_hooks: boolean;
}

export interface RepoCheckResult {
  path: string;
  is_git_repo: boolean;
  git_version: string;
  git_version_ok: boolean;
  detected_base_branch: string;
  available_branches: string[];
  suggested_test_command: string;
  suggested_setup_command: string;
  detected_agents: AgentInfo[];
  clean_working_tree: boolean;
}

export interface WorktreeInfo {
  path: string;
  head_sha: string;
  branch: string | null;
  is_bare: boolean;
  is_detached: boolean;
  has_uncommitted_changes: boolean;
}

export interface Task {
  id: string;
  repo_id: string;
  title: string;
  prompt: string;
  branch: string;
  worktree_path: string;
  agent: string;
  state: TaskState;
  backup_patch_path: string | null;
  last_error: string | null;
  created_at: string;
  updated_at: string;
}

export interface TestRun {
  id: string;
  task_id: string;
  commit_sha: string;
  passed: boolean;
  log_path: string;
  output_preview: string;
  started_at: string;
  duration_ms: number;
}

export interface DiffFileStat {
  path: string;
  status: string;
  additions: number;
  deletions: number;
}

export interface DiffSummary {
  task_id: string;
  base_branch: string;
  head_sha: string;
  total_additions: number;
  total_deletions: number;
  files: DiffFileStat[];
}

export interface DiffLine {
  kind: "context" | "add" | "del" | string;
  old_lineno: number | null;
  new_lineno: number | null;
  content: string;
}

export interface DiffHunk {
  header: string;
  old_start: number;
  old_lines: number;
  new_start: number;
  new_lines: number;
  lines: DiffLine[];
}

export interface FileDiff {
  path: string;
  status: string;
  additions: number;
  deletions: number;
  hunks: DiffHunk[];
  raw_patch: string;
  truncated: boolean;
}

export type ConflictStatus = "Clean" | "Conflicted" | "Error";

export interface ConflictCell {
  task_a_id: string;
  task_b_id: string;
  sha_a: string;
  sha_b: string;
  status: ConflictStatus;
  files: string[];
  error_message: string | null;
  computed_at: string;
}

export interface MergeOrderSuggestion {
  ordered_task_ids: string[];
  reasoning: string[];
}

export interface ConflictMatrixReport {
  repo_id: string;
  cells: ConflictCell[];
  suggestion: MergeOrderSuggestion;
}

export type SemanticOutcome =
  | "CleanVerified"
  | "CleanSkippedNoOverlap"
  | "TextualConflict"
  | "SemanticConflict"
  | "PreExistingFailure"
  | "BranchFailure"
  | "Error";

export interface PairVerification {
  branch_a: string;
  branch_b: string;
  sha_a: string;
  sha_b: string;
  outcome: SemanticOutcome;
  overlapping_files: string[];
  conflicting_files: string[];
  merge_tree_oid: string | null;
  summary: string;
  log_tail: string | null;
  duration_ms: number;
}

export interface TamperFinding {
  file: string;
  kind: string;
  severity: "Warning" | "High" | "Critical";
  detail: string;
}

export type ConflictClass =
  | "ApiContractMismatch"
  | "BehavioralConflict"
  | "SharedStateRace"
  | "SchemaMigrationMismatch"
  | "TestTampering"
  | "CoverageRemoval"
  | "CiBypass"
  | "ConfigDisagreement"
  | "DependencyMismatch"
  | "LockfileMismatch"
  | "SecretLeak"
  | "BuildArtifactMismatch"
  | "Other";

export type FindingSeverity =
  | "Critical"
  | "High"
  | "Medium"
  | "Low"
  | "Informational";

export type ReproducibilityStage =
  | "Detected"
  | "Reproduced"
  | "IndependentlyConfirmed"
  | "FixProposed"
  | "FixVerified"
  | "HumanApproved"
  | "Suppressed"
  | "Unresolved";

export interface VerificationFinding {
  id: string;
  conflict_class: ConflictClass;
  severity: FindingSeverity;
  confidence: number;
  reproducibility_stage: ReproducibilityStage;
  evidence: string;
  affected_files: string[];
  affected_branches: string[];
  minimal_reproducer: string | null;
  suggested_fix: string | null;
  provenance_hash: string;
  suppression_scope: string | null;
  requires_intent_review: boolean;
}

export interface TamperReport {
  branch: string;
  clean: boolean;
  findings: TamperFinding[];
}

export interface BranchCheckResult {
  branch: string;
  sha: string;
  tests_passed: boolean;
  changed_files: string[];
  tamper: TamperReport;
  duration_ms: number;
  log_tail: string | null;
}

export interface PreflightResult {
  ordered_branches: string[];
  passed: boolean;
  failed_at_branch: string | null;
  summary: string;
  log_tail: string | null;
}

export interface VerifyReport {
  repo_path: string;
  base_branch: string;
  base_sha: string;
  base_tests_passed: boolean;
  branches: BranchCheckResult[];
  pairs: PairVerification[];
  preflight: PreflightResult | null;
  suggested_order: string[];
  computed_at: string;
  findings?: VerificationFinding[];
  provenance_hash?: string;
}

export interface ResolveProposal {
  branch_a: string;
  branch_b: string;
  status: "Proposed" | "Abstained" | "AlreadyClean";
  reason: string;
  conflicting_files: string[];
  proposal_patch: string | null;
  tests_passed: boolean;
  tamper_clean: boolean;
  diff_lines_changed: number;
}

export type QueueItemStatus =
  | "Waiting"
  | "Rebasing"
  | "Testing"
  | "Merging"
  | "Merged"
  | "Failed"
  | "Stopped";

export interface QueueItem {
  task_id: string;
  title: string;
  branch: string;
  status: QueueItemStatus;
  detail: string;
}

export interface QueueState {
  running: boolean;
  paused: boolean;
  stop_after_current: boolean;
  items: QueueItem[];
  halted_reason: string | null;
  halted_task_id: string | null;
}

export interface AppSettings {
  max_concurrent_agents: number;
  silence_timeout_secs: number;
  theme: "system" | "dark" | "light" | string;
  screen_reader_mode: boolean;
  onboarding_completed: boolean;
  default_agent: string;
}

export interface TaskEvent {
  id: number;
  task_id: string;
  at: string;
  kind: string;
  detail_json: string;
}

export interface SessionOutputPayload {
  task_id: string;
  chunk: string;
}

export interface TaskStatePayload {
  task: Task;
  reason: string;
}

export interface TestsProgressPayload {
  task_id: string;
  chunk: string;
}

// ---- Hermes-Inspired Learning & FTS5 Memory (v0.3.0) ----

export type TrajectoryKind =
  | "SemanticConflict"
  | "TextualConflict"
  | "TamperAlert"
  | "MergeSuccess"
  | "MergeFailure"
  | "ConflictResolved"
  | "SetupNote";

export interface TrajectoryRecord {
  id: string;
  repo_path: string;
  kind: TrajectoryKind;
  title: string;
  summary: string;
  branches: string[];
  files: string[];
  resolution: string;
  created_at: string;
}

export type PlaybookStatus = "Active" | "Stale" | "Archived";

export interface PlaybookRecord {
  repo_path: string;
  slug: string;
  title: string;
  summary: string;
  file_patterns: string[];
  status: PlaybookStatus;
  hits: number;
  skill_path: string;
  created_at: string;
  last_used_at: string;
}

export interface RepoMemoryFiles {
  repo_path: string;
  memory_md: string;
  user_md: string;
  memory_bytes: number;
  user_bytes: number;
  max_bytes: number;
}

export interface CuratorReport {
  scanned: number;
  marked_stale: string[];
  archived: string[];
  kept_active: number;
  summary: string;
}

// ---- Apache Guacamole Live Sandbox & Replay (v0.3.0) ----

export type GuacProtocol = "Vnc" | "Rdp" | "Ssh" | "Kubernetes";

export interface GuacDaemonStatus {
  guacd_host: string;
  guacd_port: number;
  reachable: boolean;
  protocol_banner: string | null;
  active_sessions: number;
  tunnel_ws_base: string;
  message: string;
}

export interface GuacConnectRequest {
  protocol: GuacProtocol;
  hostname: string;
  port: number;
  username: string | null;
  password: string | null;
  width: number | null;
  height: number | null;
  guacd_host: string | null;
  guacd_port: number | null;
  record_session: boolean;
  label: string | null;
}

export interface GuacSessionInfo {
  session_id: string;
  ws_url: string;
  protocol: GuacProtocol;
  target: string;
  recording_path: string | null;
  created_at: string;
}

export interface GuacRecordingInfo {
  id: string;
  label: string;
  file_path: string;
  bytes: number;
  created_at: string;
}
