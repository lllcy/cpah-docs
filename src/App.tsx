import { t, translate } from "./i18n.ts";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getVersion } from "@tauri-apps/api/app";
import { open } from "@tauri-apps/plugin-dialog";
import { AlertCircle, Check, X } from "lucide-react";

import {
  activeStatuses,
  emptySettings,
  errorMessage,
  makeProfile,
  mergeAppliedTagging,
  mergeSavedSettings,
  pendingStatuses,
  profileSignature,
  profilesReadyToSave,
  reconcileRefreshedSettings,
  settingsSaveSignature,
  taggingSignature,
  previewDashboard,
  previewMode,
  useThemeMode,
  type DirectorySaveState,
  type Notice,
  type TaskFilter,
  type TagFilter,
  type View,
} from "@/app-model";
import { AppShell } from "@/components/app/app-shell";
import { DirectoriesView } from "@/components/app/directories-view";
import { FormatsView } from "@/components/app/formats-view";
import { HelpView } from "@/components/app/help-view";
import { OverviewView } from "@/components/app/overview-view";
import { SettingsView } from "@/components/app/settings-view";
import { TaskWorkspace } from "@/components/app/task-workspace";
import { TagTasksView } from "@/components/app/tag-tasks-view";
import { UpdateDialog } from "@/components/app/update-dialog";
import { IconAction } from "@/components/app/icon-action";
import { TooltipProvider } from "@/components/ui/tooltip";
import { cn } from "@/lib/utils";
import { useLanguage } from "@/i18n-react";
import {
  TRUNCATED_UNCERTAIN_MESSAGE_KEY,
  createUpdateCheckCoordinator,
  isTruncatedUncertainResult,
  shouldAutoPromptUpdate,
} from "@/update-model";
import type { AppSettings, ClassificationModelType, Dashboard, DownloadProgressEvent, FileAction, FileEntry, HealthReport, TagJobRecord, TaggingConfig, TaggingImpact, TaskRecord, UpdateChannel, UpdateCheckResponse, UpdateDownloadResult, UpdateInstallResult, UpdateSettings, WatchProfile } from "./types";

