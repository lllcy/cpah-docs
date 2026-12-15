import { useEffect, useMemo } from "react";
import {
  AlertCircle,
  ArrowRight,
  CheckCircle2,
  Download,
  ExternalLink,
  FolderOpen,
  LoaderCircle,
  RefreshCw,
  ShieldAlert,
  ShieldCheck,
  X,
} from "lucide-react";

import { IconAction } from "@/components/app/icon-action";
import { Button } from "@/components/ui/button";
import { t, translate } from "@/i18n";
import { cn } from "@/lib/utils";
import type {
  DownloadProgressEvent,
  UpdateChannel,
  UpdateCheckResponse,
  UpdateDownloadResult,
} from "@/types";
import {
  TRUNCATED_UNCERTAIN_MESSAGE_KEY,
  clampPercentage,
  formatBytes,
  formatSpeed,
  installerTypeLabelKey,
  isDownloadReadyToInstall,
  parseReleaseNotesBlocks,
  resolveUpdateDialogSummary,
} from "@/update-model";

type UpdateDialogProps = {
  open: boolean;
  appVersion: string;
  channel: UpdateChannel;
  checking: boolean;
  downloading: boolean;
  installing: boolean;
  checkResult: UpdateCheckResponse | null;
  progress: DownloadProgressEvent | null;
  downloadResult: UpdateDownloadResult | null;
  protectedDirNotice: string;
  errorText: string;
  onClose: () => void;
  onChannelChange: (channel: UpdateChannel) => void;
  onCheckNow: () => void;
  onStartDownload: () => void;
  onCancelDownload: () => void;
  onInstallAndRestart: () => void;
  onOpenVerifiedFolder: () => void;
  onSkipVersion: () => void;
  onOpenManualDownload: () => void;
};

function renderInlineBold(text: string) {
  const parts = text.split(/(\*\*[^*]+\*\*)/g);
  return parts.map((part, index) => {
    if (part.startsWith("**") && part.endsWith("**") && part.length > 4) {
      return (
        <strong key={index} className="font-medium text-foreground">
          {part.slice(2, -2)}
        </strong>
      );
    }
    return <span key={index}>{part}</span>;
  });
}

