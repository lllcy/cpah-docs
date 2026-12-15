import type { InstallerType, UpdateChannel, UpdateCheckResponse, UpdateDownloadResult } from "./types";

export const TRUNCATED_UNCERTAIN_MESSAGE_KEY =
  "发布记录较多未能完整核对，建议前往发布页确认最新版。" as const;

export type ReleaseNoteBlock =
  | { kind: "heading"; text: string }
  | { kind: "bullet"; text: string }
  | { kind: "paragraph"; text: string };

export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes) || bytes < 0) {
    return "—";
  }
  if (bytes >= 1024 * 1024 * 1024) {
    return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
  }
  if (bytes >= 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }
  if (bytes >= 1024) {
    return `${(bytes / 1024).toFixed(1)} KB`;
  }
  return `${Math.round(bytes)} B`;
}

export function formatSpeed(bytesPerSecond: number | null | undefined): string {
  if (
    bytesPerSecond === null ||
    bytesPerSecond === undefined ||
    !Number.isFinite(bytesPerSecond) ||
    bytesPerSecond <= 0
  ) {
    return "0 KB/s";
  }
  if (bytesPerSecond >= 1024 * 1024) {
    return `${(bytesPerSecond / (1024 * 1024)).toFixed(1)} MB/s`;
  }
  return `${(bytesPerSecond / 1024).toFixed(1)} KB/s`;
}

export function clampPercentage(value: number | null | undefined): number | null {
  if (value === null || value === undefined || !Number.isFinite(value)) {
    return null;
  }
  return Math.max(0, Math.min(100, value));
}

export function installerTypeLabelKey(type: InstallerType):
  | "便携程序包"
  | "标准安装程序"
  | "MSI 安装包"
  | "压缩包"
  | "macOS 磁盘镜像" {
  switch (type) {
    case "portable_exe":
      return "便携程序包";
    case "nsis":
      return "标准安装程序";
    case "msi":
      return "MSI 安装包";
    case "zip":
      return "压缩包";
    case "dmg":
      return "macOS 磁盘镜像";
  }
}

export function shouldAutoPromptUpdate(check: UpdateCheckResponse | null | undefined): boolean {
  if (!check || check.status !== "success" || !check.isUpdateAvailable) {
    return false;
  }
  if (check.isMandatory || check.belowMinSupported) {
    return true;
  }
  return !check.isSkipped;
}

export type UpdateCheckTicket = {
  seq: number;
  silent: boolean;
};

/**
 * Coordinates concurrent manual and startup silent update checks so:
 * - A 3s silent check never preempts or steals sequence numbers from an in-flight manual check.
 * - A manual check supersedes an in-flight silent check cleanly.
 * - `checkingUpdate` always resets accurately when the active manual check settles or is invalidated.
 */
export function createUpdateCheckCoordinator() {
  let activeSeq = 0;
  let manualInFlight = false;
  let activeManualSeq: number | null = null;

  return {
    beginCheck(options: { silent: boolean; busy?: boolean }): UpdateCheckTicket | null {
      if (options.silent && (manualInFlight || options.busy)) {
        return null;
      }
      const seq = ++activeSeq;
      if (!options.silent) {
        manualInFlight = true;
        activeManualSeq = seq;
      }
      return { seq, silent: options.silent };
    },
    shouldApply(ticket: UpdateCheckTicket): boolean {
      return ticket.seq === activeSeq;
    },
    finishCheck(ticket: UpdateCheckTicket): boolean {
      if (!ticket.silent && activeManualSeq === ticket.seq) {
        manualInFlight = false;
        activeManualSeq = null;
        return true;
      }
      return false;
    },
    invalidate(): void {
      activeSeq += 1;
      manualInFlight = false;
      activeManualSeq = null;
    },
    isManualInFlight(): boolean {
      return manualInFlight;
    },
  };
}

export function isValidSha256Hex(value: string | null | undefined): boolean {
  return typeof value === "string" && /^[0-9a-fA-F]{64}$/.test(value.trim());
}

export function isTruncatedUncertainResult(check: UpdateCheckResponse | null | undefined): boolean {
  if (!check) return false;
  if (check.status === "truncated_uncertain") return true;
  return Boolean(check.historyTruncated) && !check.isUpdateAvailable;
}

export type SettingsUpdateBadgeKind =
  | "truncated_uncertain"
  | "available"
  | "up_to_date"
  | "none";

export interface SettingsUpdateDisplayState {
  badgeKind: SettingsUpdateBadgeKind;
  showOpenReleasesButton: boolean;
  statusMessage: string | null;
}

