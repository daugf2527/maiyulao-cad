# 卖鱼佬看图王 (Maiyulao CAD) Windows PowerShell installer
# Usage:
#   irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
$ErrorActionPreference = "Stop"

$Repo = "daugf2527/maiyulao-cad"
$Version = if ($env:MAIYULAO_CAD_VERSION) { $env:MAIYULAO_CAD_VERSION } else { "v6.3.2" }
$InstallDir = if ($env:MAIYULAO_CAD_INSTALL_DIR) { $env:MAIYULAO_CAD_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "maiyulao-cad\bin" }
$Asset = "maiyulao-cad-$Version-windows-x86_64.zip"
$Base = "https://github.com/$Repo/releases/download/$Version"
$Url = if ($env:GH_PROXY) { "$($env:GH_PROXY.TrimEnd('/'))/$Base/$Asset" } else { "$Base/$Asset" }

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("maiyulao-cad-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TmpDir -Force | Out-Null

try {
    $ZipPath = Join-Path $TmpDir $Asset
    Write-Host "Downloading maiyulao-cad $Version from $Url ..."
    Invoke-WebRequest -Uri $Url -OutFile $ZipPath -UseBasicParsing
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
