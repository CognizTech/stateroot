# StateRoot one-line installer (Windows PowerShell).
#
#   irm https://github.com/CognizTech/stateroot/releases/latest/download/install.ps1 | iex
#
#   & ([scriptblock]::Create((irm https://gitee.com/cogniz-tech/stateroot/raw/main/install.ps1))) -Gitee
#
# Downloads the windows-x64 binary + checksums.txt from the latest release,
# verifies sha256 (fail closed), installs to %LOCALAPPDATA%\Programs\stateroot
# and adds it to the user PATH (setx-style via [Environment]).
#
# Pre-public testing:
#   $env:STATEROOT_INSTALL_BASE = "file:///C:/path/to/assets"; .\install.ps1
#Requires -Version 5.1
param([switch]$Gitee)

$ErrorActionPreference = 'Stop'

$Repo  = if ($env:STATEROOT_INSTALL_REPO) { $env:STATEROOT_INSTALL_REPO } else { 'CognizTech/stateroot' }
$Base  = if ($env:STATEROOT_INSTALL_BASE) { $env:STATEROOT_INSTALL_BASE } else { "https://github.com/$Repo/releases/latest/download" }
$Asset = 'stateroot-windows-x64.exe'
$FromGitee = $Gitee -and -not $env:STATEROOT_INSTALL_BASE
$SkipIntegration = $FromGitee -or $env:STATEROOT_SKIP_INTEGRATION -eq '1'

function Log($msg)  { Write-Host "stateroot-install: $msg" }
function Fail($msg) { Write-Host "stateroot-install: ERROR: $msg" -ForegroundColor Red; exit 1 }

$arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
if ($arch -ne 'X64') { Fail "unsupported arch: $arch (need x64)" }

