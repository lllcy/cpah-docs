import assert from "node:assert/strict";
import test from "node:test";
import {
  TRUNCATED_UNCERTAIN_MESSAGE_KEY,
  clampPercentage,
  createUpdateCheckCoordinator,
  formatBytes,
  formatSpeed,
  installerTypeLabelKey,
  isDownloadReadyToInstall,
  isTruncatedUncertainResult,
  isValidSha256Hex,
  parseReleaseNotesBlocks,
  resolveSettingsUpdateState,
  resolveUpdateDialogSummary,
  shouldAutoPromptUpdate,
} from "../src/update-model.ts";

test("formats bytes, speed, and clamped progress percentages accurately", () => {
  assert.equal(formatBytes(null), "—");
  assert.equal(formatBytes(-5), "—");
  assert.equal(formatBytes(512), "512 B");
  assert.equal(formatBytes(1536), "1.5 KB");
  assert.equal(formatBytes(10 * 1024 * 1024), "10.0 MB");
  assert.equal(formatBytes(1.5 * 1024 * 1024 * 1024), "1.50 GB");

  assert.equal(formatSpeed(0), "0 KB/s");
  assert.equal(formatSpeed(256 * 1024), "256.0 KB/s");
  assert.equal(formatSpeed(2.5 * 1024 * 1024), "2.5 MB/s");

  assert.equal(clampPercentage(null), null);
  assert.equal(clampPercentage(-10), 0);
  assert.equal(clampPercentage(42.5), 42.5);
  assert.equal(clampPercentage(125), 100);
});

test("maps installer types to localized user-friendly keys", () => {
  assert.equal(installerTypeLabelKey("portable_exe"), "便携程序包");
  assert.equal(installerTypeLabelKey("nsis"), "标准安装程序");
  assert.equal(installerTypeLabelKey("msi"), "MSI 安装包");
  assert.equal(installerTypeLabelKey("zip"), "压缩包");
  assert.equal(installerTypeLabelKey("dmg"), "macOS 磁盘镜像");
});

test("auto-prompt respects skipped versions unless update is mandatory or below minimum", () => {
  const base = {
    status: "success",
    sourceKind: "strapi",
    currentVersion: "1.5.5",
    channel: "stable",
    isUpdateAvailable: true,
    isMandatory: false,
    belowMinSupported: false,
    isSkipped: false,
    supportsInAppInstall: true,
    latestRelease: null,
    includedReleases: [],
    aggregatedReleaseNotes: "",
    manualDownloadUrl: "https://github.com/lllcy/cpah-docs/releases",
    checkedAt: "2026-08-20T00:00:00Z",
  };

  assert.equal(shouldAutoPromptUpdate(base), true);
  assert.equal(shouldAutoPromptUpdate({ ...base, isUpdateAvailable: false }), false);
  assert.equal(shouldAutoPromptUpdate({ ...base, isSkipped: true }), false);
  assert.equal(shouldAutoPromptUpdate({ ...base, isSkipped: true, isMandatory: true }), true);
  assert.equal(shouldAutoPromptUpdate({ ...base, isSkipped: true, belowMinSupported: true }), true);
  assert.equal(shouldAutoPromptUpdate({ ...base, status: "network_error" }), false);
});

test("parses aggregated multi-version markdown release notes into structured blocks", () => {
  const blocks = parseReleaseNotesBlocks(`
## v1.6.0 (2026-08-20)

- **Auto Update**: Added verified in-app updates.
* Improved startup performance.

## v1.5.6 (2026-08-12)

Fixed a PDF conversion edge case.
  `);

  assert.deepEqual(blocks, [
    { kind: "heading", text: "v1.6.0 (2026-08-20)" },
    { kind: "bullet", text: "**Auto Update**: Added verified in-app updates." },
    { kind: "bullet", text: "Improved startup performance." },
    { kind: "heading", text: "v1.5.6 (2026-08-12)" },
    { kind: "paragraph", text: "Fixed a PDF conversion edge case." },
  ]);
  assert.deepEqual(parseReleaseNotesBlocks(""), []);
});