export default function App() {
  const { locale } = useLanguage();
  const [settings, setSettings] = useState<AppSettings>(emptySettings);
  const [persistedSettings, setPersistedSettings] = useState<AppSettings>(emptySettings);
  const [tasks, setTasks] = useState<TaskRecord[]>([]);
  const [tagJobs, setTagJobs] = useState<TagJobRecord[]>([]);
  const [taskTotal, setTaskTotal] = useState(0);
  const [tagJobTotal, setTagJobTotal] = useState(0);
  const [activeView, setActiveView] = useState<View>("overview");
  const [taskFilter, setTaskFilter] = useState<TaskFilter>("all");
  const [tagFilter, setTagFilter] = useState<TagFilter>("all");
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const [selectedTagId, setSelectedTagId] = useState<string | null>(null);
  const [selectedProfileId, setSelectedProfileId] = useState<string | null>(null);
  const [inspectorOpen, setInspectorOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [token, setToken] = useState("");
  const [loading, setLoading] = useState(true);
  const [settingsInitialized, setSettingsInitialized] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [savingSettings, setSavingSettings] = useState(false);
  const [removingProfileId, setRemovingProfileId] = useState<string | null>(null);
  const [autoSaveError, setAutoSaveError] = useState("");
  const [savingToken, setSavingToken] = useState(false);
  const [changingMonitoringState, setChangingMonitoringState] = useState(false);
  const [rescanning, setRescanning] = useState(false);
  const [retryingFailed, setRetryingFailed] = useState(false);
  const [healthReport, setHealthReport] = useState<HealthReport | null>(null);
  const [appVersion, setAppVersion] = useState("1.5.5");
  const [checkingHealth, setCheckingHealth] = useState(false);
  const [copyingDiagnostics, setCopyingDiagnostics] = useState(false);
  const [pausing, setPausing] = useState(false);
  const [changingClassificationState, setChangingClassificationState] = useState(false);
  const [retryingIds, setRetryingIds] = useState<Set<string>>(new Set());
  const [retryingTagIds, setRetryingTagIds] = useState<Set<string>>(new Set());
  const [loadError, setLoadError] = useState("");
  const [connectionFailed, setConnectionFailed] = useState(false);
  const [dismissedLoadError, setDismissedLoadError] = useState("");
  const [notice, setNotice] = useState<Notice | null>(null);
  const [updateDialogOpen, setUpdateDialogOpen] = useState(false);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [downloadingUpdate, setDownloadingUpdate] = useState(false);
  const [installingUpdate, setInstallingUpdate] = useState(false);
  const [updateCheckResult, setUpdateCheckResult] = useState<UpdateCheckResponse | null>(null);
  const [updateProgress, setUpdateProgress] = useState<DownloadProgressEvent | null>(null);
  const [updateDownloadResult, setUpdateDownloadResult] = useState<UpdateDownloadResult | null>(null);
  const [protectedDirNotice, setProtectedDirNotice] = useState("");
  const [updateError, setUpdateError] = useState("");
  const startupUpdateCheckedRef = useRef(false);
  const updateCheckCoordinatorRef = useRef(createUpdateCheckCoordinator());
  const updateDownloadSeqRef = useRef(0);
  const activeDownloadOpIdRef = useRef<number | null>(null);
  const downloadingUpdateRef = useRef(false);
  const installingUpdateRef = useRef(false);
  const updateDownloadReadyRef = useRef(false);
  const commandInputRef = useRef<HTMLInputElement>(null);
  const failedAutoSaveSignatureRef = useRef<string | null>(null);
  const savingSettingsRef = useRef(false);
  const removingProfileIdRef = useRef<string | null>(null);
  const initialViewResolvedRef = useRef(false);
  const settingsInitializedRef = useRef(false);
  const settingsRef = useRef<AppSettings>(emptySettings);
  const persistedSettingsRef = useRef<AppSettings>(emptySettings);
  const nextRefreshSeqRef = useRef(0);
  const lastAppliedTasksSeqRef = useRef(0);
  const lastAppliedSettingsSeqRef = useRef(0);
  const { theme, setTheme } = useThemeMode();
  settingsRef.current = settings;
  persistedSettingsRef.current = persistedSettings;

  useEffect(() => {
    if (previewMode) return;
    let current = true;
    void invoke("set_ui_language", { language: locale }).catch((error) => {
      if (current) setNotice({ kind: "error", message: t("语言已切换，但系统菜单同步失败：{p0}", { p0: errorMessage(error) }) });
    });
    return () => { current = false; };
  }, [locale]);

  const refresh = useCallback(async (includeSettings = false, forceReloadSettings = false) => {
    const seq = ++nextRefreshSeqRef.current;
    try {
      const dashboard = previewMode ? previewDashboard : await invoke<Dashboard>("get_dashboard");
      if (includeSettings && seq > lastAppliedSettingsSeqRef.current) {
        lastAppliedSettingsSeqRef.current = seq;
        const isInitialLoad = !settingsInitializedRef.current;
        if (isInitialLoad || forceReloadSettings || (!savingSettingsRef.current && !removingProfileIdRef.current)) {
          const reconciled = reconcileRefreshedSettings(
            settingsRef.current,
            persistedSettingsRef.current,
            dashboard.settings,
            { initialLoad: isInitialLoad, forceReload: forceReloadSettings },
          );
          settingsRef.current = reconciled.settings;
          persistedSettingsRef.current = reconciled.persistedSettings;
          setSettings(reconciled.settings);
          setPersistedSettings(reconciled.persistedSettings);
          if (isInitialLoad) {
            settingsInitializedRef.current = true;
            setSettingsInitialized(true);
          }
          if (isInitialLoad || forceReloadSettings) {
            setAutoSaveError("");
            failedAutoSaveSignatureRef.current = null;
          }
          if (!initialViewResolvedRef.current) {
            initialViewResolvedRef.current = true;
            if (dashboard.settings.profiles.length === 0) setActiveView("help");
          }
        }
      }
      if (seq > lastAppliedTasksSeqRef.current) {
        lastAppliedTasksSeqRef.current = seq;
        setTasks(dashboard.tasks);
        setTagJobs(dashboard.tagJobs);
        setTaskTotal(dashboard.taskTotal);
        setTagJobTotal(dashboard.tagJobTotal);
        const separator = locale === "zh-CN" ? "；" : "; ";
        setLoadError([dashboard.runtimeError, dashboard.tagRuntimeError, dashboard.indexRuntimeError].filter(Boolean).map((item) => translate(item!)).join(separator));
        setConnectionFailed(false);
      }
    } catch (error) {
      if (seq > lastAppliedTasksSeqRef.current) {
        lastAppliedTasksSeqRef.current = seq;
        setLoadError(errorMessage(error));
        setConnectionFailed(true);
      }
    } finally {
      if (seq >= lastAppliedTasksSeqRef.current) setLoading(false);
    }
  }, [locale]);

  useEffect(() => {
    void refresh(true);
  }, [refresh]);

  useEffect(() => {
    // Identical polling responses stay dismissed; changed or recovered errors reset it.
    setDismissedLoadError("");
  }, [loadError]);

  useEffect(() => {
    if (!previewMode) void getVersion().then(setAppVersion).catch(() => {});
  }, []);

  useEffect(() => {
    if (previewMode) return;
    let active = true;
    let unlisten: (() => void) | undefined;
    void listen<DownloadProgressEvent>("update-download-progress", (event) => {
      if (!active || !downloadingUpdateRef.current) return;
      const incomingOp = event.payload.operationId ?? null;
      if (
        activeDownloadOpIdRef.current !== null &&
        incomingOp !== null &&
        incomingOp < activeDownloadOpIdRef.current
      ) {
        return;
      }
      if (incomingOp !== null) {
        activeDownloadOpIdRef.current = incomingOp;
      }
      setUpdateProgress(event.payload);
    }).then((dispose) => {
      if (active) unlisten = dispose;
      else dispose();
    }).catch(() => {});
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  const updateChannel: UpdateChannel = settings.update?.channel ?? "stable";

  const checkForUpdates = useCallback(async (options?: { silent?: boolean; channel?: UpdateChannel; openDialog?: boolean }) => {
    const silent = options?.silent ?? false;
    const requestedChannel = options?.channel ?? settingsRef.current.update?.channel ?? "stable";
    const isUpdateBusy =
      downloadingUpdateRef.current ||
      installingUpdateRef.current ||
      updateDownloadReadyRef.current;
    const ticket = updateCheckCoordinatorRef.current.beginCheck({ silent, busy: isUpdateBusy });
    if (!ticket) return;
    if (!silent) {
      setCheckingUpdate(true);
      setUpdateError("");
      setProtectedDirNotice("");
      updateDownloadReadyRef.current = false;
      setUpdateDownloadResult(null);
      setUpdateProgress(null);
      if (options?.openDialog) setUpdateDialogOpen(true);
    }
    try {
      const result: UpdateCheckResponse = previewMode
        ? {
            status: "success",
            sourceKind: "github_releases",
            currentVersion: appVersion,
            channel: requestedChannel,
            isUpdateAvailable: false,
            isMandatory: false,
            belowMinSupported: false,
            isSkipped: false,
            supportsInAppInstall: true,
            latestRelease: {
              version: appVersion,
              rawVersion: appVersion,
              channel: requestedChannel,
              releaseDate: new Date().toISOString().slice(0, 10),
              releaseNotes: t("当前已是最新版本"),
              mandatory: false,
              installerType: "portable_exe",
            },
            includedReleases: [],
            aggregatedReleaseNotes: "",
            manualDownloadUrl: "https://github.com/lllcy/cpah-docs/releases",
            errorMessage: null,
            checkedAt: new Date().toISOString(),
          }
        : await invoke<UpdateCheckResponse>("check_for_updates", { channel: requestedChannel });
      // Discard out-of-order check responses superseded by a newer check or channel switch.
      if (!updateCheckCoordinatorRef.current.shouldApply(ticket)) return;
      setUpdateCheckResult(result);
      if (silent) {
        if (shouldAutoPromptUpdate(result)) {
          setUpdateDialogOpen(true);
        }
      } else if (isTruncatedUncertainResult(result)) {
        const msg = result.errorMessage ?? TRUNCATED_UNCERTAIN_MESSAGE_KEY;
        setUpdateError("");
        if (!options?.openDialog) {
          setNotice({ kind: "error", message: translate(msg) });
        }
      } else if (result.status === "success") {
        if (result.isUpdateAvailable) {
          setUpdateDialogOpen(true);
        } else if (!options?.openDialog) {
          setNotice({ kind: "success", message: t("当前已是最新版本") });
        }
      } else if (result.status === "no_releases") {
        if (!options?.openDialog) {
          setNotice({ kind: "success", message: t("当前渠道暂无可用发布版本。") });
        }
      } else if (result.errorMessage) {
        setUpdateError(result.errorMessage);
        if (!options?.openDialog) {
          setNotice({ kind: "error", message: translate(result.errorMessage) });
        }
      }
    } catch (error) {
      if (!updateCheckCoordinatorRef.current.shouldApply(ticket)) return;
      if (!silent) {
        const message = errorMessage(error);
        setUpdateError(message);
        setNotice({ kind: "error", message });
      }
    } finally {
      if (updateCheckCoordinatorRef.current.finishCheck(ticket)) {
        setCheckingUpdate(false);
      }
    }
  }, [appVersion]);

  useEffect(() => {
    if (previewMode || !settingsInitialized || startupUpdateCheckedRef.current) return;
    const timer = window.setTimeout(() => {
      if (startupUpdateCheckedRef.current) return;
      startupUpdateCheckedRef.current = true;
      void checkForUpdates({ silent: true });
    }, 3000);
    return () => window.clearTimeout(timer);
  }, [settingsInitialized, checkForUpdates]);

  async function changeUpdateChannel(nextChannel: UpdateChannel) {
    if (nextChannel === updateChannel) return;
    // Immediately invalidate any in-flight check, active download, or staged old-channel package.
    updateCheckCoordinatorRef.current.invalidate();
    updateDownloadSeqRef.current += 1;
    activeDownloadOpIdRef.current = null;
    downloadingUpdateRef.current = false;
    updateDownloadReadyRef.current = false;
    setCheckingUpdate(false);
    setDownloadingUpdate(false);
    setUpdateCheckResult(null);
    setUpdateDownloadResult(null);
    setUpdateProgress(null);
    setProtectedDirNotice("");
    setUpdateError("");
    try {
      const saved: UpdateSettings = previewMode
        ? { ...(settings.update ?? { channel: "stable" }), channel: nextChannel }
        : await invoke<UpdateSettings>("set_update_channel", { channel: nextChannel });
      setSettings((current) => ({ ...current, update: saved }));
      setPersistedSettings((current) => ({ ...current, update: saved }));
      setNotice({
        kind: "success",
        message: t("更新渠道已切换为{p0}。", { p0: nextChannel === "stable" ? t("正式版") : t("预览版") }),
      });
      if (updateDialogOpen) {
        await checkForUpdates({ silent: false, channel: nextChannel, openDialog: true });
      }
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    }
  }

  async function startUpdateDownload() {
    if (downloadingUpdateRef.current || installingUpdate) return;
    const targetVersion = updateCheckResult?.latestRelease?.version ?? null;
    const dlSeq = ++updateDownloadSeqRef.current;
    activeDownloadOpIdRef.current = null;
    downloadingUpdateRef.current = true;
    updateDownloadReadyRef.current = false;
    setDownloadingUpdate(true);
    setUpdateError("");
    setProtectedDirNotice("");
    setUpdateDownloadResult(null);
    setUpdateProgress({
      phase: "downloading",
      bytesReceived: 0,
      totalBytes: updateCheckResult?.latestRelease?.fileSize ?? null,
      percentage: null,
      bytesPerSecond: 0,
      usingFallback: false,
    });
    try {
      const result = await invoke<UpdateDownloadResult>("download_update", {
        channel: updateChannel,
        version: targetVersion,
      });
      if (dlSeq !== updateDownloadSeqRef.current) return;
      updateDownloadReadyRef.current = result.status === "succeeded";
      setUpdateDownloadResult(result);
      if (result.status === "failed") {
        setUpdateError(result.errorMessage ?? t("下载或校验失败"));
      } else if (result.status === "cancelled") {
        setNotice({ kind: "success", message: t("已取消下载。") });
      }
    } catch (error) {
      if (dlSeq !== updateDownloadSeqRef.current) return;
      const message = errorMessage(error);
      setUpdateError(message);
    } finally {
      if (dlSeq === updateDownloadSeqRef.current) {
        downloadingUpdateRef.current = false;
        setDownloadingUpdate(false);
      }
    }
  }

  async function cancelUpdateDownload() {
    updateDownloadSeqRef.current += 1;
    activeDownloadOpIdRef.current = null;
    downloadingUpdateRef.current = false;
    setDownloadingUpdate(false);
    setUpdateProgress(null);
    try {
      if (!previewMode) await invoke("cancel_update_download");
    } catch {
      // Ignore cancellation race if download already finished.
    }
  }

  async function installDownloadedUpdate() {
    if (installingUpdate || installingUpdateRef.current) return;
    const targetVersion = updateDownloadResult?.version ?? updateCheckResult?.latestRelease?.version ?? null;
    const targetSha256 = updateDownloadResult?.verifiedSha256 ?? updateCheckResult?.latestRelease?.sha256 ?? null;
    const targetInstallerType = updateDownloadResult?.installerType ?? updateCheckResult?.latestRelease?.installerType ?? null;
    const targetFileSize = updateDownloadResult?.fileSize ?? updateCheckResult?.latestRelease?.fileSize ?? null;
    installingUpdateRef.current = true;
    setInstallingUpdate(true);
    setUpdateError("");
    setProtectedDirNotice("");
    try {
      const result = await invoke<UpdateInstallResult>("install_downloaded_update", {
        channel: updateChannel,
        version: targetVersion,
        sha256: targetSha256,
        installerType: targetInstallerType,
        fileSize: targetFileSize,
      });
      if (result.action === "protected_directory" || result.action === "manual_msi_install") {
        setProtectedDirNotice(result.message);
        installingUpdateRef.current = false;
        setInstallingUpdate(false);
      } else if (result.action === "open_browser" || !result.shouldExit) {
        if (result.action === "open_browser") {
          setNotice({ kind: "success", message: t("已在浏览器中打开下载页面。") });
        }
        installingUpdateRef.current = false;
        setInstallingUpdate(false);
      }
    } catch (error) {
      setUpdateError(errorMessage(error));
      installingUpdateRef.current = false;
      setInstallingUpdate(false);
    }
  }

  async function openVerifiedUpdateFolder() {
    try {
      if (!previewMode) await invoke("open_verified_update_folder");
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    }
  }

  async function skipUpdateVersion() {
    const version = updateCheckResult?.latestRelease?.version;
    if (!version) return;
    try {
      const saved: UpdateSettings = previewMode
        ? { ...(settings.update ?? { channel: "stable" }), skippedVersion: version }
        : await invoke<UpdateSettings>("skip_update_version", { version });
      setSettings((current) => ({ ...current, update: saved }));
      setPersistedSettings((current) => ({ ...current, update: saved }));
      setUpdateCheckResult((current) => (current ? { ...current, isSkipped: true } : current));
      setUpdateDialogOpen(false);
      setNotice({ kind: "success", message: t("已跳过版本 v{p0}，之后将不再提醒此版本。", { p0: version }) });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    }
  }

  async function openManualUpdateDownload() {
    const targetUrl = updateCheckResult?.manualDownloadUrl ?? null;
    try {
      if (previewMode) {
        window.open(targetUrl ?? "https://github.com/lllcy/cpah-docs/releases", "_blank", "noopener,noreferrer");
      } else {
        await invoke("open_update_download_page", { url: targetUrl });
      }
      setNotice({ kind: "success", message: t("已在浏览器中打开下载页面。") });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    }
  }

  function closeUpdateDialog() {
    if (installingUpdate) return;
    if (downloadingUpdate) {
      void cancelUpdateDownload();
    }
    setUpdateDialogOpen(false);
  }

  const pollDelay = tasks.some((task) => activeStatuses.includes(task.status))
    || tagJobs.some((job) => job.status === "reading" || job.status === "writing")
    ? 2000
    : 8000;

  useEffect(() => {
    if (previewMode) return;
    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible") void refresh();
    }, pollDelay);
    const handleVisibility = () => {
      if (document.visibilityState === "visible") void refresh();
    };
    document.addEventListener("visibilitychange", handleVisibility);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", handleVisibility);
    };
  }, [pollDelay, refresh]);

  useEffect(() => {
    if (!selectedTaskId && tasks.length > 0) {
      setSelectedTaskId(tasks.find((task) => activeStatuses.includes(task.status))?.id ?? tasks[0].id);
    } else if (selectedTaskId && !tasks.some((task) => task.id === selectedTaskId)) {
      setSelectedTaskId(tasks[0]?.id ?? null);
    }
  }, [selectedTaskId, tasks]);

  useEffect(() => {
    if (settings.profiles.some((profile) => profile.id === selectedProfileId)) return;
    setSelectedProfileId(
      settings.profiles.find((profile) => profile.tagging.enabled && profile.tagging.labels.length > 0)?.id
      ?? settings.profiles.find((profile) => profile.enabled)?.id
      ?? settings.profiles[0]?.id
      ?? null,
    );
  }, [selectedProfileId, settings.profiles]);

  useEffect(() => {
    if (!selectedTagId && tagJobs.length > 0) setSelectedTagId(tagJobs[0].id);
    else if (selectedTagId && !tagJobs.some((job) => job.id === selectedTagId)) setSelectedTagId(tagJobs[0]?.id ?? null);
  }, [selectedTagId, tagJobs]);

  useEffect(() => {
    function handleKeyboard(event: KeyboardEvent) {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        commandInputRef.current?.focus();
      }
      if (event.key === "Escape") {
        if (inspectorOpen) setInspectorOpen(false);
        else if (query) setQuery("");
      }
    }
    window.addEventListener("keydown", handleKeyboard);
    return () => window.removeEventListener("keydown", handleKeyboard);
  }, [inspectorOpen, query]);

  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(null), notice.kind === "error" ? 6000 : 3200);
    return () => window.clearTimeout(timer);
  }, [notice]);

  const currentProfilesSignature = useMemo(() => settingsSaveSignature(settings), [settings]);
  const persistedProfilesSignature = useMemo(() => settingsSaveSignature(persistedSettings), [persistedSettings]);
  const directorySettingsDirty = currentProfilesSignature !== persistedProfilesSignature;
  const directorySettingsComplete = profilesReadyToSave(settings.profiles);
  const directorySaveState: DirectorySaveState = savingSettings || removingProfileId !== null
    ? "saving"
    : directorySettingsDirty && autoSaveError
      ? "error"
      : !directorySettingsDirty
        ? "saved"
        : directorySettingsComplete
          ? "dirty"
          : "incomplete";

  const counts = useMemo(() => ({
    enabled: persistedSettings.profiles.filter((profile) => profile.enabled).length,
    pending: tasks.filter((task) => pendingStatuses.includes(task.status)).length + tagJobs.filter((job) => job.status === "queued").length,
    active: tasks.filter((task) => activeStatuses.includes(task.status)).length + tagJobs.filter((job) => job.status === "reading" || job.status === "writing").length,
  }), [persistedSettings.profiles, tagJobs, tasks]);

  useEffect(() => {
    if (
      loading ||
      !settingsInitialized ||
      savingSettings ||
      removingProfileId !== null ||
      !directorySettingsDirty ||
      !directorySettingsComplete ||
      failedAutoSaveSignatureRef.current === currentProfilesSignature
    ) {
      return;
    }
    const timer = window.setTimeout(() => void saveSettings(true, settings), 900);
    return () => window.clearTimeout(timer);
  }, [
    currentProfilesSignature,
    directorySettingsComplete,
    directorySettingsDirty,
    loading,
    removingProfileId,
    savingSettings,
    settings,
    settingsInitialized,
  ]);

  async function manualRefresh() {
    setRefreshing(true);
    await refresh(true, false);
    setRefreshing(false);
  }

  function patchProfile(id: string, patch: Partial<WatchProfile>) {
    if (removingProfileIdRef.current === id) return;
    failedAutoSaveSignatureRef.current = null;
    setAutoSaveError("");
    setSettings((current) => ({
      ...current,
      profiles: current.profiles.map((profile) => (profile.id === id ? { ...profile, ...patch } : profile)),
    }));
  }

  function addProfile() {
    failedAutoSaveSignatureRef.current = null;
    setAutoSaveError("");
    const profile = makeProfile();
    setSettings((current) => ({ ...current, profiles: [...current.profiles, profile] }));
    return profile;
  }

  async function removeProfile(id: string) {
    if (savingSettingsRef.current || removingProfileIdRef.current) return;
    failedAutoSaveSignatureRef.current = null;
    setAutoSaveError("");
    const persisted = persistedSettings.profiles.some((profile) => profile.id === id);
    if (!persisted) {
      setSettings((current) => ({ ...current, profiles: current.profiles.filter((profile) => profile.id !== id) }));
      return;
    }

    const previousProfiles = new Map(persistedSettings.profiles.map((profile) => [profile.id, profile]));
    function adoptSavedRemoval(saved: AppSettings) {
      const savedIds = new Set(saved.profiles.map((profile) => profile.id));
      setPersistedSettings(saved);
      setSettings((current) => {
        const localById = new Map(current.profiles.map((profile) => [profile.id, profile]));
        return {
          ...current,
          profiles: [
            ...saved.profiles.map((remote) => {
              const local = localById.get(remote.id);
              const previous = previousProfiles.get(remote.id);
              return local && previous && profileSignature(local) !== profileSignature(previous) ? local : remote;
            }),
            ...current.profiles.filter((profile) =>
              profile.id !== id && !savedIds.has(profile.id) && !previousProfiles.has(profile.id)),
          ],
        };
      });
    }

    removingProfileIdRef.current = id;
    setRemovingProfileId(id);
    try {
      const saved = previewMode
        ? { ...persistedSettings, profiles: persistedSettings.profiles.filter((profile) => profile.id !== id) }
        : await invoke<AppSettings>("remove_profile", { profileId: id });
      adoptSavedRemoval(saved);
      setNotice({ kind: "success", message: t("监控目录已删除，相关后台任务已停止。") });
      await refresh();
    } catch (error) {
      try {
        const dashboard = await invoke<Dashboard>("get_dashboard");
        if (!dashboard.settings.profiles.some((profile) => profile.id === id)) {
          adoptSavedRemoval(dashboard.settings);
          setNotice({ kind: "error", message: t("监控目录已移除，但后续清理未完成：{p0}", { p0: errorMessage(error) }) });
        } else {
          setNotice({ kind: "error", message: errorMessage(error) });
        }
      } catch {
        setNotice({ kind: "error", message: errorMessage(error) });
      }
    } finally {
      removingProfileIdRef.current = null;
      setRemovingProfileId(null);
    }
  }

  function toggleFormatExtensions(extensions: string[], enabled: boolean) {
    failedAutoSaveSignatureRef.current = null;
    setAutoSaveError("");
    setSettings((current) => {
      const next = new Set(current.enabledExtensions);
      for (const extension of extensions) {
        if (enabled) next.add(extension);
        else next.delete(extension);
      }
      return { ...current, enabledExtensions: [...next] };
    });
  }

  async function chooseDirectory(profileId: string, field: "inputDir" | "outputDir") {
    if (previewMode) {
      const macOS = navigator.userAgent.includes("Mac");
      const selected = macOS
        ? field === "inputDir" ? t("/Users/demo/Documents/待转换文档") : t("/Users/demo/Documents/Markdown知识库")
        : field === "inputDir" ? t("C:\\Users\\Demo\\Documents\\待转换文档") : t("D:\\MarkdownKnowledgeBase\\转换结果");
      patchProfile(profileId, { [field]: selected });
      return;
    }
    try {
      const selected = await open({ directory: true, multiple: false });
      if (typeof selected === "string") patchProfile(profileId, { [field]: selected });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    }
  }

  async function saveSettings(automatic = false, snapshot = settings) {
    if (savingSettingsRef.current || removingProfileIdRef.current) return;
    const submittedSignature = settingsSaveSignature(snapshot);
    const containsNewProfile = snapshot.profiles.some(
      (profile) => !persistedSettings.profiles.some((persisted) => persisted.id === profile.id),
    );
    savingSettingsRef.current = true;
    setSavingSettings(true);
    setAutoSaveError("");
    try {
      let saved: AppSettings;
      if (previewMode) {
        saved = snapshot;
      } else {
        saved = await invoke<AppSettings>("save_settings", {
          settings: snapshot,
          expectedProfileIds: persistedSettings.profiles.map((profile) => profile.id),
        });
      }
      setPersistedSettings((current) => ({
        ...current,
        profiles: saved.profiles,
        enabledExtensions: saved.enabledExtensions,
        mineruBaseUrl: saved.mineruBaseUrl,
      }));
      setSettings((current) => mergeSavedSettings(current, saved, submittedSignature));
      failedAutoSaveSignatureRef.current = null;
      if (!automatic) {
        setNotice({ kind: "success", message: t("设置已保存，监控任务已重新加载。") });
      } else if (containsNewProfile) {
        setNotice({ kind: "success", message: t("新目录已自动保存，监听会扫描现有文件并加入待执行。") });
      }
    } catch (error) {
      const message = errorMessage(error);
      setAutoSaveError(message);
      if (automatic) failedAutoSaveSignatureRef.current = submittedSignature;
      setNotice({ kind: "error", message: automatic ? t("自动保存失败：{p0}", { p0: message }) : message });
    } finally {
      savingSettingsRef.current = false;
      setSavingSettings(false);
    }
  }

  async function saveToken() {
    if (!token.trim()) return;
    setSavingToken(true);
    try {
      if (previewMode) {
        setSettings((current) => ({ ...current, mineruConfigured: true }));
      } else {
        await invoke("set_mineru_token", { token: token.trim() });
        setSettings((current) => ({ ...current, mineruConfigured: true }));
        setPersistedSettings((current) => ({ ...current, mineruConfigured: true }));
      }
      setToken("");
      setNotice({ kind: "success", message: t("MinerU Token 已安全保存。") });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    } finally {
      setSavingToken(false);
    }
  }

  async function openMineruTokenPage() {
    try {
      if (previewMode) {
        window.open("https://mineru.net/apiManage/token", "_blank", "noopener,noreferrer");
      } else {
        await invoke("open_mineru_token_page");
      }
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    }
  }

  async function saveAgent(value: { modelType: ClassificationModelType; baseUrl: string; model: string; apiKey: string; concurrency: number }) {
    try {
      const agent = previewMode
        ? { modelType: value.modelType, baseUrl: value.baseUrl, model: value.model, concurrency: value.concurrency, configured: true }
        : await invoke<AppSettings["agent"]>("save_agent_settings", { ...value, apiKey: value.apiKey || null });
      setSettings((current) => ({ ...current, agent }));
      setPersistedSettings((current) => ({ ...current, agent }));
      setNotice({ kind: "success", message: t("分类模型设置已安全保存。") });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
      throw error;
    }
  }

  async function testAgent(value: { modelType: ClassificationModelType; baseUrl: string; model: string; apiKey: string }) {
    try {
      if (!previewMode) await invoke("test_agent_connection", { ...value, apiKey: value.apiKey || null });
      setNotice({ kind: "success", message: value.modelType === "decision" ? t("连接成功，模型已完成单分类和多标签判断测试。") : t("连接成功，模型已完成 Tool Calling 测试。") });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
      throw error;
    }
  }

  async function previewTagging(profileId: string, tagging: TaggingConfig): Promise<TaggingImpact> {
    try {
      if (previewMode) return { discovered: 12, newFiles: 3, affected: 9 };
      return await invoke<TaggingImpact>("preview_tagging_change", { profileId, tagging });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
      throw error;
    }
  }

  async function applyTagging(profileId: string, tagging: TaggingConfig, processExisting: boolean) {
    if (savingSettingsRef.current || removingProfileIdRef.current) {
      const message = t("正在保存目录设置，请稍后再试");
      setNotice({ kind: "error", message });
      throw new Error(message);
    }
    const submittedTagging = taggingSignature(tagging);
    try {
      const saved = previewMode
        ? { ...settings, profiles: settings.profiles.map((profile) => profile.id === profileId ? { ...profile, tagging } : profile) }
        : await invoke<AppSettings>("apply_tagging_config", { profileId, tagging, processExisting });
      setPersistedSettings((current) => mergeAppliedTagging(current, saved, profileId));
      setSettings((current) => mergeAppliedTagging(current, saved, profileId, submittedTagging));
      setNotice({ kind: "success", message: tagging.enabled ? (processExisting ? t("分类规则已应用，现有 Markdown 正在排队。") : t("分类规则已应用，仅自动分类新文件。")) : t("该目录的 Agent 文档分类已关闭，待执行任务已取消。") });
      await refresh();
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
      throw error;
    }
  }

  async function retryTags(ids: string[]) {
    setRetryingTagIds((current) => new Set([...current, ...ids]));
    try {
      if (!previewMode) {
        if (ids.length === 1) await invoke("retry_tag_job", { jobId: ids[0] });
        else await invoke("retry_tag_jobs", { jobIds: ids });
        await refresh();
      }
      setNotice({
        kind: "success",
        message: settings.classificationPaused
          ? t("已将 {p0} 个任务加入待执行；开始分类后运行。", { p0: ids.length })
          : t("已重新提交 {p0} 个分类任务。", { p0: ids.length }),
      });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    } finally {
      setRetryingTagIds((current) => {
        const next = new Set(current);
        ids.forEach((id) => next.delete(id));
        return next;
      });
    }
  }

  async function runFileAction(profileId: string, entry: FileEntry, action: FileAction) {
    const classification = action === "classify";
    if (previewMode) {
      const profile = persistedSettings.profiles.find((item) => item.id === profileId)!;
      const extension = entry.name.split(".").at(-1)?.toLowerCase();
      const engine: TaskRecord["engine"] = extension === "md" ? "copy"
        : ["html", "htm", "txt"].includes(extension ?? "") ? "anytomd"
        : ["png", "jpg", "jpeg", "webp", "bmp"].includes(extension ?? "") ? "mineru" : "anydoc";
      const task: TaskRecord = entry.task ?? {
        id: crypto.randomUUID(), kind: "document", profileId, relativePath: entry.relativePath,
        sourcePath: `${profile.inputDir}/${entry.relativePath}`, engine, status: "queued", updatedAt: new Date().toISOString(),
      };
      const updated: TaskRecord = classification ? { ...task, tagStatus: "queued" } : { ...task, status: "queued", error: undefined };
      setTasks((current) => [updated, ...current.filter((item) => item.id !== updated.id)]);
    } else {
      await invoke(classification ? "classify_profile_file" : "convert_profile_file", { profileId, relativePath: entry.relativePath });
      await refresh();
    }
    const patch = classification ? { classificationPaused: false } : { paused: false };
    setSettings((current) => ({ ...current, ...patch }));
    setPersistedSettings((current) => ({ ...current, ...patch }));
    setNotice({ kind: "success", message: t("已优先安排「{p0}」{p1}，结束后继续其他{p2}任务。", { p0: entry.name, p1: classification ? t("分类") : t("转换"), p2: classification ? t("分类") : t("转换") }) });
  }

  async function retryTask(task: TaskRecord) {
    setRetryingIds((current) => new Set(current).add(task.id));
    try {
      if (previewMode) {
        setTasks((current) => current.map((item) => item.id === task.id ? { ...item, status: "queued", error: undefined } : item));
      } else {
        await invoke("retry_task", { taskId: task.id, forceLocal: false });
        await refresh();
      }
      setNotice({ kind: "success", message: t("已重新提交「{p0}」。", { p0: task.relativePath }) });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    } finally {
      setRetryingIds((current) => {
        const next = new Set(current);
        next.delete(task.id);
        return next;
      });
    }
  }

  async function retryFailedTasks() {
    setRetryingFailed(true);
    try {
      const count = previewMode
        ? tasks.filter((task) => task.status === "failed").length
        : await invoke<number>("retry_failed_tasks");
      await refresh();
      setNotice({
        kind: "success",
        message: settings.paused
          ? t("已将 {p0} 个失败任务放回待执行；开始转换后运行。", { p0: count })
          : t("已重新提交 {p0} 个失败任务。", { p0: count }),
      });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    } finally {
      setRetryingFailed(false);
    }
  }

  async function rescanProfiles() {
    setRescanning(true);
    try {
      if (!previewMode) await invoke("rescan_all_profiles");
      await refresh();
      setNotice({ kind: "success", message: t("已重新扫描监控目录，新文件会进入待执行。") });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    } finally {
      setRescanning(false);
    }
  }

  async function runHealthCheck() {
    setCheckingHealth(true);
    try {
      const report = previewMode
        ? { appVersion, checkedAt: new Date().toISOString(), overall: "ok", checks: [{ id: "preview", title: "预览模式", level: "ok", detail: "界面预览正常。" }], counts: { conversionPending: 0, conversionActive: 0, conversionWaitingMineru: 0, conversionFailed: 0, classificationPending: 0, classificationActive: 0, classificationFailed: 0, classificationOutdated: 0 } } as HealthReport
        : await invoke<HealthReport>("run_health_check");
      setHealthReport(report);
      setNotice({ kind: "success", message: report.overall === "ok" ? t("运行检查完成，所有项目正常。") : t("运行检查完成，请查看诊断结果。") });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    } finally {
      setCheckingHealth(false);
    }
  }

  async function copyDiagnostics() {
    setCopyingDiagnostics(true);
    try {
      const report = previewMode ? t("CPAH Docs 诊断信息\n版本: {version}\n预览模式", { version: appVersion }) : await invoke<string>("get_diagnostic_report");
      await navigator.clipboard.writeText(report);
      setNotice({ kind: "success", message: t("诊断信息已复制，凭据和完整路径已隐藏。") });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    } finally {
      setCopyingDiagnostics(false);
    }
  }

  async function togglePaused() {
    const requestedPaused = !settings.paused;
    setPausing(true);
    try {
      const saved = previewMode
        ? { ...settings, paused: requestedPaused }
        : await invoke<AppSettings>("set_paused", { paused: requestedPaused });
      setSettings((current) => ({ ...current, paused: saved.paused }));
      setPersistedSettings((current) => ({ ...current, paused: saved.paused }));
      if (!saved.paused) await refresh();
      setNotice({
        kind: "success",
        message: saved.paused
          ? t("转换已停止；目录监听仍会把新文件加入待执行，已提交的 MinerU 任务会正常完成。")
          : t("转换已开始；正在处理待执行队列。"),
      });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    } finally {
      setPausing(false);
    }
  }

  async function toggleMonitoringPaused() {
    const paused = !settings.monitoringPaused;
    setChangingMonitoringState(true);
    try {
      const saved = previewMode
        ? { ...settings, monitoringPaused: paused }
        : await invoke<AppSettings>("set_monitoring_paused", { paused });
      setSettings((current) => ({ ...current, monitoringPaused: saved.monitoringPaused }));
      setPersistedSettings((current) => ({ ...current, monitoringPaused: saved.monitoringPaused }));
      setNotice({
        kind: "success",
        message: saved.monitoringPaused
          ? t("全部目录已暂停监听；已有待执行任务不受影响。")
          : t("全部目录已开始监听；正在扫描并把发现的文件加入待执行。"),
      });
      if (!saved.monitoringPaused) await refresh();
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    } finally {
      setChangingMonitoringState(false);
    }
  }

  async function toggleClassificationPaused() {
    const paused = !settings.classificationPaused;
    setChangingClassificationState(true);
    try {
      const saved = previewMode
        ? { ...settings, classificationPaused: paused }
        : await invoke<AppSettings>("set_classification_paused", { paused });
      setSettings((current) => ({ ...current, classificationPaused: saved.classificationPaused }));
      setPersistedSettings((current) => ({ ...current, classificationPaused: saved.classificationPaused }));
      if (!saved.classificationPaused) await refresh();
      setNotice({
        kind: "success",
        message: saved.classificationPaused
          ? t("分类已停止；正在执行的 Agent 会正常完成。")
          : t("分类已开始；正在扫描遗漏文件并处理待分类任务。"),
      });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    } finally {
      setChangingClassificationState(false);
    }
  }

  async function openLocalPath(path: string) {
    try {
      if (!previewMode) await invoke("open_managed_path", { path });
    } catch (error) {
      setNotice({ kind: "error", message: errorMessage(error) });
    }
  }

  function changeQuery(value: string) {
    setQuery(value);
    if (value && activeView !== "tagging") setActiveView("tasks");
  }

  function selectTask(taskId: string) {
    setSelectedTaskId(taskId);
    if (window.innerWidth <= 1180) setInspectorOpen(true);
  }

  function selectTag(tagId: string) {
    setSelectedTagId(tagId);
    if (window.innerWidth <= 1180) setInspectorOpen(true);
  }

  function showTasks(taskId?: string) {
    if (taskId) setSelectedTaskId(taskId);
    setActiveView("tasks");
  }

  function openDirectorySetup() {
    if (settings.profiles.length === 0) {
      const profile = addProfile();
      setSelectedProfileId(profile.id);
    }
    setActiveView("directories");
  }

  const viewContent = activeView === "overview" ? (
    <OverviewView
      tasks={tasks}
      tagJobs={tagJobs}
      taskTotal={taskTotal}
      profiles={settings.profiles}
      persistedProfiles={persistedSettings.profiles}
      saveState={directorySaveState}
      monitoringPaused={settings.monitoringPaused}
      conversionPaused={settings.paused}
      classificationPaused={settings.classificationPaused}
      agentConfigured={settings.agent.configured}
      onOpenTasks={showTasks}
      onOpenDirectories={() => setActiveView("directories")}
      onOpenClassification={() => setActiveView("tagging")}
    />
  ) : activeView === "directories" ? (
    <DirectoriesView
      profiles={settings.profiles}
      persistedProfiles={persistedSettings.profiles}
      selectedId={selectedProfileId}
      onSelectedIdChange={setSelectedProfileId}
      saving={savingSettings}
      removingProfileId={removingProfileId}
      saveState={directorySaveState}
      saveError={autoSaveError}
      monitoringPaused={settings.monitoringPaused}
      changingMonitoringState={changingMonitoringState}
      onToggleMonitoringPaused={() => void toggleMonitoringPaused()}
      onAdd={addProfile}
      onPatch={patchProfile}
      onRemove={removeProfile}
      onChooseDirectory={(id, field) => void chooseDirectory(id, field)}
      onOpenDirectory={(path) => void openLocalPath(path)}
      onSave={() => void saveSettings(false)}
      agentConfigured={settings.agent.configured}
      onPreviewTagging={previewTagging}
      onApplyTagging={applyTagging}
      onOpenTagTasks={() => setActiveView("tagging")}
      onOpenSettings={() => setActiveView("settings")}
      enabledExtensions={persistedSettings.enabledExtensions}
      tasks={tasks}
      conversionPaused={settings.paused}
      classificationPaused={settings.classificationPaused}
      onFileAction={runFileAction}
    />
  ) : activeView === "settings" ? (
    <SettingsView
      appVersion={appVersion}
      theme={theme}
      onThemeChange={setTheme}
      mineruConfigured={settings.mineruConfigured}
      mineruBaseUrl={settings.mineruBaseUrl}
      token={token}
      onTokenChange={setToken}
      savingToken={savingToken}
      onSaveToken={() => void saveToken()}
      onOpenMineruTokenPage={() => void openMineruTokenPage()}
      agent={settings.agent}
      onSaveAgent={saveAgent}
      onTestAgent={testAgent}
      updateChannel={updateChannel}
      checkingUpdate={checkingUpdate}
      updateCheckResult={updateCheckResult}
      onUpdateChannelChange={(channel) => void changeUpdateChannel(channel)}
      onCheckForUpdates={() => void checkForUpdates({ silent: false, openDialog: true })}
      onOpenUpdateDialog={() => setUpdateDialogOpen(true)}
      onOpenManualDownload={() => void openManualUpdateDownload()}
    />
  ) : activeView === "tagging" ? (
    <TagTasksView
      jobs={tagJobs}
      total={tagJobTotal}
      profiles={settings.profiles}
      filter={tagFilter}
      onFilterChange={setTagFilter}
      query={query}
      selectedId={selectedTagId}
      onSelect={selectTag}
      retryingIds={retryingTagIds}
      onRetry={(ids) => void retryTags(ids)}
      onOpen={(path) => void openLocalPath(path)}
      onRefresh={() => void manualRefresh()}
      refreshing={refreshing}
      loading={loading}
      classificationPaused={settings.classificationPaused}
      agentConfigured={settings.agent.configured}
      changingClassificationState={changingClassificationState}
      onToggleClassificationPaused={() => void toggleClassificationPaused()}
      onOpenSettings={() => setActiveView("settings")}
      inspectorOpen={inspectorOpen}
      onCloseInspector={() => setInspectorOpen(false)}
    />
  ) : activeView === "formats" ? (
    <FormatsView
      mineruConfigured={settings.mineruConfigured}
      enabledExtensions={settings.enabledExtensions}
      saveState={directorySaveState}
      onToggleExtensions={toggleFormatExtensions}
      onOpenSettings={() => setActiveView("settings")}
    />
  ) : activeView === "help" ? (
    <HelpView
      hasProfiles={settings.profiles.length > 0}
      onStartSetup={openDirectorySetup}
      onOpenFormats={() => setActiveView("formats")}
      onOpenSettings={() => setActiveView("settings")}
      onOpenConversionTasks={() => setActiveView("tasks")}
      onOpenClassificationTasks={() => setActiveView("tagging")}
      healthReport={healthReport}
      appVersion={appVersion}
      checkingHealth={checkingHealth}
      copyingDiagnostics={copyingDiagnostics}
      onRunHealthCheck={() => void runHealthCheck()}
      onCopyDiagnostics={() => void copyDiagnostics()}
      onLoadProjectLicense={() => previewMode ? Promise.resolve(t("预览模式不载入许可证正文。")) : invoke<string>("get_project_license")}
      onLoadThirdPartyLicenses={() => previewMode ? Promise.resolve(t("预览模式不载入第三方许可证正文。")) : invoke<string>("get_third_party_licenses")}
    />
  ) : (
    <TaskWorkspace
      tasks={tasks}
      total={taskTotal}
      profiles={settings.profiles}
      filter={taskFilter}
      onFilterChange={setTaskFilter}
      query={query}
      selectedTaskId={selectedTaskId}
      onSelectTask={selectTask}
      inspectorOpen={inspectorOpen}
      onCloseInspector={() => setInspectorOpen(false)}
      retryingIds={retryingIds}
      onRetry={(task) => void retryTask(task)}
      onOpenResult={(path) => void openLocalPath(path)}
      onRefresh={() => void manualRefresh()}
      onRescan={() => void rescanProfiles()}
      rescanning={rescanning}
      onRetryFailed={() => void retryFailedTasks()}
      retryingFailed={retryingFailed}
      refreshing={refreshing}
      loading={loading}
      paused={settings.paused}
      pausing={pausing}
      onTogglePaused={() => void togglePaused()}
    />
  );

  return (
    <TooltipProvider>
      <AppShell
        activeView={activeView}
        onViewChange={(view) => { setActiveView(view); setInspectorOpen(false); }}
        taskCount={taskTotal}
        tagJobCount={tagJobTotal}
        pendingCount={counts.pending}
        activeCount={counts.active}
        enabledDirectories={counts.enabled}
        monitoringPaused={settings.monitoringPaused}
        loading={loading}
        loadError={loadError}
        connectionFailed={connectionFailed}
        onShowError={() => setDismissedLoadError("")}
        refreshing={refreshing}
        onRefresh={() => void manualRefresh()}
        query={query}
        onQueryChange={changeQuery}
        commandInputRef={commandInputRef}
        previewNativeBar={previewMode}
        availableUpdateVersion={updateCheckResult?.isUpdateAvailable ? updateCheckResult.latestRelease?.version ?? null : null}
        onOpenUpdateDialog={() => setUpdateDialogOpen(true)}
      >
        {viewContent}
      </AppShell>

      <UpdateDialog
        open={updateDialogOpen}
        appVersion={appVersion}
        channel={updateChannel}
        checking={checkingUpdate}
        downloading={downloadingUpdate}
        installing={installingUpdate}
        checkResult={updateCheckResult}
        progress={updateProgress}
        downloadResult={updateDownloadResult}
        protectedDirNotice={protectedDirNotice}
        errorText={updateError}
        onClose={closeUpdateDialog}
        onChannelChange={(channel) => void changeUpdateChannel(channel)}
        onCheckNow={() => void checkForUpdates({ silent: false, openDialog: true })}
        onStartDownload={() => void startUpdateDownload()}
        onCancelDownload={() => void cancelUpdateDownload()}
        onInstallAndRestart={() => void installDownloadedUpdate()}
        onOpenVerifiedFolder={() => void openVerifiedUpdateFolder()}
        onSkipVersion={() => void skipUpdateVersion()}
        onOpenManualDownload={() => void openManualUpdateDownload()}
      />

      {loadError && loadError !== dismissedLoadError && (
        <div role="alert" className="fixed bottom-4 left-1/2 z-50 flex w-[min(520px,calc(100vw-32px))] -translate-x-1/2 items-start gap-2 rounded-md border border-destructive/30 bg-card px-3 py-2 text-[11px] text-destructive shadow-lg">
          <AlertCircle className="mt-1.5 size-3.5 shrink-0" />
          <span className="max-h-36 min-w-0 flex-1 overflow-y-auto whitespace-pre-wrap break-words py-1 leading-5">{loadError}</span>
          <IconAction label={t("关闭错误提示")} size="icon-sm" className="shrink-0" onClick={() => setDismissedLoadError(loadError)}><X /></IconAction>
        </div>
      )}

      {notice && (
        <div
          role={notice.kind === "error" ? "alert" : "status"}
          aria-live={notice.kind === "error" ? "assertive" : "polite"}
          className={cn("fixed right-4 top-16 z-50 flex max-w-sm items-center gap-2 rounded-md border bg-card px-3 py-2 text-[11px] shadow-lg", notice.kind === "error" ? "border-destructive/30 text-destructive" : "border-success/30 text-foreground")}
        >
          {notice.kind === "error" ? <AlertCircle className="size-3.5 shrink-0" /> : <Check className="size-3.5 shrink-0 text-success" />}
          <span className="leading-5">{notice.message}</span>
          <IconAction label={t("关闭通知")} size="icon-sm" onClick={() => setNotice(null)}><X /></IconAction>
        </div>
      )}
    </TooltipProvider>
  );
}