export function UpdateDialog({
  open,
  appVersion,
  channel,
  checking,
  downloading,
  installing,
  checkResult,
  progress,
  downloadResult,
  protectedDirNotice,
  errorText,
  onClose,
  onChannelChange,
  onCheckNow,
  onStartDownload,
  onCancelDownload,
  onInstallAndRestart,
  onOpenVerifiedFolder,
  onSkipVersion,
  onOpenManualDownload,
}: UpdateDialogProps) {
  useEffect(() => {
    if (!open) return;
    function handleKeyDown(event: KeyboardEvent) {
      if (event.key === "Escape" && !installing) {
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }
    }
    window.addEventListener("keydown", handleKeyDown, true);
    return () => window.removeEventListener("keydown", handleKeyDown, true);
  }, [open, installing, onClose]);

  const summary = resolveUpdateDialogSummary(checkResult, checking);
  const isTruncatedUncertain = summary.isTruncatedUncertain;
  const latest = checkResult?.latestRelease ?? null;
  const updateAvailable = !isTruncatedUncertain && Boolean(checkResult?.isUpdateAvailable && latest);
  const isMandatory = Boolean(checkResult?.isMandatory);
  const belowMinSupported = Boolean(checkResult?.belowMinSupported);
  const historyTruncated = Boolean(checkResult?.historyTruncated) || isTruncatedUncertain;
  const supportsInAppInstall = Boolean(checkResult?.supportsInAppInstall);
  const readyToInstall = isDownloadReadyToInstall(checkResult, downloadResult, channel, downloading);
  const isVerifying = downloading && progress?.phase === "verifying";
  const percentage = clampPercentage(progress?.percentage);
  const busy = checking || downloading || installing;

  const noteBlocks = useMemo(
    () =>
      isTruncatedUncertain
        ? []
        : parseReleaseNotesBlocks(checkResult?.aggregatedReleaseNotes),
    [checkResult?.aggregatedReleaseNotes, isTruncatedUncertain],
  );

  if (!open) return null;

  const effectiveError =
    errorText ||
    (downloadResult?.status === "failed" ? downloadResult.errorMessage ?? "" : "") ||
    (checkResult && !isTruncatedUncertain &&
    checkResult.status !== "success" &&
    checkResult.status !== "no_releases"
      ? checkResult.errorMessage ?? ""
      : "");

  const statusHeadline = summary.headlineVersion
    ? t(summary.headlineKey as "发现新版本 v{p0}", { p0: summary.headlineVersion })
    : translate(summary.headlineKey);

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-labelledby="update-dialog-title"
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 backdrop-blur-[1px]"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !installing) onClose();
      }}
    >
      <div className="flex max-h-[min(640px,calc(100vh-32px))] w-[min(560px,calc(100vw-32px))] flex-col overflow-hidden rounded-lg border bg-card text-card-foreground shadow-2xl">
        {/* Header */}
        <div className="flex items-start justify-between gap-3 border-b bg-[var(--native)] px-5 py-4">
          <div className="min-w-0">
            <h2 id="update-dialog-title" className="text-[14px] font-semibold tracking-[-0.01em]">
              {t("版本更新")}
            </h2>
            <p className="mt-1 text-[11px] leading-4 text-muted-foreground">
              {t("更新过程仅替换程序文件，不会影响你的监控目录、文档或任务记录。")}
            </p>
          </div>
          <div className="flex shrink-0 items-center gap-2">
            <div
              role="group"
              aria-label={t("更新渠道")}
              className="inline-flex rounded-md border bg-background p-0.5 text-[11px]"
            >
              {(["stable", "preview"] as const).map((option) => (
                <button
                  key={option}
                  type="button"
                  disabled={busy}
                  aria-pressed={channel === option}
                  onClick={() => onChannelChange(option)}
                  className={cn(
                    "rounded px-2.5 py-1 font-medium transition-colors disabled:opacity-50",
                    channel === option
                      ? "bg-primary text-primary-foreground shadow-xs"
                      : "text-muted-foreground hover:text-foreground",
                  )}
                >
                  {option === "stable" ? t("正式版") : t("预览版")}
                </button>
              ))}
            </div>
            <IconAction
              label={t("关闭更新窗口")}
              size="icon-sm"
              disabled={installing}
              onClick={onClose}
            >
              <X className="size-3.5" />
            </IconAction>
          </div>
        </div>

        {/* Version summary */}
        <div className="shrink-0 space-y-3 border-b px-5 py-3.5">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex items-center gap-3">
              <div>
                <div className="text-[10px] text-muted-foreground">{t("当前版本")}</div>
                <div className="mt-0.5 font-mono text-[14px] font-semibold">
                  v{checkResult?.currentVersion || appVersion}
                </div>
              </div>
              {summary.showLatestVersionBlock && latest && (
                <>
                  <ArrowRight className="mt-3 size-3.5 text-muted-foreground" />
                  <div>
                    <div className="text-[10px] text-muted-foreground">{t("最新版本")}</div>
                    <div className="mt-0.5 flex flex-wrap items-center gap-2">
                      <span className="font-mono text-[14px] font-semibold text-primary">
                        v{latest.version}
                      </span>
                      {isMandatory && (
                        <span className="inline-flex items-center gap-1 rounded-full border border-destructive/40 bg-destructive/10 px-2 py-0.5 text-[10px] font-medium text-destructive">
                          <ShieldAlert className="size-3" />
                          {t("重要更新")}
                        </span>
                      )}
                      {updateAvailable && latest.fileSize ? (
                        <span className="rounded-full border bg-muted px-2 py-0.5 text-[10px] text-muted-foreground">
                          {t(installerTypeLabelKey(latest.installerType))} · {formatBytes(latest.fileSize)}
                        </span>
                      ) : null}
                    </div>
                  </div>
                </>
              )}
            </div>
            <Button variant="outline" size="sm" disabled={busy} onClick={onCheckNow}>
              {checking ? <LoaderCircle className="animate-spin" /> : <RefreshCw />}
              {t("检查更新")}
            </Button>
          </div>

          <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-[11px] text-muted-foreground">
            <span className={cn(updateAvailable && "font-medium text-foreground")}>
              {statusHeadline}
            </span>
            {latest?.releaseDate && (
              <span>
                {t("发布日期")}：{latest.releaseDate}
              </span>
            )}
            {checkResult && checkResult.includedReleases.length > 1 && (
              <span>
                {t("共包含 {p0} 个版本的更新", { p0: checkResult.includedReleases.length })}
              </span>
            )}
          </div>

          {isMandatory && updateAvailable && (
            <div className="flex items-start gap-2 rounded-md border border-destructive/30 bg-destructive/8 px-3 py-2 text-[11px] leading-5 text-destructive">
              <ShieldAlert className="mt-0.5 size-3.5 shrink-0" />
              <span>
                {belowMinSupported
                  ? t("当前版本过旧，建议立即更新以确保兼容性。")
                  : t("本次包含重要更新，建议尽快安装。")}
              </span>
            </div>
          )}

          {historyTruncated && (
            <div className="flex items-start gap-2 rounded-md border border-amber-500/35 bg-amber-500/10 px-3 py-2 text-[11px] leading-5 text-amber-800 dark:text-amber-200">
              <AlertCircle className="mt-0.5 size-3.5 shrink-0" />
              <div className="min-w-0 flex-1 space-y-1.5">
                <p>
                  {updateAvailable
                    ? t("历史版本较多，部分中间版本记录未全部加载，请查看完整发布说明。")
                    : translate(checkResult?.errorMessage || TRUNCATED_UNCERTAIN_MESSAGE_KEY)}
                </p>
                {!updateAvailable && (
                  <button
                    type="button"
                    onClick={onOpenManualDownload}
                    className="inline-flex items-center gap-1 text-[11px] font-medium underline underline-offset-2 hover:opacity-80"
                  >
                    <ExternalLink className="size-3" />
                    {t("打开发布页")}
                  </button>
                )}
              </div>
            </div>
          )}
        </div>

        {/* Release notes */}
        <div className="flex min-h-0 flex-1 flex-col">
          <div className="flex shrink-0 items-center justify-between border-b bg-[var(--table-head)] px-5 py-2 text-[11px] text-muted-foreground">
            <span className="font-medium text-foreground/80">{t("更新内容")}</span>
            {checking && <LoaderCircle className="size-3.5 animate-spin text-primary" />}
          </div>
          <div className="min-h-[140px] flex-1 overflow-y-auto px-5 py-3.5 text-[12px] leading-5">
            {noteBlocks.length > 0 ? (
              <div className="space-y-2">
                {noteBlocks.map((block, index) => {
                  if (block.kind === "heading") {
                    return (
                      <h3
                        key={index}
                        className={cn(
                          "text-[12px] font-semibold text-foreground",
                          index > 0 && "pt-2",
                        )}
                      >
                        {block.text}
                      </h3>
                    );
                  }
                  if (block.kind === "bullet") {
                    return (
                      <div key={index} className="flex items-start gap-2 text-muted-foreground">
                        <span className="mt-2 size-1 shrink-0 rounded-full bg-muted-foreground/70" />
                        <span className="min-w-0 flex-1 break-words">
                          {renderInlineBold(block.text)}
                        </span>
                      </div>
                    );
                  }
                  return (
                    <p key={index} className="break-words text-muted-foreground">
                      {renderInlineBold(block.text)}
                    </p>
                  );
                })}
              </div>
            ) : (
              <p className="text-[11px] text-muted-foreground">
                {translate(summary.emptyNotesKey)}
              </p>
            )}
          </div>
        </div>

        {/* Progress / Ready / Error status */}
        {(downloading || readyToInstall || protectedDirNotice || effectiveError || (updateAvailable && !supportsInAppInstall)) && (
          <div className="shrink-0 space-y-2 border-t px-5 py-3">
            {downloading && (
              <div className="space-y-2 rounded-md border bg-[var(--table-head)] px-3.5 py-2.5">
                <div className="flex items-center justify-between gap-2 text-[11px]">
                  <span className="flex items-center gap-1.5 font-medium text-foreground">
                    <LoaderCircle className="size-3.5 animate-spin text-primary" />
                    {isVerifying
                      ? t("正在校验安装包完整性（SHA-256）…")
                      : progress?.usingFallback
                        ? t("主线路不可用，已自动切换至备用链接下载…")
                        : progress && progress.bytesReceived > 0
                          ? t("正在下载更新包…")
                          : t("正在连接下载服务器…")}
                  </span>
                  {!isVerifying && progress && progress.bytesReceived > 0 && (
                    <span className="shrink-0 tabular-nums text-[10px] text-muted-foreground">
                      {progress.totalBytes
                        ? `${formatBytes(progress.bytesReceived)} / ${formatBytes(progress.totalBytes)} · ${formatSpeed(progress.bytesPerSecond)} · ${Math.round(percentage ?? 0)}%`
                        : `${formatBytes(progress.bytesReceived)} · ${formatSpeed(progress.bytesPerSecond)}`}
                    </span>
                  )}
                </div>
                <div className="relative h-1.5 w-full overflow-hidden rounded-full bg-muted">
                  {percentage !== null && !isVerifying ? (
                    <div
                      className="h-full rounded-full bg-primary transition-[width] duration-150"
                      style={{ width: `${percentage}%` }}
                    />
                  ) : (
                    <div className="progress-indeterminate h-full w-1/3 rounded-full bg-primary" />
                  )}
                </div>
              </div>
            )}

            {readyToInstall && (
              <div className="flex items-center gap-2 rounded-md border border-success/35 bg-success/10 px-3 py-2 text-[11px] font-medium text-success">
                <CheckCircle2 className="size-3.5 shrink-0" />
                <span>
                  {t("安装包已就绪，已完成 SHA-256 完整性校验")}
                  {downloadResult?.fileSize ? ` · ${formatBytes(downloadResult.fileSize)}` : ""}
                </span>
              </div>
            )}

            {updateAvailable && !supportsInAppInstall && !downloading && !effectiveError && (
              <div className="flex items-start gap-2 rounded-md border bg-[var(--table-head)] px-3 py-2 text-[11px] leading-5 text-muted-foreground">
                <ShieldCheck className="mt-0.5 size-3.5 shrink-0 text-primary" />
                <span>
                  {checkResult?.inAppUnavailableReason
                    ? translate(checkResult.inAppUnavailableReason)
                    : t("当前系统暂不支持应用内自动安装，请前往下载页手动获取安装包。")}
                </span>
              </div>
            )}

            {protectedDirNotice && !downloading && (
              <div className="flex items-start gap-2 rounded-md border border-amber-500/35 bg-amber-500/10 px-3 py-2 text-[11px] leading-5 text-amber-900 dark:text-amber-200">
                <FolderOpen className="mt-0.5 size-3.5 shrink-0" />
                <div className="min-w-0 flex-1 space-y-1.5">
                  <p className="break-words">{translate(protectedDirNotice)}</p>
                  <Button variant="outline" size="sm" onClick={onOpenVerifiedFolder}>
                    <FolderOpen />
                    {t("打开安装包所在文件夹")}
                  </Button>
                </div>
              </div>
            )}

            {effectiveError && !downloading && (
              <div
                role="alert"
                className="flex items-start gap-2 rounded-md border border-destructive/30 bg-destructive/8 px-3 py-2 text-[11px] leading-5 text-destructive"
              >
                <AlertCircle className="mt-0.5 size-3.5 shrink-0" />
                <div className="min-w-0 flex-1 space-y-1">
                  <p className="break-words">{translate(effectiveError)}</p>
                  <button
                    type="button"
                    onClick={onOpenManualDownload}
                    className="inline-flex items-center gap-1 text-[11px] font-medium underline underline-offset-2 hover:opacity-80"
                  >
                    <ExternalLink className="size-3" />
                    {t("手动下载")}
                  </button>
                </div>
              </div>
            )}
          </div>
        )}

        {/* Footer */}
        <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-t bg-[var(--native)] px-5 py-3">
          <div className="flex items-center gap-2">
            {updateAvailable && !isMandatory && !historyTruncated && !busy && !readyToInstall && (
              <Button variant="ghost" size="sm" onClick={onSkipVersion}>
                {t("跳过此版本")}
              </Button>
            )}
            <Button variant="ghost" size="sm" disabled={installing} onClick={onOpenManualDownload}>
              <ExternalLink />
              {t("手动下载")}
            </Button>
          </div>

          <div className="flex items-center gap-2">
            {downloading ? (
              <Button variant="outline" size="sm" onClick={onCancelDownload}>
                {t("取消下载")}
              </Button>
            ) : (
              <Button variant="outline" size="sm" disabled={installing} onClick={onClose}>
                {updateAvailable ? t("稍后提醒") : t("关闭")}
              </Button>
            )}

            {readyToInstall ? (
              <Button size="sm" disabled={installing} onClick={onInstallAndRestart}>
                {installing ? <LoaderCircle className="animate-spin" /> : <ShieldCheck />}
                {installing
                  ? latest?.installerType === "msi"
                    ? t("正在校验安装包…")
                    : t("正在退出并启动安装…")
                  : latest?.installerType === "msi"
                    ? t("校验并手动安装")
                    : t("立即安装并重启")}
              </Button>
            ) : updateAvailable && supportsInAppInstall ? (
              <Button size="sm" disabled={busy} onClick={onStartDownload}>
                {downloading ? <LoaderCircle className="animate-spin" /> : <Download />}
                {downloadResult?.status === "failed" ? t("重新下载") : t("开始下载")}
              </Button>
            ) : updateAvailable ? (
              <Button size="sm" disabled={installing} onClick={onOpenManualDownload}>
                <ExternalLink />
                {t("前往下载页")}
              </Button>
            ) : isTruncatedUncertain ? (
              <Button size="sm" disabled={installing} onClick={onOpenManualDownload}>
                <ExternalLink />
                {t("打开发布页")}
              </Button>
            ) : null}
          </div>
        </div>
      </div>
    </div>
  );
}
