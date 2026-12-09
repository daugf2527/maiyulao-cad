# 卖鱼佬看图王 (Maiyulao CAD) Windows PowerShell installer
# Usage:
#   irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
# Pin version:
#   $env:MAIYULAO_CAD_VERSION="v8.0.0"; irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
$ErrorActionPreference = "Stop"

$Repo = "daugf2527/maiyulao-cad"
$FallbackVersion = "v8.0.0"

function Resolve-LatestVersion {
    if ($env:MAIYULAO_CAD_VERSION -and $env:MAIYULAO_CAD_VERSION -ne "latest") {
        return $env:MAIYULAO_CAD_VERSION
    }
    try {
        $Resp = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers @{ "User-Agent" = "maiyulao-cad-installer" } -TimeoutSec 10
        if ($Resp.tag_name) { return [string]$Resp.tag_name }
    } catch {
        Write-Warning "Could not query GitHub latest release API; falling back to $FallbackVersion"
    }
    return $FallbackVersion
}

function Download-WithFallback {
    param(
        [string]$RawUrl,
        [string]$OutFile
    )
    $Candidates = @()
    if ($env:GH_PROXY) {
        $Candidates += "$($env:GH_PROXY.TrimEnd('/'))/$RawUrl"
    }
    $Candidates += $RawUrl
    if (-not $env:GH_PROXY) {
        $Candidates += "https://gh-proxy.com/$RawUrl"
        $Candidates += "https://ghfast.top/$RawUrl"
    }

    $LastErr = $null
    foreach ($Candidate in $Candidates) {
        try {
            Write-Host "Downloading: $Candidate"
            Invoke-WebRequest -Uri $Candidate -OutFile $OutFile -UseBasicParsing -TimeoutSec 120
            return $Candidate
        } catch {
            $LastErr = $_
            Write-Warning "Download failed from $Candidate ($($_.Exception.Message)); trying next mirror..."
        }
    }
    throw "All download attempts failed for $RawUrl. Last error: $LastErr"
}

$Version = Resolve-LatestVersion
$InstallDir = if ($env:MAIYULAO_CAD_INSTALL_DIR) { $env:MAIYULAO_CAD_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "maiyulao-cad\bin" }
$Asset = "maiyulao-cad-$Version-windows-x86_64.zip"
$Base = "https://github.com/$Repo/releases/download/$Version"

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("maiyulao-cad-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TmpDir -Force | Out-Null

try {
    $ZipPath = Join-Path $TmpDir $Asset
    $SumsPath = Join-Path $TmpDir "SHA256SUMS.txt"
    Write-Host "Installing maiyulao-cad $Version (windows-x86_64)..."
    Download-WithFallback -RawUrl "$Base/$Asset" -OutFile $ZipPath | Out-Null

    try {
        Download-WithFallback -RawUrl "$Base/SHA256SUMS.txt" -OutFile $SumsPath | Out-Null
        $ExpectedLine = Get-Content $SumsPath | Where-Object { $_ -match [regex]::Escape($Asset) } | Select-Object -First 1
        if ($ExpectedLine) {
            $ExpectedHash = ($ExpectedLine.Trim() -split '\s+')[0].ToLowerInvariant()
            $ActualHash = (Get-FileHash -Path $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($ActualHash -ne $ExpectedHash) {
                throw "SHA256 mismatch for ${Asset}: expected $ExpectedHash, got $ActualHash"
            }
            Write-Host "SHA256 verified: $ActualHash"
        }
    } catch {
        if ($_.Exception.Message -like "SHA256 mismatch*") { throw }
        Write-Warning "Skipped SHA256 verification: $($_.Exception.Message)"
    }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    Expand-Archive -Path $ZipPath -DestinationPath $InstallDir -Force

    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if ($UserPath -notlike "*$InstallDir*") {
        [Environment]::SetEnvironmentVariable("Path", "$InstallDir;$UserPath", "User")
        $env:Path = "$InstallDir;$env:Path"
        Write-Host "Added $InstallDir to user PATH."
    }

    $BinPath = Join-Path $InstallDir "maiyulao-cad.exe"
    Write-Host "Installed to $BinPath"
    & $BinPath --version
} finally {
    Remove-Item -Recurse -Force $TmpDir -ErrorAction SilentlyContinue
}