test("manual check in flight skips 3s silent check and always resets checkingUpdate", async () => {
  const coordinator = createUpdateCheckCoordinator();
  let checkingUpdate = false;
  let appliedVersion = null;

  let resolveManual;
  const manualPromise = new Promise((resolve) => {
    resolveManual = resolve;
  });

  async function runCheck(silent, fetchFn) {
    const ticket = coordinator.beginCheck({ silent });
    if (!ticket) return "skipped";
    if (!silent) checkingUpdate = true;
    try {
      const version = await fetchFn();
      if (!coordinator.shouldApply(ticket)) return "discarded";
      appliedVersion = version;
      return "applied";
    } finally {
      if (coordinator.finishCheck(ticket)) {
        checkingUpdate = false;
      }
    }
  }

  // 1. User triggers manual check (in flight)
  const manualRun = runCheck(false, () => manualPromise);
  assert.equal(checkingUpdate, true);

  // 2. While manual check is running, the 3s startup silent timer fires
  const silentOutcome = await runCheck(true, async () => "1.5.9-silent");
  assert.equal(silentOutcome, "skipped");
  assert.equal(checkingUpdate, true);

  // 3. Manual check resolves -> result applied and checkingUpdate cleanly resets to false!
  resolveManual("1.6.0-manual");
  assert.equal(await manualRun, "applied");
  assert.equal(checkingUpdate, false);
  assert.equal(appliedVersion, "1.6.0-manual");
});

test("manual check supersedes in-flight silent check and channel invalidation resets state", async () => {
  const coordinator = createUpdateCheckCoordinator();
  let checkingUpdate = false;
  let applied = null;

  let resolveSilent;
  let resolveManual;
  const silentDeferred = new Promise((r) => { resolveSilent = r; });
  const manualDeferred = new Promise((r) => { resolveManual = r; });

  async function runCheck(silent, deferred) {
    const ticket = coordinator.beginCheck({ silent });
    if (!ticket) return "skipped";
    if (!silent) checkingUpdate = true;
    try {
      const val = await deferred;
      if (!coordinator.shouldApply(ticket)) return "discarded";
      applied = val;
      return "applied";
    } finally {
      if (coordinator.finishCheck(ticket)) checkingUpdate = false;
    }
  }

  const silentRun = runCheck(true, silentDeferred);
  const manualRun = runCheck(false, manualDeferred);
  assert.equal(checkingUpdate, true);

  // Silent finishes first -> discarded, checkingUpdate stays true
  resolveSilent("stale-silent");
  assert.equal(await silentRun, "discarded");
  assert.equal(checkingUpdate, true);
  assert.equal(applied, null);

  // Manual finishes second -> applied, checkingUpdate resets to false
  resolveManual("fresh-manual");
  assert.equal(await manualRun, "applied");
  assert.equal(checkingUpdate, false);
  assert.equal(applied, "fresh-manual");

  // Channel switch mid-flight invalidates late responses
  let resolveLate;
  const lateRun = runCheck(false, new Promise((r) => { resolveLate = r; }));
  assert.equal(checkingUpdate, true);
  coordinator.invalidate();
  checkingUpdate = false;
  resolveLate("late-after-switch");
  assert.equal(await lateRun, "discarded");
  assert.equal(checkingUpdate, false);
  assert.equal(applied, "fresh-manual");

  assert.equal(isValidSha256Hex("a".repeat(64)), true);
  assert.equal(isValidSha256Hex("not-a-sha"), false);
  assert.equal(isValidSha256Hex(null), false);
});

test("3s silent check skips whenever download, ready-to-install, or install is busy", async () => {
  const coordinator = createUpdateCheckCoordinator();
  let calls = 0;

  // Downloading / ready-to-install / installing -> silent check skips without issuing request.
  const skippedBusy = coordinator.beginCheck({ silent: true, busy: true });
  assert.equal(skippedBusy, null);
  assert.equal(calls, 0);

  // Manual check still proceeds normally even if busy flag wasn't blocking it.
  const manualTicket = coordinator.beginCheck({ silent: false, busy: false });
  assert.ok(manualTicket);
  calls += 1;
  assert.equal(coordinator.shouldApply(manualTicket), true);
  assert.equal(coordinator.finishCheck(manualTicket), true);

  // Once idle, silent check can proceed cleanly.
  const idleSilent = coordinator.beginCheck({ silent: true, busy: false });
  assert.ok(idleSilent);
  assert.equal(coordinator.shouldApply(idleSilent), true);
  assert.equal(calls, 1);
});

