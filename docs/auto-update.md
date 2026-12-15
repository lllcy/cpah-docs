# Auto-Update Architecture & Release Manifest

CPAH Docs includes a built-in auto-update engine with two clean metadata modes, strict SHA-256 verification, and a local release manifest generator.

## Update Metadata Modes

1. **Open-source default (GitHub Releases API)**
   - When built without a custom endpoint, CPAH Docs checks public GitHub Releases (`https://api.github.com/repos/lllcy/cpah-docs/releases`).
   - Stable channel ignores pre-releases; preview channel includes pre-releases.
   - Automatically matches `SHA256SUMS.txt` published alongside release assets so in-app downloads remain cryptographically verified.

2. **Custom Strapi v4 / v5 Endpoint (compile-time injection)**
   - Set `CPAH_UPDATE_ENDPOINT` at build time (captured via `option_env!("CPAH_UPDATE_ENDPOINT")`) to point branded distributions at a Strapi v4 or v5 release feed.
   - For local testing, `CPAH_UPDATE_ENDPOINT` may also be provided as a runtime environment variable (HTTPS required; `http://127.0.0.1` / `localhost` permitted only for local loopback tests).
   - Query format (paginated, bounded up to 10 pages):
     ```
     GET <CPAH_UPDATE_ENDPOINT>?filters[channel][$eq]=<channel>&sort[0]=publishedAt:desc&pagination[page]=<page>&pagination[pageSize]=25
     ```
   - Supports both Strapi v4 (`data[].attributes`) and Strapi v5 (`data[]` flat fields), SemVer 2.0 ordering across all fetched pages regardless of `publishedAt`, multi-version changelog aggregation, `mandatory` and `minSupportedVersion` inheritance across intermediate releases, primary/fallback download URLs, and mandatory SHA-256 verification.

### Strapi Release Entry Fields

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `version` | string | Yes | SemVer 2.0 version (e.g. `1.6.0` or `1.6.0-preview1`) |
| `channel` | enum (`stable`, `preview`) | Yes | Release channel |
| `releaseDate` | string (`YYYY-MM-DD`) | No | Human-readable release date |
| `releaseNotes` | text / Markdown | No | Release notes (aggregated across skipped versions) |
| `downloadUrl` | string (HTTPS) | Yes | Primary download URL |
| `fallbackUrl` | string (HTTPS) | No | Backup download URL or release page |
| `sha256` | string (64 hex) | Yes | Lowercase SHA-256 digest verified before installation |
| `fileSize` | biginteger / integer | No | Exact file size in bytes (accepts JSON string or integer) |
| `mandatory` | boolean | No | Marks update as important / non-skippable |
| `minSupportedVersion` | string (SemVer 2.0) | No | Clients below this version treat the update as mandatory |
| `installerType` | enum (`portable_exe`, `nsis`, `msi`, `zip`, `dmg`) | No | Inferred from filename if omitted |

## Security Guarantees

- **HTTPS-only hop-by-hop transfers, `.no_proxy()`, and DNS pinning**: Metadata, checksum files, and package downloads disable ambient environment proxies (`.no_proxy()`), manually validate every redirect hop for HTTPS, and resolve DNS to reject private, loopback, link-local, and CGNAT IPs before pinning socket addresses (loopback HTTP is permitted only when the configured update endpoint itself is loopback).
- **Mandatory SHA-256 & header checks**: Rejects HTML/JSON/plain-text error responses, validates executable/installer magic bytes (`MZ` / OLE / `PK`), rejects invalid/zero file sizes, writes to exclusively created random staging paths, and deletes temporary files immediately on any SHA-256 mismatch or cancellation.
- **Pagination truncation safety**: If release pagination reaches the bounded page limit without finding a newer version (including empty or all-filtered pages), the updater returns `truncated_uncertain` instead of `success` or `no_releases`, and both Settings and the update dialog prompt the user to verify on the releases page rather than falsely claiming up-to-date.
- **Pure-Rust portable handoff, inherited-pipe auth, `FILE_SHARE_READ` locking, `ReplaceFileW`, and rollback boundary**: Windows-only portable helper (`--apply-portable-update`) and new-app readiness (`--update-verify-ready`) CLI entrypoints are strictly gated with `#[cfg(windows)]` (completely disabled in non-Windows production builds). Re-verifies the full 6-tuple `(channel, version, sha256, downloadUrl, installerType, fileSize)` under an exclusive install freeze (which stays locked until process exit once committed), seals and drains the SQLite pool (closing handles before decrementing active counts, checking `wal_checkpoint(TRUNCATE)` `busy` status, and returning sanitized errors on any non-`busy` SQLite/checkpoint failure) with epoch-guarded recovery, and hands off portable updates to the built-in Rust helper (zero generated `.ps1` scripts, zero CLI secrets/paths) inside an isolated, session-authenticated handoff directory (`cpah-docs-updater-handoff/session-<id>`). The parent holds a deny-write/deny-delete `FILE_SHARE_READ` handle across helper SHA-256 verification and `Command::spawn()`, then delivers `(target_identity, parent_pid, run_id, session_root, expected_sha256, staged_path, backup_path)` over inherited anonymous pipes (`stdin`/`stdout`). The helper enforces `FILE_TYPE_PIPE` stdio, explicitly rejects `PID 0` and non-live or mismatched OS parent processes, runs mandatory self-identity SHA-256 verification before any file write or cleanup, handles Win32 `ReplaceFileW` `1176`/`1177` without blind retry, holds a `FILE_SHARE_READ` lock handle across post-replace target SHA-256 verification and new-process `Command::spawn()`, and confirms new-process readiness (`--update-verify-ready`) over inherited anonymous pipes before deleting `.cpah-old-<id>.bak`. Before any rollback overwrite, the helper pre-verifies that `.cpah-old-<id>.bak` exists, is non-reparse, and matches the pre-replace target SHA-256, then post-verifies the restored target. **Rollback failure boundary**: if the `.bak` backup is missing, corrupted, or reparse-tainted before restore, if atomic rollback (`ReplaceFileW`/rename) fails due to external file locks or I/O errors, or if post-rollback SHA-256 verification fails, the helper aborts without overwriting the target with a corrupted backup, writes a structured diagnostic status file (`helper-status.txt`, validated against corruption/truncation and matching `runId` and consumed/cleaned on next startup) inside the isolated session directory, and leaves manual re-download/replacement required. If the portable binary lives in a non-writable protected directory, pre-flight aborts cleanly without elevation or shutdown and offers opening the verified download folder for manual replacement.
- **NSIS & MSI installer safety**: NSIS `.exe` installers are re-verified under a `FILE_SHARE_READ` handle held across `Command::spawn()`. MSI `.msi` packages are downloaded and SHA-256 verified in-app, then safely handed off to manual installation (`manual_msi_install`, offering to open the verified download folder without auto-invoking `msiexec.exe` or shutting down the app, eliminating any `msiexec` unlock-to-open TOCTOU window or unnecessary elevation surface).
- **Non-Windows platforms**: Gracefully opens the verified HTTPS release/download page in the default browser.

## Generating a Local Release Manifest

After building a release artifact (e.g. `npm run release:windows`), run:

```powershell
.\scripts\Generate-ReleaseManifest.ps1 -Channel stable
```

Use `-DryRun` to verify the artifact and preview the manifest JSON without writing to disk. External release-publishing tooling can read the resulting `release/CPAH-Docs-v<version>-release-manifest.json` directly.