export function resolveSettingsUpdateState(
  check: UpdateCheckResponse | null | undefined,
): SettingsUpdateDisplayState {
  if (!check) {
    return { badgeKind: "none", showOpenReleasesButton: false, statusMessage: null };
  }
  if (isTruncatedUncertainResult(check)) {
    return {
      badgeKind: "truncated_uncertain",
      showOpenReleasesButton: true,
      statusMessage: check.errorMessage || TRUNCATED_UNCERTAIN_MESSAGE_KEY,
    };
  }
  if (check.isUpdateAvailable && check.latestRelease) {
    return { badgeKind: "available", showOpenReleasesButton: false, statusMessage: null };
  }
  if (check.status === "success") {
    return { badgeKind: "up_to_date", showOpenReleasesButton: false, statusMessage: null };
  }
  return {
    badgeKind: "none",
    showOpenReleasesButton: false,
    statusMessage: check.errorMessage ?? "尚未检查更新",
  };
}

export interface UpdateDialogSummaryState {
  isTruncatedUncertain: boolean;
  showLatestVersionBlock: boolean;
  headlineKey: string;
  headlineVersion?: string;
  emptyNotesKey: string;
}

export function resolveUpdateDialogSummary(
  check: UpdateCheckResponse | null | undefined,
  checking: boolean,
): UpdateDialogSummaryState {
  const isTruncatedUncertain = isTruncatedUncertainResult(check);
  const latest = check?.latestRelease ?? null;
  const updateAvailable = !isTruncatedUncertain && Boolean(check?.isUpdateAvailable && latest);

  if (checking) {
    return {
      isTruncatedUncertain,
      showLatestVersionBlock: Boolean(latest && !isTruncatedUncertain),
      headlineKey: "正在检查更新…",
      emptyNotesKey: "正在检查更新…",
    };
  }
  if (isTruncatedUncertain) {
    return {
      isTruncatedUncertain: true,
      showLatestVersionBlock: false,
      headlineKey: "发布记录较多未能完整核对，请前往发布页确认",
      emptyNotesKey: TRUNCATED_UNCERTAIN_MESSAGE_KEY,
    };
  }
  if (check?.status === "no_releases") {
    return {
      isTruncatedUncertain: false,
      showLatestVersionBlock: false,
      headlineKey: "当前渠道暂无可用发布版本。",
      emptyNotesKey: "当前渠道暂无可用发布版本。",
    };
  }
  if (updateAvailable && latest) {
    return {
      isTruncatedUncertain: false,
      showLatestVersionBlock: true,
      headlineKey: check?.isMandatory ? "发现重要更新 v{p0}" : "发现新版本 v{p0}",
      headlineVersion: latest.version,
      emptyNotesKey: "本次发布未附带更新说明。",
    };
  }
  if (check?.status === "success") {
    return {
      isTruncatedUncertain: false,
      showLatestVersionBlock: Boolean(latest),
      headlineKey: "当前已是最新版本",
      emptyNotesKey: "本次发布未附带更新说明。",
    };
  }
  return {
    isTruncatedUncertain: false,
    showLatestVersionBlock: false,
    headlineKey: "尚未检查更新",
    emptyNotesKey: check ? "本次发布未附带更新说明。" : "点击“检查更新”查看是否有新版本可用。",
  };
}

export function isDownloadReadyToInstall(
  check: UpdateCheckResponse | null | undefined,
  downloadResult: UpdateDownloadResult | null | undefined,
  channel: UpdateChannel,
  downloading: boolean,
): boolean {
  if (!check || downloading || isTruncatedUncertainResult(check)) return false;
  const latest = check.latestRelease ?? null;
  if (!check.isUpdateAvailable || !latest) return false;
  if (
    downloadResult?.status !== "succeeded" ||
    downloadResult.channel !== channel ||
    downloadResult.version !== latest.version
  ) {
    return false;
  }
  if (!isValidSha256Hex(latest.sha256) || !isValidSha256Hex(downloadResult.verifiedSha256)) {
    return false;
  }
  if (
    downloadResult.verifiedSha256!.trim().toLowerCase() !== latest.sha256!.trim().toLowerCase()
  ) {
    return false;
  }
  if (
    downloadResult.installerType != null &&
    downloadResult.installerType !== latest.installerType
  ) {
    return false;
  }
  if (latest.fileSize != null && downloadResult.fileSize !== latest.fileSize) {
    return false;
  }
  return true;
}

export function parseReleaseNotesBlocks(markdown: string | null | undefined): ReleaseNoteBlock[] {
  if (!markdown || !markdown.trim()) {
    return [];
  }
  const normalized = markdown.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  const blocks: ReleaseNoteBlock[] = [];
  for (const rawLine of normalized.split("\n")) {
    const line = rawLine.trim();
    if (!line) continue;
    const headingMatch = line.match(/^#{1,6}\s+(.+)$/);
    if (headingMatch) {
      blocks.push({ kind: "heading", text: headingMatch[1].trim() });
      continue;
    }
    const bulletMatch = line.match(/^[-*•]\s+(.+)$/);
    if (bulletMatch) {
      blocks.push({ kind: "bullet", text: bulletMatch[1].trim() });
      continue;
    }
    blocks.push({ kind: "paragraph", text: line });
  }
  return blocks;
}
