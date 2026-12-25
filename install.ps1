param(
    [string]$Version = $env:DIMO_VERSION,
    [string]$Dir = $env:DIMO_INSTALL_DIR,
    [string]$DownloadBaseUrl = $env:DIMO_DOWNLOAD_BASE_URL,
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$Repo = 'DorJay007/dimo-code'
$BinName = 'dimo-code.exe'
$AssetName = 'dimo-code-x86_64-pc-windows-msvc.zip'

if (-not $Uninstall -and $env:DIMO_UNINSTALL -in @('1', 'true', 'TRUE', 'yes', 'YES')) {
    $Uninstall = $true
}

if ([string]::IsNullOrWhiteSpace($Dir)) {
    if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
        throw 'LOCALAPPDATA environment variable is not set. Please specify -Dir or $env:DIMO_INSTALL_DIR.'
    }
    $InstallDir = Join-Path $env:LOCALAPPDATA 'dimo-code\bin'
} else {
    $InstallDir = $Dir
}
$InstallDir = $InstallDir.TrimEnd('\', '/')
$InstallPath = Join-Path $InstallDir $BinName

function Normalize-PathEntry([string]$Entry) {
    return $Entry.Trim().TrimEnd('\', '/').ToLowerInvariant()
}

if ($Uninstall) {
    if (Test-Path -LiteralPath $InstallPath) {
        Remove-Item -LiteralPath $InstallPath -Force
        Write-Host "Removed $InstallPath"
    } else {
        Write-Host "dimo-code is not installed at $InstallPath"
    }

    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (-not [string]::IsNullOrWhiteSpace($userPath)) {
        $targetNorm = Normalize-PathEntry $InstallDir
        $kept = @($userPath -split ';' | Where-Object {
            -not [string]::IsNullOrWhiteSpace($_) -and (Normalize-PathEntry $_) -ne $targetNorm
        })
        [Environment]::SetEnvironmentVariable('Path', ($kept -join ';'), 'User')
    }

    if ((Test-Path -LiteralPath $InstallDir) -and ((Get-ChildItem -LiteralPath $InstallDir -Force | Measure-Object).Count -eq 0)) {
        Remove-Item -LiteralPath $InstallDir -Force
    }
    return
}

if (-not [Environment]::Is64BitOperatingSystem) {
    throw "Unsupported Windows architecture (32-bit). Please build from source via: cargo install --git https://github.com/$Repo --bin dimo-code"
}

if (-not [string]::IsNullOrWhiteSpace($DownloadBaseUrl)) {
    $BaseUrl = $DownloadBaseUrl.TrimEnd('/')
} elseif ([string]::IsNullOrWhiteSpace($Version) -or $Version -eq 'latest') {
    $BaseUrl = "https://github.com/$Repo/releases/latest/download"
} else {
    $Tag = if ($Version.StartsWith('v')) { $Version } else { "v$Version" }
    $BaseUrl = "https://github.com/$Repo/releases/download/$Tag"
}

$ArchiveUrl = "$BaseUrl/$AssetName"
$ChecksumsUrl = "$BaseUrl/checksums.txt"

$TempDir = Join-Path ([IO.Path]::GetTempPath()) ("dimo-code-install-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $TempDir -Force | Out-Null

try {
    $ArchivePath = Join-Path $TempDir $AssetName
    $ChecksumsPath = Join-Path $TempDir 'checksums.txt'
    $ExtractDir = Join-Path $TempDir 'extract'

    Write-Host "Installing dimo-code (x86_64-pc-windows-msvc)..."
    Write-Host "Downloading $ArchiveUrl"
    Invoke-WebRequest -Uri $ArchiveUrl -OutFile $ArchivePath -UseBasicParsing

    Write-Host "Downloading $ChecksumsUrl"
    Invoke-WebRequest -Uri $ChecksumsUrl -OutFile $ChecksumsPath -UseBasicParsing

    $ExpectedSha = $null
    foreach ($line in (Get-Content -LiteralPath $ChecksumsPath)) {
        $trimmed = $line.Trim()
        if ([string]::IsNullOrWhiteSpace($trimmed)) { continue }
        if ($trimmed -match '^([0-9a-fA-F]{64})\s+\*?(\./)?(.+)$') {
            $hash = $Matches[1].ToLowerInvariant()
            $file = $Matches[3].Trim()
            if ($file -eq $AssetName) {
                $ExpectedSha = $hash
                break
            }
        }
    }

    if ([string]::IsNullOrWhiteSpace($ExpectedSha)) {
        throw "Could not find a valid SHA-256 checksum for $AssetName in checksums.txt. Refusing to install."
    }

    $ActualSha = (Get-FileHash -LiteralPath $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualSha -ne $ExpectedSha) {
        throw "SHA-256 checksum mismatch for $AssetName (expected $ExpectedSha, got $ActualSha). Refusing to install."
    }
    Write-Host "SHA-256 verified: $ActualSha"

    Expand-Archive -LiteralPath $ArchivePath -DestinationPath $ExtractDir -Force

    $BinSrc = Join-Path $ExtractDir $BinName
    if (-not (Test-Path -LiteralPath $BinSrc)) {
        $found = Get-ChildItem -LiteralPath $ExtractDir -Recurse -File -Filter $BinName | Select-Object -First 1
        if ($null -eq $found) {
            throw "Archive $AssetName did not contain $BinName"
        }
        $BinSrc = $found.FullName
    }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    Copy-Item -LiteralPath $BinSrc -Destination $InstallPath -Force

    $targetNorm = Normalize-PathEntry $InstallDir
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $userEntries = @()
    if (-not [string]::IsNullOrWhiteSpace($userPath)) {
        $userEntries = @($userPath -split ';' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    }
    $alreadyInUserPath = $false
    foreach ($entry in $userEntries) {
        if ((Normalize-PathEntry $entry) -eq $targetNorm) {
            $alreadyInUserPath = $true
            break
        }
    }
    if (-not $alreadyInUserPath) {
        $newUserPath = if ($userEntries.Count -gt 0) { ($userEntries + $InstallDir) -join ';' } else { $InstallDir }
        [Environment]::SetEnvironmentVariable('Path', $newUserPath, 'User')
        Write-Host "Added $InstallDir to your User PATH."
    }

    $sessionEntries = @($env:Path -split ';' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    $alreadyInSession = $false
    foreach ($entry in $sessionEntries) {
        if ((Normalize-PathEntry $entry) -eq $targetNorm) {
            $alreadyInSession = $true
            break
        }
    }
    if (-not $alreadyInSession) {
        $env:Path = "$InstallDir;$env:Path"
    }

    Write-Host ""
    Write-Host "Successfully installed dimo-code to $InstallPath"
    try {
        $verOut = & $InstallPath --version
        Write-Host "Version: $verOut"
    } catch {
    }

    Write-Host ""
    Write-Host "Quick start (restart terminal if PATH was just updated):"
    Write-Host "  dimo-code doctor                                    # Verify configuration & provider"
    Write-Host "  dimo-code                                           # Launch interactive TUI"
    Write-Host "  dimo-code exec --json --ephemeral ""Summarize repo""  # Headless JSONL execution"
} finally {
    if (Test-Path -LiteralPath $TempDir) {
        Remove-Item -LiteralPath $TempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
