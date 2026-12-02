# tail-logs installer for Windows.
#
#   irm https://github.com/gwdhost/tail-logs/releases/latest/download/tail-logs-installer.ps1 | iex
#
# Environment:
#   TAIL_LOGS_INSTALL_DIR  Install directory (default: %LOCALAPPDATA%\Programs\tail-logs\bin)
#   TAIL_LOGS_VERSION      Version to install, e.g. 1.4.0 (default: latest)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$Repo = 'gwdhost/tail-logs'
$Target = 'x86_64-pc-windows-msvc'
$Archive = "tail-logs-$Target.zip"

$InstallDir = $env:TAIL_LOGS_INSTALL_DIR
if (-not $InstallDir) { $InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\tail-logs\bin' }

$Version = $env:TAIL_LOGS_VERSION
if (-not $Version -or $Version -eq 'latest') {
    $Base = "https://github.com/$Repo/releases/latest/download"
} else {
    $Base = "https://github.com/$Repo/releases/download/v$($Version.TrimStart('v'))"
}

$Tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("tail-logs-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $Tmp | Out-Null
try {
    Write-Host "Downloading tail-logs ($Target)..."
    $ZipPath = Join-Path $Tmp $Archive
    Invoke-WebRequest -UseBasicParsing -Uri "$Base/$Archive" -OutFile $ZipPath

    $Expected = $null
    try {
        $SumPath = "$ZipPath.sha256"
        Invoke-WebRequest -UseBasicParsing -Uri "$Base/$Archive.sha256" -OutFile $SumPath
        $Expected = ((Get-Content -Raw $SumPath).Trim() -split '\s+')[0]
    } catch {}
    if ($Expected) {
        $Actual = (Get-FileHash -Algorithm SHA256 $ZipPath).Hash
        if ($Actual -ne $Expected) { throw "checksum mismatch for $Archive" }
    }

    Expand-Archive -Path $ZipPath -DestinationPath $Tmp -Force
    $NewExe = Join-Path $Tmp 'tail-logs.exe'
    if (-not (Test-Path $NewExe)) { throw 'archive did not contain tail-logs.exe' }

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    $Dest = Join-Path $InstallDir 'tail-logs.exe'
    $Old = "$Dest.old"
    Remove-Item -Force -ErrorAction SilentlyContinue $Old
    # A running exe cannot be overwritten on Windows, but it can be renamed.
    if (Test-Path $Dest) { Move-Item -Force $Dest $Old }
    Copy-Item -Force $NewExe $Dest
    Remove-Item -Force -ErrorAction SilentlyContinue $Old

    $Installed = & $Dest --version
    Write-Host "Installed tail-logs $Installed to $Dest"

    $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (-not (($UserPath -split ';') -contains $InstallDir)) {
        $NewPath = if ($UserPath) { "$($UserPath.TrimEnd(';'));$InstallDir" } else { $InstallDir }
        [Environment]::SetEnvironmentVariable('Path', $NewPath, 'User')
        Write-Host "Added $InstallDir to your user PATH. Restart your terminal to use tail-logs."
    }
} finally {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $Tmp
}
