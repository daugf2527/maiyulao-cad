# 卖鱼佬看图王 (Maiyulao CAD) Windows PowerShell installer
# Usage:
#   irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
# Pin version:
#   $env:MAIYULAO_CAD_VERSION="v8.0.0"; irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
param(
    [switch]$SkipVerify
)
$ErrorActionPreference = "Stop"
# Windows 7 / Server 2008 R2 PowerShell defaults to TLS 1.0; GitHub requires TLS 1.2+.
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {}

$Repo = "daugf2527/maiyulao-cad"
$FallbackVersion = "v11.1.0"

# Pinned official release SHA-256 checksums (prevents mirror tampering even when binaries come via mirrors)
$BuiltinSha256 = @{
    "v11.1.0" = @{
        "maiyulao-cad-v11.1.0-android-aarch64.tar.gz" = "b3ea6805f78948dba4cc6c40c62db54a6e7310264083775cf6adc56c004a0e2d"
        "maiyulao-cad-v11.1.0-darwin-arm64.tar.gz" = "c2cb77959af6886a3b1e0d1365da588e7352b4f611186140f3b553e1b10c2eb4"
        "maiyulao-cad-v11.1.0-darwin-x86_64.tar.gz" = "08f180d3034bf6964c0472e98a64cb51ae7ba7cd392fd707670ee1729a1410fb"
        "maiyulao-cad-v11.1.0-linux-aarch64.tar.gz" = "cf095a0e3fbe61b21ab35e0e1384e73b484828929c98c6851c1517584f80487f"
        "maiyulao-cad-v11.1.0-linux-x86_64.tar.gz" = "2867796cc28535ae89ece9fbf975c475862318fc29f90cfaf91288dcfb49b77a"
        "maiyulao-cad-v11.1.0-windows-x86_64.zip" = "93341e4f2582a1387fb5f956eb569a86cd48147c48cddc305a01250fabb799b9"
    }
    "v11.0.0" = @{
        "maiyulao-cad-v11.0.0-android-aarch64.tar.gz" = "866662aa06af781fe955644f60ed2365dea27a11338d50fc3d1590387552f20f"
        "maiyulao-cad-v11.0.0-darwin-arm64.tar.gz"    = "1bd8521f1d3a6844c96eb697a351ca37c7408346ae094e696c5ec720c129a6d0"
        "maiyulao-cad-v11.0.0-darwin-x86_64.tar.gz"   = "a8f135588f23b61328eb45a911b2f9580f1dcd2b21c3182871c653e49c093ee6"
        "maiyulao-cad-v11.0.0-linux-aarch64.tar.gz"   = "0f6331a0dc49430799b7b12baa0d51da6d50bdacae9cbcf43cf6704146707e1a"
        "maiyulao-cad-v11.0.0-linux-x86_64.tar.gz"    = "fd072a947acfe0b67a0ae2b59d2e7451dad71d99b9b119dda88d17e5594f84ed"
        "maiyulao-cad-v11.0.0-windows-x86_64.zip"     = "b1d0b8d096a6f429cddf8f2abd1bf904eef7b7cf5fe58363451d4f6da24fd947"
    }
    "v10.0.0" = @{
        "maiyulao-cad-v10.0.0-android-aarch64.tar.gz" = "e3c78bd2b06e663435a0c7fb0e71de0ffa3de89826da74852c88764a83ebc660"
        "maiyulao-cad-v10.0.0-darwin-arm64.tar.gz"    = "27818a793faabd08303aea69d6b9092287f630af20284d5664ec4a92b9edf458"
        "maiyulao-cad-v10.0.0-darwin-x86_64.tar.gz"   = "507dbca89badb061a1f56db407adb4e780cb5ca8605464416bee91e088bafb4f"
        "maiyulao-cad-v10.0.0-linux-aarch64.tar.gz"   = "5432a27931f2875d140984ad0ca9e0df26f1fa143ae68ac57e368f8b4db578b9"
        "maiyulao-cad-v10.0.0-linux-x86_64.tar.gz"    = "e74c7681962760e3b4344418d71ee81bade0e4f3211d122bbb4606f65253e474"
        "maiyulao-cad-v10.0.0-windows-x86_64.zip"     = "8b0bb3e43e72c0cb8c16513380a5a09be245aadc471206ea21eba430fe5022ea"
    }
    "v8.0.2" = @{
        "maiyulao-cad-v8.0.2-android-aarch64.tar.gz" = "3f5e0e6c3c0e4b758c29288aac3ff675a5265f80c951776656fd07c0d3ba8feb"
        "maiyulao-cad-v8.0.2-darwin-arm64.tar.gz"    = "8fc2b9ec07bc067d35519883dca3e6ef1dabe5ec2364c21b7954c35cd6666ebe"
        "maiyulao-cad-v8.0.2-darwin-x86_64.tar.gz"   = "1cd318e9f12f23c09f3030d55bf2b2b52b5289a8dea00110629a0112befaaea2"
        "maiyulao-cad-v8.0.2-linux-aarch64.tar.gz"   = "16ae457d4771563600e3357379fecf56e1bd351f27e5ea9b77c0f600e0a1df72"
        "maiyulao-cad-v8.0.2-linux-x86_64.tar.gz"    = "4b52723ffdcfbfa79938eb6a4aa1e22cd6b96c7cf114a067fdfa5f3d683e8b6f"
        "maiyulao-cad-v8.0.2-windows-x86_64.zip"     = "ddebfdcd01701b5cb07cc7a051654b96fe7e23905189c51233c1a5f9534694a5"
    }
    "v8.0.1" = @{
        "maiyulao-cad-v8.0.1-android-aarch64.tar.gz" = "c97da098f27fe98e71d82b106eaa107f5d8eb4478d2e418a979b1748899c283e"
        "maiyulao-cad-v8.0.1-darwin-arm64.tar.gz"    = "af93c4e7bbb8bfc3ecdc14f6d45c45e448d09a2150c26a66adf37cb9a3ba404f"
        "maiyulao-cad-v8.0.1-darwin-x86_64.tar.gz"   = "6ec185090d6236bfeb23edd782ad46b9b78b5a3c0099aec7367d800e736fd548"
        "maiyulao-cad-v8.0.1-linux-aarch64.tar.gz"   = "8f44a38acdcab036e414e0da042d695bfadde670a1293912a87338649959bc4a"
        "maiyulao-cad-v8.0.1-linux-x86_64.tar.gz"    = "324f88e6779ef6cf91d92f87cece763317077dc2eba55054042ab344e99d0de9"
        "maiyulao-cad-v8.0.1-windows-x86_64.zip"     = "37df9225236d2b7cf35c8563908822b1a999a0c6491f10defe1598df1f1fbbe2"
    }
}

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
$IsLegacyWin = ($env:MAIYULAO_CAD_WIN7 -eq "1") -or ([System.Environment]::OSVersion.Version -lt [Version]"10.0")
$TargetSuffix = if ($IsLegacyWin) { "windows-x86_64-win7" } else { "windows-x86_64" }
$Asset = "maiyulao-cad-$Version-$TargetSuffix.zip"
$Base = "https://github.com/$Repo/releases/download/$Version"

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("maiyulao-cad-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TmpDir -Force | Out-Null

try {
    $ZipPath = Join-Path $TmpDir $Asset
    $SumsPath = Join-Path $TmpDir "SHA256SUMS.txt"
    Write-Host "Installing maiyulao-cad $Version ($TargetSuffix)..."
    Download-WithFallback -RawUrl "$Base/$Asset" -OutFile $ZipPath | Out-Null

    $ShouldSkipVerify = $SkipVerify -or ($env:MAIYULAO_SKIP_VERIFY -eq "1")
    if ($ShouldSkipVerify) {
        Write-Warning "WARNING: Skipping SHA256 verification (-SkipVerify / MAIYULAO_SKIP_VERIFY=1). Proceeding without integrity check!"
    } else {
        $ExpectedHash = $null
        if ($BuiltinSha256.ContainsKey($Version) -and $BuiltinSha256[$Version].ContainsKey($Asset)) {
            $ExpectedHash = $BuiltinSha256[$Version][$Asset]
            Write-Host "Using built-in official SHA256 checksum for $Asset."
        } else {
            Write-Host "Fetching official SHA256SUMS.txt..."
            try {
                Invoke-WebRequest -Uri "$Base/SHA256SUMS.txt" -OutFile $SumsPath -UseBasicParsing -TimeoutSec 20
            } catch {
                $DirectErr = $_
                if ($env:GH_PROXY) {
                    $ProxyBase = $env:GH_PROXY.TrimEnd('/')
                    if ($ProxyBase -notmatch '^https://') {
                        throw "Refusing non-HTTPS GH_PROXY ($ProxyBase) for SHA256SUMS.txt verification."
                    }
                    $ProxySumsUrl = "$ProxyBase/$Base/SHA256SUMS.txt"
                    Write-Warning "Direct fetch of official SHA256SUMS.txt failed ($($DirectErr.Exception.Message)). Using user-specified GH_PROXY for SHA256SUMS.txt: $ProxySumsUrl"
                    try {
                        Invoke-WebRequest -Uri $ProxySumsUrl -OutFile $SumsPath -UseBasicParsing -TimeoutSec 20
                    } catch {
                        throw "Failed to fetch SHA256SUMS.txt via direct GitHub ($($DirectErr.Exception.Message)) and user-specified GH_PROXY ($($_.Exception.Message)). Refusing to install without verification (pass -SkipVerify or set MAIYULAO_SKIP_VERIFY=1 to override)."
                    }
                } else {
                    throw "Failed to fetch official SHA256SUMS.txt from $Base/SHA256SUMS.txt ($($DirectErr.Exception.Message)). Refusing to install without verification (set GH_PROXY if behind a trusted proxy, or pass -SkipVerify / set MAIYULAO_SKIP_VERIFY=1 to override)."
                }
            }
            foreach ($Line in (Get-Content $SumsPath)) {
                $Parts = $Line.Trim() -split '\s+'
                if ($Parts.Count -ge 2) {
                    $FileName = $Parts[1].TrimStart('*')
                    if ($FileName -eq $Asset) {
                        $ExpectedHash = $Parts[0].ToLowerInvariant()
                        break
                    }
                }
            }
            if (-not $ExpectedHash) {
                throw "No SHA256 entry found for $Asset in SHA256SUMS.txt. Refusing to install."
            }
            if ($ExpectedHash -notmatch '^[0-9a-f]{64}$') {
                throw "Invalid SHA256 format for ${Asset}: $ExpectedHash. Refusing to install."
            }
        }
        $ActualHash = (Get-FileHash -Path $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($ActualHash -ne $ExpectedHash) {
            throw "SHA256 mismatch for ${Asset}: expected $ExpectedHash, got $ActualHash"
        }
        Write-Host "SHA256 verified: $ActualHash"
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
