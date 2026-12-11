export type FileAction = "convert" | "classify";
export type DeletePolicy = "trash" | "keep" | "delete";
export type TagSelectionMode = "single" | "multiple";
export type ClassificationModelType = "llm" | "decision";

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