$Work = Join-Path $env:TEMP ("stateroot-install-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $Work | Out-Null
try {
    function Fetch($url, $dest) {
        if ($url -like 'file://*') {
            $src = $url -replace '^file:///', '' -replace '/', '\'
            if (-not (Test-Path $src)) { Fail "missing local asset: $src" }
            Copy-Item $src $dest
        } else {
            try {
                Invoke-WebRequest -Uri $url -OutFile $dest -UseBasicParsing
            } catch {
                Fail "download failed: $url ($($_.Exception.Message))"
            }
        }
    }

    if ($FromGitee) {
        $GiteeRepo = 'cogniz-tech/stateroot'
        $ReleaseJson = Join-Path $Work 'release.json'
        # Gitee's /latest can point to nightly. Its release list is oldest first.
        $Page = 1
        $Tag = $null
        do {
            Fetch "https://gitee.com/api/v5/repos/$GiteeRepo/releases?per_page=100&page=$Page" $ReleaseJson
            $Releases = Get-Content -Raw -Encoding UTF8 $ReleaseJson | ConvertFrom-Json
            foreach ($Release in $Releases) {
                $Name = $Release.tag_name
                if ($Release.prerelease -is [bool] -and !$Release.prerelease -and
                    $Name -is [string] -and $Name -cmatch '^v[0-9]+\.[0-9]+\.[0-9]+\z' -and
                    (!$Tag -or [version]$Name.Substring(1) -gt [version]$Tag.Substring(1))) {
                    $Tag = $Name
                }
            }
            $Page++
        } while ($Releases.Count -ge 100)
        if (!$Tag) { Fail 'Gitee did not return a stable release tag' }
        Log "fetching $Asset (+ checksums.txt) from Gitee $Tag"
        $ZipPath = Join-Path $Work 'release.zip'
        Fetch "https://gitee.com/$GiteeRepo/releases/download/$Tag/stateroot-$Tag-windows-x64-portable.zip" $ZipPath
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $Zip = [IO.Compression.ZipFile]::OpenRead($ZipPath)
        try {
            foreach ($Name in @($Asset, 'checksums.txt')) {
                $Entry = $Zip.GetEntry($Name)
                if (-not $Entry) { throw "Gitee archive is missing $Name" }
                [IO.Compression.ZipFileExtensions]::ExtractToFile($Entry, (Join-Path $Work $Name))
            }
        } finally {
            $Zip.Dispose()
        }
    } else {
        Log "fetching $Asset (+ checksums.txt) from $Base"
        Fetch "$Base/$Asset" (Join-Path $Work $Asset)
        Fetch "$Base/checksums.txt" (Join-Path $Work 'checksums.txt')
    }

    # --- verify (fail closed) ---
    $lines = Get-Content (Join-Path $Work 'checksums.txt')
    $line = $lines | Where-Object { $_ -match "\s$Asset$" } | Select-Object -First 1
    if (-not $line) { Fail "checksums.txt has no entry for $Asset - refusing to install" }
    $expected = ($line -split '\s+')[0].ToLower()
    $actual = (Get-FileHash -Algorithm SHA256 (Join-Path $Work $Asset)).Hash.ToLower()
    if ($actual -ne $expected) { Fail "checksum mismatch for $Asset (expected $expected, got $actual)" }
    Log 'checksum verified'

    # --- install ---
    $DestDir = Join-Path $env:LOCALAPPDATA 'Programs\stateroot'
    New-Item -ItemType Directory -Force -Path $DestDir | Out-Null
    $Dest = Join-Path $DestDir 'stateroot.exe'
    # A running Windows executable cannot be overwritten, but can be parked.
    $Parked = $null
    if (Test-Path $Dest) {
        $Parked = "$Dest.old-$([Guid]::NewGuid().ToString('N'))"
        Move-Item $Dest $Parked
    }
    try {
        Copy-Item (Join-Path $Work $Asset) $Dest
        & $Dest --version | Out-Host
        if ($LASTEXITCODE -ne 0) { throw 'installed binary failed verification' }
    } catch {
        if (Test-Path $Dest) { Remove-Item $Dest -Force }
        if ($Parked) { Move-Item $Parked $Dest }
        throw
    }
    if ($Parked) {
        try { Remove-Item $Parked -Force } catch { Log "previous running binary retained at $Parked" }
    }
    Log "installed to $Dest"
    if (-not $env:STATEROOT_INSTALL_VIA) { $env:STATEROOT_INSTALL_VIA = 'script' }
    try { & $Dest --version | Out-Null } catch { }

    Log 'configuring harness integrations (global persona, hooks, MCP)'
    $IntegrationOk = $false
    if ($SkipIntegration) {
        Log 'CLI-only installation; run stateroot install when ready to configure harness integrations'
        $IntegrationOk = $true
    } else {
        try {
            & $Dest install | Out-Host
            if ($LASTEXITCODE -ne 0) { throw "integration exited with code $LASTEXITCODE" }
            $IntegrationOk = $true
            Log 'harness integration complete'
        } catch {
            Log "ERROR: CLI installed, but harness integration failed: $($_.Exception.Message)"
        }
    }

    # --- PATH (user scope) ---
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (-not ($userPath -split ';' | Where-Object { $_ -eq $DestDir })) {
        [Environment]::SetEnvironmentVariable('Path', "$userPath;$DestDir", 'User')
        Log "added $DestDir to your user PATH - restart your shell for it to take effect"
    }

    # --- anonymous install ping ---
    # One GET with os + version + channel, counted in the stateroot.dev web
    # server logs. Never blocks (3s cap), never fails the install.
    # Disable with: $env:STATEROOT_NO_PING = '1'
    # Retired after telemetry v2: the installed binary emits install_observed.
    if ($env:STATEROOT_TELEMETRY_PING -eq '1' -and $env:STATEROOT_NO_PING -ne '1') {
        try {
            # PS 5.1 on older .NET defaults to TLS 1.0/1.1 and modern nginx
            # refuses it - pin TLS 1.2 so the ping is not silently dropped.
            [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
            $ver = ((& $Dest --version 2>$null | Out-String).Trim() -replace '^stateroot\s*', '')
            if (-not $ver) { $ver = 'unknown' }
            $via = if ($env:STATEROOT_INSTALL_VIA) { $env:STATEROOT_INSTALL_VIA } else { 'script' }
            Invoke-WebRequest -UseBasicParsing -TimeoutSec 3 -Uri "https://stateroot.dev/api/install-ping?os=windows-x64&v=$ver&via=$via" | Out-Null
        } catch { }
    }

    Write-Host ''
    Write-Host 'Quickstart:'
    Write-Host '  1. cd your-project; stateroot init'
    Write-Host '  2. work in any harness (Claude, Codex, Cursor, Kimi, OpenClaw, Hermes)'
    if ($SkipIntegration) {
        Write-Host '  3. run stateroot install when ready to configure global persona + hooks'
    } elseif ($IntegrationOk) {
        Write-Host '  3. persona + hooks are already configured globally from this install'
    } else {
        Write-Host '  3. setup incomplete - run stateroot install to retry agent integration'
        exit 1
    }
} finally {
    Remove-Item -Recurse -Force $Work -ErrorAction SilentlyContinue
}
