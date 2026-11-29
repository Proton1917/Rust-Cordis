# Rust-cordis Windows x86_64 one-line installer (PowerShell 5.1+ / 7+).
# Downloads the official release zip, verifies SHA-256, and installs into $InstallDir.

[CmdletBinding()]
param(
    [string]$Version = $(if ($env:CORDIS_VERSION) { $env:CORDIS_VERSION } else { "latest" }),
    [string]$InstallDir = $(if ($env:CORDIS_INSTALL_DIR) { $env:CORDIS_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Cordis" }),
    [string]$Repo = $(if ($env:CORDIS_REPO) { $env:CORDIS_REPO } else { "Proton1917/Rust-Cordis" }),
    [string]$BaseUrl = $(if ($env:CORDIS_BASE_URL) { $env:CORDIS_BASE_URL } else { "" }),
    [switch]$NoModifyPath
)

$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

if (-not [Environment]::Is64BitOperatingSystem) {
    throw "Rust-cordis Windows release requires 64-bit x86_64 Windows."
}

$Target = "x86_64-pc-windows-msvc"
$TempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("cordis-install-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TempRoot -Force | Out-Null

function Get-FileFromUrl {
    param([string]$Url, [string]$Dest)
    if ($Url.StartsWith("file://")) {
        $localPath = ([Uri]$Url).LocalPath
        Copy-Item -Path $localPath -Destination $Dest -Force
        return
    }
    Invoke-WebRequest -Uri $Url -OutFile $Dest -UseBasicParsing
}

try {
    if ($Version -eq "latest") {
        if ($BaseUrl) {
            throw "Explicit -Version is required when -BaseUrl is set."
        }
        $releaseMeta = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -UseBasicParsing
        if (-not $releaseMeta.tag_name) {
            throw "Failed to resolve latest release tag from GitHub API."
        }
        $Version = [string]$releaseMeta.tag_name
    }

    $PackageName = "cordis-$Version-$Target"
    $ArchiveName = "$PackageName.zip"
    if ($BaseUrl) {
        $DownloadBase = $BaseUrl.TrimEnd("/")
    } else {
        $DownloadBase = "https://github.com/$Repo/releases/download/$Version"
    }

    $ArchivePath = Join-Path $TempRoot $ArchiveName
    $ChecksumPath = Join-Path $TempRoot "$ArchiveName.sha256"

    Write-Host "Downloading $DownloadBase/$ArchiveName..."
    Get-FileFromUrl -Url "$DownloadBase/$ArchiveName" -Dest $ArchivePath
    Get-FileFromUrl -Url "$DownloadBase/$ArchiveName.sha256" -Dest $ChecksumPath

    $ExpectedHash = ((Get-Content -Path $ChecksumPath -Raw).Trim() -split "\s+")[0].ToLowerInvariant()
    if (-not $ExpectedHash) {
        throw "Empty SHA-256 checksum file."
    }
    $ActualHash = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualHash -ne $ExpectedHash) {
        throw "SHA-256 mismatch for $ArchiveName (expected $ExpectedHash, got $ActualHash)"
    }
    Write-Host "Verified SHA-256 checksum for $ArchiveName"

    $ExtractDir = Join-Path $TempRoot "extract"
    Expand-Archive -Path $ArchivePath -DestinationPath $ExtractDir -Force
    $SourceDir = Join-Path $ExtractDir $PackageName
    if (-not (Test-Path (Join-Path $SourceDir "bin"))) {
        throw "Archive layout invalid: missing $PackageName\bin"
    }

    $BinDir = Join-Path $InstallDir "bin"
    $PluginsDir = Join-Path $InstallDir "plugins"
    New-Item -ItemType Directory -Path $BinDir -Force | Out-Null
    New-Item -ItemType Directory -Path $PluginsDir -Force | Out-Null

    Copy-Item -Path (Join-Path $SourceDir "bin\*") -Destination $BinDir -Recurse -Force
    if (Test-Path (Join-Path $SourceDir "plugins")) {
        Copy-Item -Path (Join-Path $SourceDir "plugins\*") -Destination $PluginsDir -Recurse -Force
    }
    foreach ($meta in @("LICENSE", "README.md")) {
        $metaSrc = Join-Path $SourceDir $meta
        if (Test-Path $metaSrc) {
            Copy-Item -Path $metaSrc -Destination (Join-Path $InstallDir $meta) -Force
        }
    }
    $configSrc = Join-Path $SourceDir "cordis.toml"
    $configDest = Join-Path $InstallDir "cordis.toml"
    if (Test-Path $configSrc) {
        if (Test-Path $configDest) {
            Write-Host "Preserving existing $configDest"
        } else {
            Copy-Item -Path $configSrc -Destination $configDest
        }
    }

    if (-not $NoModifyPath) {
        $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
        $entries = @()
        if ($userPath) {
            $entries = $userPath.Split(";") | Where-Object { $_ -ne "" }
        }
        $alreadyPresent = $entries | Where-Object { $_.TrimEnd("\") -ieq $BinDir.TrimEnd("\") }
        if (-not $alreadyPresent) {
            $newPath = if ($userPath) { "$BinDir;$userPath" } else { $BinDir }
            [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
            Write-Host "Added $BinDir to User PATH."
        }
    }

    Write-Host "Installed Rust-cordis $Version ($Target) to $InstallDir"
    & (Join-Path $BinDir "cordis.exe") version
    if ($LASTEXITCODE -ne 0) { throw "cordis.exe version failed with exit code $LASTEXITCODE" }
    & (Join-Path $BinDir "cordis-dev.exe") version
    if ($LASTEXITCODE -ne 0) { throw "cordis-dev.exe version failed with exit code $LASTEXITCODE" }
}
finally {
    if (Test-Path $TempRoot) {
        Remove-Item -Path $TempRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}
