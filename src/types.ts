export type FileAction = "convert" | "classify";
export type DeletePolicy = "trash" | "keep" | "delete";
export type TagSelectionMode = "single" | "multiple";
export type ClassificationModelType = "llm" | "decision";
export type UpdateChannel = "stable" | "preview";
export type UpdateSourceKind = "strapi" | "github_releases";
export type InstallerType = "portable_exe" | "nsis" | "msi" | "zip" | "dmg";
export type ReleaseCheckStatus =
  | "success"
  | "no_releases"
  | "truncated_uncertain"
  | "network_error"
  | "timeout"
  | "invalid_response";
export type UpdateDownloadStatus = "succeeded" | "cancelled" | "failed";

export interface UpdateSettings {
  channel: UpdateChannel;
  skippedVersion?: string | null;
  apiBaseUrl?: string | null;
}

export interface ReleaseNoteEntry {
  version: string;
  releaseDate?: string | null;
  releaseNotes: string;
  mandatory: boolean;
}

export interface ReleaseDetail {
  version: string;
  rawVersion: string;
  channel: UpdateChannel;
  releaseDate?: string | null;
  releaseNotes: string;
  downloadUrl?: string | null;
  fallbackUrl?: string | null;
  sha256?: string | null;
  fileSize?: number | null;
  mandatory: boolean;
  minSupportedVersion?: string | null;
  installerType: InstallerType;
}

export interface UpdateCheckResponse {
  status: ReleaseCheckStatus;
  sourceKind: UpdateSourceKind;
  currentVersion: string;
  channel: UpdateChannel;
  isUpdateAvailable: boolean;
  isMandatory: boolean;
  belowMinSupported: boolean;
  isSkipped: boolean;
  supportsInAppInstall: boolean;
  historyTruncated?: boolean;
  latestRelease?: ReleaseDetail | null;
  includedReleases: ReleaseNoteEntry[];
  aggregatedReleaseNotes: string;
  manualDownloadUrl: string;
  inAppUnavailableReason?: string | null;
  errorMessage?: string | null;
  checkedAt: string;
}

export interface DownloadProgressEvent {
  operationId?: number;
  phase: "downloading" | "verifying" | "verified" | "failed" | "cancelled";
  bytesReceived: number;
  totalBytes?: number | null;
  percentage?: number | null;
  bytesPerSecond: number;
  usingFallback: boolean;
}

export interface UpdateDownloadResult {
  operationId?: number;
  status: UpdateDownloadStatus;
  channel?: UpdateChannel | null;
  version?: string | null;
  installerType?: InstallerType | null;
  fileSize?: number | null;
  verifiedSha256?: string | null;
  usedFallback: boolean;
  errorMessage?: string | null;
}

export interface UpdateInstallResult {
  action:
    | "launched_installer"
    | "launched_portable_updater"
    | "open_browser"
    | "protected_directory"
    | "manual_msi_install";
  usedElevation: boolean;
  shouldExit: boolean;
  message: string;
}

export interface CategoryLabel {
  id: string;
  name: string;
  description: string;
}

export interface TaggingConfig {
  enabled: boolean;
  selectionMode: TagSelectionMode;
  labels: CategoryLabel[];
}

export interface WatchProfile {
  id: string;
  name: string;
  inputDir: string;
  outputDir: string;
  enabled: boolean;
  deletePolicy: DeletePolicy;
  tagging: TaggingConfig;
}

export interface AgentSettings {
  modelType: ClassificationModelType;
  baseUrl: string;
  model: string;
  configured: boolean;
  concurrency: number;
}

export interface AppSettings {
  profiles: WatchProfile[];
  monitoringPaused: boolean;
  paused: boolean;
  classificationPaused: boolean;
  mineruBaseUrl: string;
  mineruConfigured: boolean;
  enabledExtensions: string[];
  agent: AgentSettings;
  update?: UpdateSettings;
}

export type JobStatus =
  | "waiting_stable"
  | "queued"
  | "converting"
  | "waiting_parts"
  | "waiting_mineru"
  | "uploading"
  | "processing"
  | "downloading"
  | "completed"
  | "failed";

export interface TaskRecord {
  id: string;
  kind: "document" | "mineru_part";
  parentTaskId?: string | null;
  partIndex?: number | null;
  partCount?: number | null;
  pageStart?: number | null;
  pageEnd?: number | null;
  partMode?: "page_ranges" | "split_pdf" | null;
  partCompletedCount?: number | null;
  partFailedCount?: number | null;
  profileId: string;
  sourcePath: string;
  relativePath: string;
  sourceHash?: string | null;
  sourceSize?: number | null;
  sourceModifiedMs?: number | null;
  engine: "anydoc" | "copy" | "anytomd" | "mineru";
  status: JobStatus;
  outputPath?: string | null;
  error?: string | null;
  errorCode?: string | null;
  errorTitle?: string | null;
  errorSuggestion?: string | null;
  mineruBatchId?: string | null;
  mineruDataId?: string | null;
  mineruState?: string | null;
  mineruExtractedPages?: number | null;
  mineruTotalPages?: number | null;
  mineruStartedAt?: string | null;
  updatedAt: string;
  tagJobId?: string | null;
  tagStatus?: TagJobStatus | null;
}

export type TagJobStatus = "queued" | "reading" | "writing" | "completed" | "failed" | "outdated" | "cancelled";

export interface TagJobRecord {
  id: string;
  profileId: string;
  markdownPath: string;
  relativePath: string;
  status: TagJobStatus;
  contentHash?: string | null;
  schemaHash: string;
  resultJson?: string | null;
  error?: string | null;
  errorCode?: string | null;
  errorTitle?: string | null;
  errorSuggestion?: string | null;
  readBytes: number;
  totalBytes: number;
  apiCalls: number;
  inputTokens: number;
  outputTokens: number;
  updatedAt: string;
}

export interface TaggingImpact {
  discovered: number;
  newFiles: number;
  affected: number;
}

export interface Dashboard {
  settings: AppSettings;
  tasks: TaskRecord[];
  tagJobs: TagJobRecord[];
  taskTotal: number;
  tagJobTotal: number;
  runtimeError: string | null;
  tagRuntimeError: string | null;
  indexRuntimeError: string | null;
}

export type FileFilter = "all" | "pending" | "active" | "completed" | "failed" | "untracked" | "disabled" | "unsupported" | "unreadable";

export interface FileEntry {
  relativePath: string;
  name: string;
  kind: "directory" | "file" | "link" | "other";
  size: number | null;
  modifiedMs: number | null;
  availability: "eligible" | "disabled" | "unsupported" | "link" | "unreadable";
  task: TaskRecord | null;
  sourceChanged: boolean;
  outputAvailable: boolean;
  error: string | null;
}

export interface FileBrowserResult {
  entries: FileEntry[];
  directories: { relativePath: string; error: string | null }[];
  missingPaths: string[];
  matchedCount: number;
}

export type HealthLevel = "ok" | "warning" | "error";

export interface HealthCheck {
  id: string;
  title: string;
  level: HealthLevel;
  detail: string;
  suggestion?: string | null;
}

export interface HealthReport {
  appVersion: string;
  checkedAt: string;
  overall: HealthLevel;
  checks: HealthCheck[];
  counts: {
    conversionPending: number;
    conversionActive: number;
    conversionWaitingMineru: number;
    conversionFailed: number;
    classificationPending: number;
    classificationActive: number;
    classificationFailed: number;
    classificationOutdated: number;
  };
}
