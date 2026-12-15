<#
.SYNOPSIS
    Generates a verified release-manifest.json for a locally built CPAH Docs artifact.

.DESCRIPTION
    Reads a locally built CPAH Docs artifact (such as release\CPAH-Docs-v<version>-windows-x64.exe
    produced by scripts/release.ps1, or an explicit CPAH-Docs NSIS .exe / .msi / .zip / .dmg via -ArtifactPath),
    strictly verifies product naming, exact version match, and uniqueness, checks file header magic bytes,
    computes exact byte size and SHA-256 digest, resolves release notes, guards against output path
    collisions (including symlink/hardlink aliases and project config files), and atomically writes a
    standardized JSON manifest (CPAH-Docs-v<version>-release-manifest.json) for external distribution tools.

    This script performs no network requests and contains no credentials or private server URLs.

.EXAMPLE
    .\scripts\Generate-ReleaseManifest.ps1 -DryRun
    Validates the built artifact in release\ and prints the manifest JSON without writing a file.

.EXAMPLE
    .\scripts\Generate-ReleaseManifest.ps1 -Channel stable -FallbackUrl "https://github.com/lllcy/cpah-docs/releases/download/v1.5.5/CPAH-Docs-v1.5.5-windows-x64.exe"
    Generates release\CPAH-Docs-v1.5.5-release-manifest.json using docs\releases\v1.5.5.md as release notes.

.EXAMPLE
    .\scripts\Generate-ReleaseManifest.ps1 -ArtifactPath "release\CPAH-Docs-v1.5.5-windows-x64.exe" -Mandatory -MinSupportedVersion "1.5.0"
    Generates a manifest marked as mandatory with a minimum supported version.
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [string]$Channel = '',
    [string]$ArtifactPath = '',
    [string]$ReleaseDir = '',
    [string]$OutputPath = '',
    [string]$InstallerType = '',
    [string]$ReleaseNotes = '',
    [string]$ReleaseNotesFile = '',
    [switch]$Mandatory,
    [string]$MinSupportedVersion = '',
    [string]$FallbackUrl = '',
    [switch]$SkipVersionCheck,
    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$projectRoot = (Resolve-Path (Split-Path -Parent $PSScriptRoot)).Path
$packageJsonPath = Join-Path $projectRoot 'package.json'
$cargoTomlPath = Join-Path $projectRoot 'src-tauri\Cargo.toml'
$tauriConfigPath = Join-Path $projectRoot 'src-tauri\tauri.conf.json'
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)