test("truncated uncertain status (no newer version & empty truncated page) never shows up-to-date or no-releases", () => {
  const truncatedNoNewer = {
    status: "truncated_uncertain",
    sourceKind: "strapi",
    currentVersion: "1.5.5",
    channel: "stable",
    isUpdateAvailable: false,
    isMandatory: false,
    belowMinSupported: false,
    isSkipped: false,
    supportsInAppInstall: false,
    historyTruncated: true,
    latestRelease: null,
    includedReleases: [],
    aggregatedReleaseNotes: "",
    manualDownloadUrl: "https://github.com/lllcy/cpah-docs/releases",
    errorMessage: TRUNCATED_UNCERTAIN_MESSAGE_KEY,
    checkedAt: "2026-12-15T00:00:00Z",
  };

  assert.equal(isTruncatedUncertainResult(truncatedNoNewer), true);
  assert.equal(shouldAutoPromptUpdate(truncatedNoNewer), false);

  const settingsState = resolveSettingsUpdateState(truncatedNoNewer);
  assert.equal(settingsState.badgeKind, "truncated_uncertain");
  assert.notEqual(settingsState.badgeKind, "up_to_date");
  assert.equal(settingsState.showOpenReleasesButton, true);
  assert.equal(settingsState.statusMessage, TRUNCATED_UNCERTAIN_MESSAGE_KEY);

  const dialogSummary = resolveUpdateDialogSummary(truncatedNoNewer, false);
  assert.equal(dialogSummary.isTruncatedUncertain, true);
  assert.equal(dialogSummary.showLatestVersionBlock, false);
  assert.equal(dialogSummary.headlineKey, "发布记录较多未能完整核对，请前往发布页确认");
  assert.equal(dialogSummary.emptyNotesKey, TRUNCATED_UNCERTAIN_MESSAGE_KEY);

  // Even if an upstream response had status="no_releases" or "success" with historyTruncated=true
  // and no newer version (e.g. empty/filtered truncated page), UI still prioritizes truncated_uncertain!
  for (const legacyStatus of ["no_releases", "success"]) {
    const fallbackTrunc = {
      ...truncatedNoNewer,
      status: legacyStatus,
      latestRelease:
        legacyStatus === "success"
          ? {
              version: "1.5.5",
              rawVersion: "v1.5.5",
              channel: "stable",
              releaseNotes: "",
              mandatory: false,
              installerType: "portable_exe",
            }
          : null,
    };
    assert.equal(isTruncatedUncertainResult(fallbackTrunc), true);
    const s = resolveSettingsUpdateState(fallbackTrunc);
    assert.equal(s.badgeKind, "truncated_uncertain");
    assert.equal(s.showOpenReleasesButton, true);
    const d = resolveUpdateDialogSummary(fallbackTrunc, false);
    assert.equal(d.isTruncatedUncertain, true);
    assert.equal(d.showLatestVersionBlock, false);
    assert.notEqual(d.headlineKey, "当前已是最新版本");
    assert.notEqual(d.headlineKey, "当前渠道暂无可用发布版本。");
  }

  // Non-truncated up-to-date and non-truncated no_releases remain accurate.
  const upToDate = {
    ...truncatedNoNewer,
    status: "success",
    historyTruncated: false,
    errorMessage: null,
  };
  assert.equal(resolveSettingsUpdateState(upToDate).badgeKind, "up_to_date");
  assert.equal(resolveUpdateDialogSummary(upToDate, false).headlineKey, "当前已是最新版本");

  const noReleases = {
    ...truncatedNoNewer,
    status: "no_releases",
    historyTruncated: false,
    errorMessage: "当前渠道暂无可用发布版本。",
  };
  assert.equal(resolveSettingsUpdateState(noReleases).badgeKind, "none");
  assert.equal(
    resolveUpdateDialogSummary(noReleases, false).headlineKey,
    "当前渠道暂无可用发布版本。",
  );
});

test("isDownloadReadyToInstall enforces installerType and fileSize matching", () => {
  const sha = "a".repeat(64);
  const check = {
    status: "success",
    sourceKind: "strapi",
    currentVersion: "1.5.5",
    channel: "stable",
    isUpdateAvailable: true,
    isMandatory: false,
    belowMinSupported: false,
    isSkipped: false,
    supportsInAppInstall: true,
    historyTruncated: false,
    latestRelease: {
      version: "1.6.0",
      rawVersion: "1.6.0",
      channel: "stable",
      releaseNotes: "notes",
      sha256: sha,
      fileSize: 4096,
      mandatory: false,
      installerType: "portable_exe",
    },
    includedReleases: [],
    aggregatedReleaseNotes: "notes",
    manualDownloadUrl: "https://github.com/lllcy/cpah-docs/releases",
    checkedAt: "2026-12-15T00:00:00Z",
  };
  const dl = {
    status: "succeeded",
    channel: "stable",
    version: "1.6.0",
    installerType: "portable_exe",
    fileSize: 4096,
    verifiedSha256: sha,
    usedFallback: false,
  };

  assert.equal(isDownloadReadyToInstall(check, dl, "stable", false), true);
  assert.equal(
    isDownloadReadyToInstall(
      { ...check, latestRelease: { ...check.latestRelease, installerType: "nsis" } },
      dl,
      "stable",
      false,
    ),
    false,
  );
  assert.equal(
    isDownloadReadyToInstall(
      { ...check, latestRelease: { ...check.latestRelease, fileSize: 8192 } },
      dl,
      "stable",
      false,
    ),
    false,
  );
});