# Win32 helper for resolving true final filesystem paths and FileID (catches symlinks & hardlinks).
if (-not ('CpahFileIdentity' -as [type])) {
    Add-Type -TypeDefinition @"
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

public static class CpahFileIdentity
{
    [StructLayout(LayoutKind.Sequential)]
    private struct BY_HANDLE_FILE_INFORMATION
    {
        public uint FileAttributes;
        public System.Runtime.InteropServices.ComTypes.FILETIME CreationTime;
        public System.Runtime.InteropServices.ComTypes.FILETIME LastAccessTime;
        public System.Runtime.InteropServices.ComTypes.FILETIME LastWriteTime;
        public uint VolumeSerialNumber;
        public uint FileSizeHigh;
        public uint FileSizeLow;
        public uint NumberOfLinks;
        public uint FileIndexHigh;
        public uint FileIndexLow;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetFileInformationByHandle(SafeFileHandle hFile, out BY_HANDLE_FILE_INFORMATION lpFileInformation);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern uint GetFinalPathNameByHandle(SafeFileHandle hFile, StringBuilder lpszFilePath, uint cchFilePath, uint dwFlags);

    public static string TryGetFileIdKey(string path)
    {
        try
        {
            if (string.IsNullOrWhiteSpace(path) || !File.Exists(path)) return "";
            using (var fs = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
            {
                BY_HANDLE_FILE_INFORMATION info;
                if (GetFileInformationByHandle(fs.SafeFileHandle, out info))
                {
                    return info.VolumeSerialNumber.ToString("X8") + ":" + info.FileIndexHigh.ToString("X8") + ":" + info.FileIndexLow.ToString("X8");
                }
            }
        }
        catch { }
        return "";
    }

    public static string TryGetFinalPath(string path)
    {
        try
        {
            if (string.IsNullOrWhiteSpace(path) || !File.Exists(path)) return "";
            using (var fs = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
            {
                var sb = new StringBuilder(1024);
                uint len = GetFinalPathNameByHandle(fs.SafeFileHandle, sb, (uint)sb.Capacity, 0);
                if (len > 0 && len < sb.Capacity)
                {
                    string finalPath = sb.ToString();
                    if (finalPath.StartsWith("\\\\?\\", StringComparison.Ordinal))
                    {
                        finalPath = finalPath.Substring(4);
                    }
                    return finalPath.TrimEnd('\\', '/');
                }
            }
        }
        catch { }
        return "";
    }
}
"@
}

function Test-SemVer2 {
    param([string]$Value)
    if ([string]::IsNullOrWhiteSpace($Value)) {
        return $false
    }
    $trimmed = $Value.Trim()
    if ($trimmed.StartsWith('v', [StringComparison]::OrdinalIgnoreCase)) {
        $trimmed = $trimmed.Substring(1)
    }
    return $trimmed -cmatch '^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*)?(?:\+[0-9a-zA-Z-]+(?:\.[0-9a-zA-Z-]+)*)?$'
}

function Match-CpahDocsArtifactFileName {
    param(
        [string]$FileName,
        [string]$ExpectedVersion
    )
    if ([string]::IsNullOrWhiteSpace($FileName) -or [string]::IsNullOrWhiteSpace($ExpectedVersion)) {
        return $null
    }
    $ver = [regex]::Escape($ExpectedVersion)
    # Full-filename anchored whitelist regexes matching exact CPAH Docs main release artifacts only.
    # Supports portable single-file binaries (scripts/release.ps1) and actual Tauri CLI 2.11.4
    # Windows NSIS / MSI outputs (productName "CPAH Docs" with space or hyphen).
    # Rejects auxiliary/helper binaries such as CPAH-Docs-helper-v1.5.5-windows-x64.exe.
    $rules = @(
        @{ Pattern = "^(?i)CPAH-Docs-v(?-i:$ver)(?i)-windows-(?<arch>x64|x86_64|amd64|arm64)\.exe$"; Type = 'portable_exe'; Platform = 'windows' },
        @{ Pattern = "^(?i)CPAH(?: |-)Docs_(?-i:$ver)(?i)_(?<arch>x64|x86_64|amd64|arm64)-setup\.exe$"; Type = 'nsis'; Platform = 'windows' },
        @{ Pattern = "^(?i)CPAH-Docs-v(?-i:$ver)(?i)-windows-(?<arch>x64|x86_64|amd64|arm64)-setup\.exe$"; Type = 'nsis'; Platform = 'windows' },
        @{ Pattern = "^(?i)CPAH(?: |-)Docs_(?-i:$ver)(?i)_(?<arch>x64|x86_64|amd64|arm64)(?:_[A-Za-z]{2,3}(?:-[A-Za-z0-9]{2,4})?)?\.msi$"; Type = 'msi'; Platform = 'windows' },
        @{ Pattern = "^(?i)CPAH-Docs-v(?-i:$ver)(?i)-windows-(?<arch>x64|x86_64|amd64|arm64)\.msi$"; Type = 'msi'; Platform = 'windows' },
        @{ Pattern = "^(?i)CPAH-Docs-v(?-i:$ver)(?i)-windows-(?<arch>x64|x86_64|amd64|arm64)\.zip$"; Type = 'zip'; Platform = 'windows' },
        @{ Pattern = "^(?i)CPAH-Docs-v(?-i:$ver)(?i)-macos-(?<arch>universal|arm64|x64)\.dmg$"; Type = 'dmg'; Platform = 'macos' }
    )
    foreach ($rule in $rules) {
        $m = [regex]::Match($FileName, $rule.Pattern)
        if ($m.Success) {
            $rawArch = $m.Groups['arch'].Value.ToLowerInvariant()
            $normArch = if ($rawArch -in @('x86_64', 'amd64')) { 'x64' } else { $rawArch }
            return [pscustomobject]@{
                InstallerType = $rule.Type
                Platform      = $rule.Platform
                Arch          = $normArch
            }
        }
    }
    return $null
}

function Normalize-ComparablePath {
    param([string]$Path)
    if ([string]::IsNullOrWhiteSpace($Path)) {
        return ''
    }
    $full = [IO.Path]::GetFullPath($Path).TrimEnd('\', '/')
    if (Test-Path -LiteralPath $full -PathType Leaf) {
        $final = [CpahFileIdentity]::TryGetFinalPath($full)
        if (-not [string]::IsNullOrWhiteSpace($final)) {
            return $final
        }
    }
    $parent = Split-Path -Parent $full
    $leaf = Split-Path -Leaf $full
    if (-not [string]::IsNullOrWhiteSpace($parent) -and (Test-Path -LiteralPath $parent -PathType Container)) {
        try {
            $resolvedParent = (Resolve-Path -LiteralPath $parent).Path.TrimEnd('\', '/')
            return (Join-Path $resolvedParent $leaf).TrimEnd('\', '/')
        } catch { }
    }
    return $full
}

function Assert-SafeOutputPath {
    param(
        [string]$CandidateOutput,
        [string]$ArtifactInput,
        [string]$NotesInput
    )

    if ([string]::IsNullOrWhiteSpace($CandidateOutput)) {
        throw 'OutputPath cannot be empty.'
    }

    $leafName = [IO.Path]::GetFileName($CandidateOutput)
    $ext = [IO.Path]::GetExtension($leafName)
    if ($ext -ine '.json') {
        throw "Refusing -OutputPath '$CandidateOutput': manifest output must use a .json extension."
    }

    # Block well-known project config files and require explicit manifest naming (*manifest*.json or *-release.json).
    $forbiddenNames = @(
        'package.json',
        'package-lock.json',
        'tsconfig.json',
        'tsconfig.node.json',
        'components.json',
        'tauri.conf.json',
        'default.json',
        'manifest.json',
        'en.json',
        'settings.json'
    )
    if ($forbiddenNames -contains $leafName.ToLowerInvariant()) {
        throw "Refusing to overwrite project or configuration JSON file '$leafName' via -OutputPath."
    }
    if (-not ($leafName -imatch 'release-manifest\.json$' -or $leafName -imatch 'manifest.*\.json$' -or $leafName -imatch '-release\.json$')) {
        throw "Refusing -OutputPath '$CandidateOutput': filename must follow release manifest naming (e.g. CPAH-Docs-v<version>-release-manifest.json)."
    }

    if ((Test-Path -LiteralPath $CandidateOutput) -and (((Get-Item -LiteralPath $CandidateOutput -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
        throw "Refusing to write to a symlink or reparse point at -OutputPath: '$CandidateOutput'"
    }

    $normOut = Normalize-ComparablePath -Path $CandidateOutput
    $outFileId = [CpahFileIdentity]::TryGetFileIdKey($CandidateOutput)

    foreach ($pair in @(
        @{ Path = $ArtifactInput; Label = 'input artifact (-ArtifactPath)' },
        @{ Path = $NotesInput; Label = 'release notes file (-ReleaseNotesFile)' }
    )) {
        if ([string]::IsNullOrWhiteSpace($pair.Path)) { continue }
        $normIn = Normalize-ComparablePath -Path $pair.Path
        if ($normOut -ieq $normIn) {
            throw "Refusing to overwrite $($pair.Label) with -OutputPath: '$CandidateOutput'"
        }
        $inFileId = [CpahFileIdentity]::TryGetFileIdKey($pair.Path)
        if (-not [string]::IsNullOrWhiteSpace($outFileId) -and -not [string]::IsNullOrWhiteSpace($inFileId) -and ($outFileId -ceq $inFileId)) {
            throw "Refusing to overwrite $($pair.Label) (same underlying file / hardlink or symlink alias) with -OutputPath: '$CandidateOutput'"
        }
    }
}

function Get-FileSha256Hex {
    param([string]$Path)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $stream = [IO.File]::OpenRead($Path)
        try {
            $hashBytes = $sha.ComputeHash($stream)
            return ([BitConverter]::ToString($hashBytes)).Replace('-', '').ToLowerInvariant()
        } finally {
            $stream.Dispose()
        }
    } finally {
        $sha.Dispose()
    }
}

function Resolve-InstallerType {
    param(
        [string]$ExplicitType,
        [string]$FileName
    )

    if (-not [string]::IsNullOrWhiteSpace($ExplicitType)) {
        $normalized = $ExplicitType.Trim().ToLowerInvariant()
        if ($normalized -in @('portable_exe', 'nsis', 'msi', 'zip', 'dmg')) {
            return $normalized
        }
        throw "Unsupported -InstallerType '$ExplicitType'. Expected one of: portable_exe, nsis, msi, zip, dmg."
    }

    $lower = $FileName.ToLowerInvariant()
    if ($lower.EndsWith('.msi')) { return 'msi' }
    if ($lower.EndsWith('.zip')) { return 'zip' }
    if ($lower.EndsWith('.dmg')) { return 'dmg' }
    if ($lower.EndsWith('.exe')) {
        if ($lower.Contains('setup') -or $lower.Contains('installer')) {
            return 'nsis'
        }
        return 'portable_exe'
    }
    throw "Cannot infer installerType from artifact filename '$FileName'. Pass -InstallerType explicitly."
}

function Assert-ArtifactMagicHeader {
    param(
        [string]$Path,
        [string]$Type
    )

    $stream = [IO.File]::OpenRead($Path)
    try {
        $header = New-Object byte[] 8
        $read = $stream.Read($header, 0, $header.Length)
        switch ($Type) {
            { $_ -in @('portable_exe', 'nsis') } {
                if ($read -lt 2 -or $header[0] -ne 0x4D -or $header[1] -ne 0x5A) {
                    throw "Artifact does not have a valid Windows PE (MZ) header: $Path"
                }
            }
            'msi' {
                $ole = [byte[]]@(0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1)
                if ($read -lt 8) {
                    throw "Artifact is too small to be a valid MSI package: $Path"
                }
                for ($i = 0; $i -lt 8; $i++) {
                    if ($header[$i] -ne $ole[$i]) {
                        throw "Artifact does not have a valid OLE/MSI header: $Path"
                    }
                }
            }
            'zip' {
                if ($read -lt 2 -or $header[0] -ne 0x50 -or $header[1] -ne 0x4B) {
                    throw "Artifact does not have a valid ZIP (PK) header: $Path"
                }
            }
            'dmg' {
                if ($read -lt 1) {
                    throw "Artifact is empty: $Path"
                }
            }
        }
    } finally {
        $stream.Dispose()
    }
}

function Get-PeMachineInfo {
    param([string]$Path)
    $stream = [IO.File]::OpenRead($Path)
    try {
        if ($stream.Length -lt 64) {
            throw "Artifact '$Path' is too small to contain a valid Windows PE header."
        }
        $reader = New-Object IO.BinaryReader($stream)
        $stream.Position = 0x3C
        $peOffset = $reader.ReadInt32()
        if ($peOffset -lt 64 -or ($peOffset + 6) -gt $stream.Length) {
            throw "Artifact '$Path' has an invalid PE header offset ($peOffset)."
        }
        $stream.Position = $peOffset
        $signature = $reader.ReadUInt32()
        if ($signature -ne 0x00004550) {
            throw "Artifact '$Path' does not have a valid PE signature at offset $peOffset."
        }
        $machine = $reader.ReadUInt16()
        $archName = switch ($machine) {
            0x8664 { 'x64' }
            0xAA64 { 'arm64' }
            0x014C { 'x86' }
            default { 'unknown' }
        }
        return [pscustomobject]@{
            Machine    = $machine
            MachineHex = ('0x{0:X4}' -f $machine)
            Arch       = $archName
        }
    } finally {
        $stream.Dispose()
    }
}

function Assert-PortablePeArchitectureMatchesFilename {
    param(
        [string]$Path,
        [string]$FileName,
        [string]$ExpectedArch
    )
    $peInfo = Get-PeMachineInfo -Path $Path
    $expectedMachineHex = switch ($ExpectedArch) {
        'x64' { '0x8664' }
        'arm64' { '0xAA64' }
        default { throw "Unsupported Windows portable PE architecture '$ExpectedArch' in filename '$FileName'." }
    }
    if ($peInfo.Arch -cne $ExpectedArch) {
        throw "PE header Machine mismatch for portable binary '$FileName': filename declares '$ExpectedArch' (expected Machine $expectedMachineHex), but PE header Machine is $($peInfo.MachineHex) ('$($peInfo.Arch)')."
    }
    return $peInfo.Arch
}

function Assert-NsisPeHeaderCompatible {
    param(
        [string]$Path,
        [string]$FileName,
        [string]$TargetAppArch
    )
    $peInfo = Get-PeMachineInfo -Path $Path
    $allowedMachines = switch ($TargetAppArch) {
        'x64' { @('x86', 'x64') }     # Standard Tauri NSIS 32-bit x86 stub (0x014C) or native x64 PE (0x8664)
        'arm64' { @('x86', 'arm64') } # Standard Tauri NSIS 32-bit x86 stub (0x014C) or native arm64 PE (0xAA64)
        default { throw "Unsupported Windows NSIS target architecture '$TargetAppArch' in filename '$FileName'." }
    }
    if ($allowedMachines -notcontains $peInfo.Arch) {
        throw "NSIS PE header Machine mismatch for '$FileName': target app architecture '$TargetAppArch' allows NSIS x86 bootstrapper (0x014C) or native $TargetAppArch PE, but PE header Machine is $($peInfo.MachineHex) ('$($peInfo.Arch)')."
    }
    # Manifest arch records the packaged application target architecture (not the 32-bit NSIS stub).
    return $TargetAppArch
}

# 1. Resolve version and check repo consistency
$packageVersion = ([string](Get-Content -LiteralPath $packageJsonPath -Raw -Encoding UTF8 | ConvertFrom-Json).version).Trim()
if ([string]::IsNullOrWhiteSpace($Version)) {
    $Version = $packageVersion
}
$Version = $Version.Trim().TrimStart('v', 'V')
if (-not (Test-SemVer2 -Value $Version)) {
    throw "Invalid SemVer 2.0 version: '$Version'"
}

if (-not $SkipVersionCheck.IsPresent) {
    $tauriVersion = ([string](Get-Content -LiteralPath $tauriConfigPath -Raw -Encoding UTF8 | ConvertFrom-Json).version).Trim()
    $cargoContent = Get-Content -LiteralPath $cargoTomlPath -Raw -Encoding UTF8
    $cargoMatch = [regex]::Match($cargoContent, '(?ms)^\[package\].*?^version\s*=\s*"([^"]+)"')
    if (-not $cargoMatch.Success) {
        throw 'Cannot read package.version from src-tauri/Cargo.toml'
    }
    $cargoVersion = $cargoMatch.Groups[1].Value.Trim()
    if (($packageVersion -cne $cargoVersion) -or ($packageVersion -cne $tauriVersion)) {
        throw "Version mismatch: package.json=$packageVersion, Cargo.toml=$cargoVersion, tauri.conf.json=$tauriVersion"
    }
    if ($Version -cne $packageVersion) {
        throw "Requested -Version '$Version' does not match repository version '$packageVersion'. Pass -SkipVersionCheck to override intentionally."
    }
}

if (-not [string]::IsNullOrWhiteSpace($MinSupportedVersion)) {
    $MinSupportedVersion = $MinSupportedVersion.Trim().TrimStart('v', 'V')
    if (-not (Test-SemVer2 -Value $MinSupportedVersion)) {
        throw "Invalid SemVer 2.0 -MinSupportedVersion: '$MinSupportedVersion'"
    }
}

if ([string]::IsNullOrWhiteSpace($Channel)) {
    $Channel = if ($Version -like '*-*') { 'preview' } else { 'stable' }
} else {
    $Channel = $Channel.Trim().ToLowerInvariant()
    if ($Channel -ne 'stable' -and $Channel -ne 'preview') {
        throw "Unsupported -Channel '$Channel'. Expected 'stable' or 'preview'."
    }
}

if ([string]::IsNullOrWhiteSpace($ReleaseDir)) {
    $ReleaseDir = Join-Path $projectRoot 'release'
} else {
    $ReleaseDir = [IO.Path]::GetFullPath($ReleaseDir)
}

# 2. Resolve built artifact using strict full-filename whitelist matching exact product, version, and uniqueness
if ([string]::IsNullOrWhiteSpace($ArtifactPath)) {
    if (-not (Test-Path -LiteralPath $ReleaseDir -PathType Container)) {
        throw "Release directory not found: $ReleaseDir. Build first with scripts/release.ps1 or pass -ArtifactPath."
    }
    $candidates = @(
        Get-ChildItem -LiteralPath $ReleaseDir -File -ErrorAction SilentlyContinue |
            Where-Object {
                ($_.Extension -ieq '.exe' -or $_.Extension -ieq '.msi') -and
                ($null -ne (Match-CpahDocsArtifactFileName -FileName $_.Name -ExpectedVersion $Version))
            } |
            Sort-Object Name
    )
    if ($candidates.Count -eq 0) {
        throw "No CPAH-Docs release artifact matching exact version '$Version' found in $ReleaseDir. Run scripts/release.ps1 or pass -ArtifactPath."
    }
    if ($candidates.Count -gt 1) {
        $names = ($candidates | ForEach-Object { $_.Name }) -join ', '
        throw "Multiple CPAH-Docs release artifacts match version '$Version' in $ReleaseDir ($names). Pass -ArtifactPath explicitly to disambiguate."
    }
    $ArtifactPath = $candidates[0].FullName
} else {
    $ArtifactPath = [IO.Path]::GetFullPath($ArtifactPath)
}

if (-not (Test-Path -LiteralPath $ArtifactPath -PathType Leaf)) {
    throw "Artifact file not found: $ArtifactPath"
}

$artifactItem = Get-Item -LiteralPath $ArtifactPath
if ([long]$artifactItem.Length -le 0) {
    throw "Artifact file is empty: $ArtifactPath"
}

# Enforce full-filename whitelist even when -ArtifactPath is explicitly supplied.
$artifactMatch = Match-CpahDocsArtifactFileName -FileName $artifactItem.Name -ExpectedVersion $Version
if ($null -eq $artifactMatch) {
    throw "Refusing artifact '$($artifactItem.Name)': filename must strictly match the CPAH-Docs main release naming whitelist for exact version '$Version' (e.g. CPAH-Docs-v$Version-windows-x64.exe)."
}

$resolvedInstallerType = Resolve-InstallerType -ExplicitType $InstallerType -FileName $artifactItem.Name
if ($resolvedInstallerType -ne $artifactMatch.InstallerType) {
    throw "Explicit -InstallerType '$resolvedInstallerType' does not match artifact filename '$($artifactItem.Name)' (expected '$($artifactMatch.InstallerType)')."
}
Assert-ArtifactMagicHeader -Path $ArtifactPath -Type $resolvedInstallerType

$platform = $artifactMatch.Platform
$arch = switch ($resolvedInstallerType) {
    'portable_exe' {
        Assert-PortablePeArchitectureMatchesFilename -Path $ArtifactPath -FileName $artifactItem.Name -ExpectedArch $artifactMatch.Arch
    }
    'nsis' {
        Assert-NsisPeHeaderCompatible -Path $ArtifactPath -FileName $artifactItem.Name -TargetAppArch $artifactMatch.Arch
    }
    default {
        $artifactMatch.Arch
    }
}

$sha256 = Get-FileSha256Hex -Path $ArtifactPath
$fileSize = [long]$artifactItem.Length

# 3. Resolve release notes (explicit string -> explicit file -> docs/releases/v<Version>.md)
$resolvedNotesPath = ''
if (-not [string]::IsNullOrWhiteSpace($ReleaseNotesFile)) {
    $resolvedNotesPath = [IO.Path]::GetFullPath($ReleaseNotesFile)
    if (-not (Test-Path -LiteralPath $resolvedNotesPath -PathType Leaf)) {
        throw "Release notes file not found: $resolvedNotesPath"
    }
    $ReleaseNotes = Get-Content -LiteralPath $resolvedNotesPath -Raw -Encoding UTF8
} elseif ([string]::IsNullOrWhiteSpace($ReleaseNotes)) {
    $defaultNotesPath = Join-Path $projectRoot ("docs\releases\v$Version.md")
    if (Test-Path -LiteralPath $defaultNotesPath -PathType Leaf) {
        $resolvedNotesPath = $defaultNotesPath
        $ReleaseNotes = Get-Content -LiteralPath $defaultNotesPath -Raw -Encoding UTF8
    }
}
$ReleaseNotes = $ReleaseNotes.Replace("`r`n", "`n").Replace("`r", "`n").Trim()

# 4. Resolve public GitHub Releases fallback URL
if ([string]::IsNullOrWhiteSpace($FallbackUrl)) {
    $escapedFileName = [Uri]::EscapeDataString($artifactItem.Name)
    $FallbackUrl = "https://github.com/lllcy/cpah-docs/releases/download/v$Version/$escapedFileName"
} else {
    $FallbackUrl = $FallbackUrl.Trim()
    $uri = $null
    if (-not [Uri]::TryCreate($FallbackUrl, [UriKind]::Absolute, [ref]$uri) -or $uri.Scheme -ine 'https') {
        throw "Invalid -FallbackUrl '$FallbackUrl'. Only HTTPS URLs are allowed."
    }
}

$builtAtUtc = [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ssZ', [System.Globalization.CultureInfo]::InvariantCulture)
$releaseDate = [DateTime]::UtcNow.ToString('yyyy-MM-dd', [System.Globalization.CultureInfo]::InvariantCulture)

$manifest = [ordered]@{
    schemaVersion       = 1
    product             = 'CPAH Docs'
    version             = $Version
    channel             = $Channel
    releaseDate         = $releaseDate
    builtAtUtc          = $builtAtUtc
    platform            = $platform
    arch                = $arch
    installerType       = $resolvedInstallerType
    fileName            = $artifactItem.Name
    fileSize            = $fileSize
    sha256              = $sha256
    mandatory           = [bool]$Mandatory.IsPresent
    minSupportedVersion = if ([string]::IsNullOrWhiteSpace($MinSupportedVersion)) { $null } else { $MinSupportedVersion }
    fallbackUrl         = $FallbackUrl
    releaseNotes        = $ReleaseNotes
}

$manifestJson = $manifest | ConvertTo-Json -Depth 6

if ([string]::IsNullOrWhiteSpace($OutputPath)) {
    $safeVersion = ($Version -replace '[^0-9A-Za-z._-]', '-')
    $outputDir = Split-Path -Parent $ArtifactPath
    $OutputPath = Join-Path $outputDir ("CPAH-Docs-v$safeVersion-release-manifest.json")
} else {
    $OutputPath = [IO.Path]::GetFullPath($OutputPath)
}

# 5. Strictly validate -OutputPath (manifest naming, no config overwrite, no symlink/hardlink alias collision)
Assert-SafeOutputPath -CandidateOutput $OutputPath -ArtifactInput $ArtifactPath -NotesInput $resolvedNotesPath

if ($DryRun.IsPresent) {
    Write-Host "[DryRun] Verified artifact: $ArtifactPath" -ForegroundColor Yellow
    Write-Host ("[DryRun] Target manifest:   {0}" -f $OutputPath) -ForegroundColor Yellow
    Write-Host $manifestJson
    exit 0
}

# 6. Atomically write manifest via exclusively created same-directory temp file
$outputParent = Split-Path -Parent $OutputPath
if (-not [string]::IsNullOrWhiteSpace($outputParent) -and -not (Test-Path -LiteralPath $outputParent)) {
    [IO.Directory]::CreateDirectory($outputParent) | Out-Null
}
$tempOutputPath = Join-Path $outputParent ('.manifest-' + [Guid]::NewGuid().ToString('N') + '.tmp')
try {
    $payloadBytes = $utf8NoBom.GetBytes($manifestJson + "`n")
    $fs = [IO.File]::Open($tempOutputPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try {
        $fs.Write($payloadBytes, 0, $payloadBytes.Length)
        $fs.Flush()
    } finally {
        $fs.Dispose()
    }
    if ([IO.File]::Exists($OutputPath)) {
        [IO.File]::Replace($tempOutputPath, $OutputPath, [NullString]::Value)
    } else {
        [IO.File]::Move($tempOutputPath, $OutputPath)
    }
} finally {
    if ([IO.File]::Exists($tempOutputPath)) {
        Remove-Item -LiteralPath $tempOutputPath -Force -ErrorAction SilentlyContinue
    }
}

Write-Host "Release manifest generated: $OutputPath" -ForegroundColor Green
Write-Host ("  Version:       {0} ({1})" -f $Version, $Channel)
Write-Host ("  Artifact:      {0} ({1:N2} MB, {2}, {3})" -f $artifactItem.Name, ($fileSize / 1MB), $resolvedInstallerType, $arch)
Write-Host ("  SHA-256:       {0}" -f $sha256)
