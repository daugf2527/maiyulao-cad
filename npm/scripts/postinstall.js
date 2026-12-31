"use strict";

const crypto = require("crypto");
const fs = require("fs");
const https = require("https");
const os = require("os");
const path = require("path");
const { execFileSync } = require("child_process");

const pkg = require("../../package.json");
const VERSION = pkg.version;
const REPO = "daugf2527/maiyulao-cad";
const MAX_REDIRECTS = 10;
const HEX64_RE = /^[0-9a-f]{64}$/;
const CARGO_INSTALL_HINT =
  "cargo install --git https://github.com/daugf2527/maiyulao-cad --no-default-features --features cli --bin maiyulao-cad";

// Extract a ZIP without relying on Expand-Archive (PowerShell 5+ only; absent
// on stock Windows 7/8). Prefer .NET ZipFile (PS 2.0 + .NET 4.5+), then fall
// back to the Shell.Application COM extractor available since Windows XP.
const WINDOWS_ZIP_EXTRACT_SCRIPT = [
  "$ErrorActionPreference = 'Stop'",
  "$archive = $env:MYL_ARCHIVE",
  "$dest = $env:MYL_DEST",
  "$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ('myl-zip-' + [System.Guid]::NewGuid().ToString('N'))",
  "$extracted = $false",
  "try {",
  "  [void][System.Reflection.Assembly]::LoadWithPartialName('System.IO.Compression.FileSystem')",
  "  [System.IO.Compression.ZipFile]::ExtractToDirectory($archive, $tmp)",
  "  Get-ChildItem -LiteralPath $tmp -Force | ForEach-Object { Move-Item -LiteralPath $_.FullName -Destination $dest -Force }",
  "  $extracted = $true",
  "} catch {",
  "  $extracted = $false",
  "} finally {",
  "  if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue }",
  "}",
  "if (-not $extracted) {",
  "  $shell = New-Object -ComObject Shell.Application",
  "  $zip = $shell.NameSpace($archive)",
  "  $dst = $shell.NameSpace($dest)",
  "  if ($zip -eq $null -or $dst -eq $null) { throw ('Unable to open archive: ' + $archive) }",
  "  $expected = @($zip.Items()).Count",
  "  foreach ($item in @($zip.Items())) { $dst.CopyHere($item, 0x14) }",
  "  $deadline = (Get-Date).AddSeconds(120)",
  "  $prevBytes = -1",
  "  $stable = 0",
  "  while ((Get-Date) -lt $deadline) {",
  "    $files = @(Get-ChildItem -LiteralPath $dest -Recurse -Force -File -ErrorAction SilentlyContinue)",
  "    $count = @(Get-ChildItem -LiteralPath $dest -Force -ErrorAction SilentlyContinue).Count",
  "    $bytes = ($files | Measure-Object -Property Length -Sum).Sum",
  "    if ($null -eq $bytes) { $bytes = 0 }",
  "    if ($count -ge $expected) {",
  "      if ($bytes -eq $prevBytes -and $bytes -gt 0) { $stable++ } else { $stable = 0 }",
  "      if ($stable -ge 2) { break }",
  "    }",
  "    $prevBytes = $bytes",
  "    Start-Sleep -Milliseconds 200",
  "  }",
  "  $count = @(Get-ChildItem -LiteralPath $dest -Force -ErrorAction SilentlyContinue).Count",
  "  if ($count -lt $expected -or $stable -lt 2) { throw ('Timed out extracting archive: ' + $archive) }",
  "}",
].join("\n");

const TARGET_MAP = {
  "linux:x64": { target: "linux-x86_64", ext: "tar.gz", bin: "maiyulao-cad" },
  "linux:arm64": { target: "linux-aarch64", ext: "tar.gz", bin: "maiyulao-cad" },
  "android:arm64": { target: "android-aarch64", ext: "tar.gz", bin: "maiyulao-cad" },
  "darwin:arm64": { target: "darwin-arm64", ext: "tar.gz", bin: "maiyulao-cad" },
  "darwin:x64": { target: "darwin-x86_64", ext: "tar.gz", bin: "maiyulao-cad" },
  "win32:x64": { target: "windows-x86_64", ext: "zip", bin: "maiyulao-cad.exe" },
};

const WIN7_SPEC = {
  target: "windows-x86_64-win7",
  ext: "zip",
  bin: "maiyulao-cad.exe",
};

// Fallback pinned checksums for official releases when GitHub SHA256SUMS.txt cannot be reached directly
const BUILTIN_SHA256 = {
  "14.0.0": {
    "maiyulao-cad-v14.0.0-android-aarch64.tar.gz":
      "9f484087917db902ff758dd72f04a2389b35a82a0d9cd8ee30936968af6241e0",
    "maiyulao-cad-v14.0.0-darwin-arm64.tar.gz":
      "b6210cd2666a284ec74221dc0fd77f6ac2d2d23b1f866239dd770a8d1b7b1dba",
    "maiyulao-cad-v14.0.0-darwin-x86_64.tar.gz":
      "fecaf9a64d09269ffd998aac7e5f9d368f95b9312a4234a3419eab0be29b88c4",
    "maiyulao-cad-v14.0.0-linux-aarch64.tar.gz":
      "6a9bca26041b735e5ec19b105f4c84650183d2f9b59e8f8930f6f06ca92f277a",
    "maiyulao-cad-v14.0.0-linux-x86_64.tar.gz":
      "8ae1d8ad7809acae35a7930a2c1c1c6a0e756e2d4de79774f6a333823a17f84f",
    "maiyulao-cad-v14.0.0-windows-x86_64.zip":
      "73e79acdbef5af1188137392dacd2b3dd4134e694b6661122b19a6418ad5c4d7",
    "maiyulao-cad-v14.0.0-windows-x86_64-win7.zip":
      "3a6c0e9c39616fb8f622df46b466f3a834b2dc058f026ef6f813e79d47f0eb04",
  },
  "13.5.0": {
    "maiyulao-cad-v13.5.0-android-aarch64.tar.gz":
      "f37e2ba567f320a6aa8539167e0578d2052f75b50cc1932beb492793bbe0b8b7",
    "maiyulao-cad-v13.5.0-darwin-arm64.tar.gz":
      "0b36b4392776c748e0816344ebf7f51c467e9cff2198386165e62cf2f02a842e",
    "maiyulao-cad-v13.5.0-darwin-x86_64.tar.gz":
      "0b8beaa522b689395f6662a21cb0a6c9446c731e4e816f2b7e657c9b8f071459",
    "maiyulao-cad-v13.5.0-linux-aarch64.tar.gz":
      "2808b9b09243c87e237fed519895dcbb096f526d8ce0a9dd7bba06080c559be6",
    "maiyulao-cad-v13.5.0-linux-x86_64.tar.gz":
      "75a9b7e7f6f839c4f62b0043a97dabbe96a4c359ef81ed7950dd71f93bfacc79",
    "maiyulao-cad-v13.5.0-windows-x86_64.zip":
      "f8016454cc9305946f9c25488f83ac290ba5313684749edd82d9ad45a6cca611",
    "maiyulao-cad-v13.5.0-windows-x86_64-win7.zip":
      "0e7199efb401c02f1f72d8758b70b43e81efc86e930ccfa3eceb9f08795bab2c",
  },
  "13.3.0": {
    "maiyulao-cad-v13.3.0-android-aarch64.tar.gz":
      "15e2654b78a1552eb012653321dc41c3b643575636e14250887d13dffe532bbd",
    "maiyulao-cad-v13.3.0-darwin-arm64.tar.gz":
      "6ed6516077cf0782c02314361b2879b7750fadf9ef34a5f073e012f0c843feb0",
    "maiyulao-cad-v13.3.0-darwin-x86_64.tar.gz":
      "6f12ba43a800f8940e58ba5cc9af2c594e8e0cf4b42fa208a5bd964923b332cd",
    "maiyulao-cad-v13.3.0-linux-aarch64.tar.gz":
      "a440c9d0377aa478727e607720ae81ac83245e457b2ba86eae00566b323ee0b5",
    "maiyulao-cad-v13.3.0-linux-x86_64.tar.gz":
      "109be7c2a24a6dce7391df651a4b6561107f75438dc358c69561112623c113f4",
    "maiyulao-cad-v13.3.0-windows-x86_64.zip":
      "da5bbf367cb66350f8cbee59eff640a1eccc5889fdaa4ca840b0296714ad16f5",
    "maiyulao-cad-v13.3.0-windows-x86_64-win7.zip":
      "df86eade0e0f1e1985d3a87a03229fb0f3388b91891983cf72149039617ca80d",
  },
  "13.1.0": {
    "maiyulao-cad-v13.1.0-android-aarch64.tar.gz":
      "1974962d8f091975f6ce630988b2536744182574e8feb7ddb22850a48bed92c5",
    "maiyulao-cad-v13.1.0-darwin-arm64.tar.gz":
      "cc758d3d12170f95f031d08670f208b514efb0b27f0e8443de9f3528a34ed2bc",
    "maiyulao-cad-v13.1.0-darwin-x86_64.tar.gz":
      "6b8b59f53ed9538e0dcbf005236c8ca0b014ad036f62c51a8a7a723496a4f02e",
    "maiyulao-cad-v13.1.0-linux-aarch64.tar.gz":
      "86f7c9ac31a4c71cc6a1be91ccfcd98bb78a71b5aa3aa4eb3e58efde87b0732f",
    "maiyulao-cad-v13.1.0-linux-x86_64.tar.gz":
      "7396b5508a816da5b36a95a750e28374937af01756f9c1fdb44e248197b4eb8e",
    "maiyulao-cad-v13.1.0-windows-x86_64.zip":
      "b16ed3f8b23074da9bd616d218eac728d3216384932f89a96ce3d57706aaaf7d",
    "maiyulao-cad-v13.1.0-windows-x86_64-win7.zip":
      "c39a4e8f84e92eab6cd25da99258915105cb6ac75c0c4703c5d7d93cb0a0ecaa",
  },
  "13.0.0": {
    "maiyulao-cad-v13.0.0-android-aarch64.tar.gz":
      "bbcba7e20324546f10e6d9d3646cb8f55d26950064fbfbbcd141ee4879f3d2fc",
    "maiyulao-cad-v13.0.0-darwin-arm64.tar.gz":
      "14f4094bd621df08d22d234cc749a427b2f4fba8a4ac9fd0efd0688d0d89ce0d",
    "maiyulao-cad-v13.0.0-darwin-x86_64.tar.gz":
      "59613e830540b954e955d8cead5262854164261a7e5b1f6ff6ce340db3dc8690",
    "maiyulao-cad-v13.0.0-linux-aarch64.tar.gz":
      "765217daa686ee5b3e52f1d705d0f6d0b78b3e108e4d1131447c8111e7781497",
    "maiyulao-cad-v13.0.0-linux-x86_64.tar.gz":
      "5328db87283e2ac0bd1530e2db1a2f89b9207d96ef5be0bcafd6003765494017",
    "maiyulao-cad-v13.0.0-windows-x86_64.zip":
      "69ff50dfda44d82e37dcc266e13c41d417424918770192fdfc614cf8811d5232",
    "maiyulao-cad-v13.0.0-windows-x86_64-win7.zip":
      "8c7e4878c74ea9de8c02ebed42fc212deffc523a7463afd051e9d0a967bffb52",
  },
  "12.5.0": {
    "maiyulao-cad-v12.5.0-android-aarch64.tar.gz":
      "577cdfe559902cb8684b4b171de35f41c76c6619b13dda13eb9b7fcb7cce085b",
    "maiyulao-cad-v12.5.0-darwin-arm64.tar.gz":
      "cf7c467c8e8a0ed60685c1f86e565e8ded9f3d0b5ed7ef9888809022dd10b072",
    "maiyulao-cad-v12.5.0-darwin-x86_64.tar.gz":
      "11707ec17ea3be1bebe5d32cd08a48e68570903deb9f13359e896db5876b7b0c",
    "maiyulao-cad-v12.5.0-linux-aarch64.tar.gz":
      "2f7edf009bf2ac1707c6ec9f40562cf8c24d642e85d2e4615ee479b23b037407",
    "maiyulao-cad-v12.5.0-linux-x86_64.tar.gz":
      "b4c3296dc28ff7c04ceca2f26a9be1cfbd983c182021972ef34eb9a3d777eb1b",
    "maiyulao-cad-v12.5.0-windows-x86_64.zip":
      "d6e48ebb4218c2540ee635dc0b35397f13ef27e816ded678d4ab4601a643fdc4",
    "maiyulao-cad-v12.5.0-windows-x86_64-win7.zip":
      "ae4fd68d4472013fac26d80625d75bdfffa2dd31a11cee02dd80f1fb23a10d00",
  },
  "12.4.0": {
    "maiyulao-cad-v12.4.0-android-aarch64.tar.gz":
      "2a659ffe1e37b8703a5124bb2d2bdcb3afe4088f72dd14121884589c9537ead0",
    "maiyulao-cad-v12.4.0-darwin-arm64.tar.gz":
      "303587444ad9cb7ee35e8a5a7ba44b56144c9e55433602398bcfa9e0a07ec019",
    "maiyulao-cad-v12.4.0-darwin-x86_64.tar.gz":
      "a226d587ba241480c366f3c53da7b6f7ddd6fa50de5b1740c50d48cd5336f974",
    "maiyulao-cad-v12.4.0-linux-aarch64.tar.gz":
      "9266bb4792e98147c0abff4f57bec5f869f64b2a11aec654efc1b57c1cc04bb3",
    "maiyulao-cad-v12.4.0-linux-x86_64.tar.gz":
      "a5a9576d318004061eb8aa0f8165cff93bb7341c012207e4c1c86bc5e2d70acc",
    "maiyulao-cad-v12.4.0-windows-x86_64.zip":
      "b794827a5276d3678a35f3727581d2d6a8c136140bada6f209edd5d2f48648dc",
    "maiyulao-cad-v12.4.0-windows-x86_64-win7.zip":
      "ff5ee6cce361e4ca506c8bd54c9e7a3919bc2d722c42c7f5111a8c8c4ce3158b",
  },
  "12.3.0": {
    "maiyulao-cad-v12.3.0-android-aarch64.tar.gz":
      "e0841cf727e7ca0e5bb2f4c2f265f5f1770478d6381d0c984fed4be83680fa49",
    "maiyulao-cad-v12.3.0-darwin-arm64.tar.gz":
      "ba21fb76ef37a5e208793e10c8921b6d4f1cfaff8a78888b19049fd5afacfb97",
    "maiyulao-cad-v12.3.0-darwin-x86_64.tar.gz":
      "5a0dc053177e816d2e43c405256ee9e66935627acd9155df36d4ebf149736fa8",
    "maiyulao-cad-v12.3.0-linux-aarch64.tar.gz":
      "ab95a4b7d15bfeb54e6a8ca96c6dda972bcfcf06e0a0e4786458c33c5b2012b0",
    "maiyulao-cad-v12.3.0-linux-x86_64.tar.gz":
      "5f033a7c6a40f38375d9b3ce964825a30331598d1bbc2cc81a09b8d0b476c6e0",
    "maiyulao-cad-v12.3.0-windows-x86_64.zip":
      "a2d443177cfc341f5e809c9df3a8cbfd558b98827cb0918becea226b30c63e28",
    "maiyulao-cad-v12.3.0-windows-x86_64-win7.zip":
      "16860331639a7ea9421b55b785fdffedb27f8811c64d5e9cff1832a4d1c38a6a",
  },
  "12.2.0": {
    "maiyulao-cad-v12.2.0-android-aarch64.tar.gz":
      "4076d71d1519b481af9181734686b835289f9d94b8d0181bae258db0f73290fc",
    "maiyulao-cad-v12.2.0-darwin-arm64.tar.gz":
      "fbe0930960464eea788ca93009097ec3efd49127a55e20a528f8993b764504c4",
    "maiyulao-cad-v12.2.0-darwin-x86_64.tar.gz":
      "9c2c9ae031fd4703476afb83e3af2ad06a8e3a658c453998aff3ac40e64c4c39",
    "maiyulao-cad-v12.2.0-linux-aarch64.tar.gz":
      "31f81f72bc0eb9a8d28c774812b161361e34dff9d8c402ef5d3258238c0e9825",
    "maiyulao-cad-v12.2.0-linux-x86_64.tar.gz":
      "796e1a37c8df9c12e154f34d4fba290786221c36b100d2a24412250622b97173",
    "maiyulao-cad-v12.2.0-windows-x86_64.zip":
      "da06d0935dc5601a605de5014409aaf894f0e9c6d02c767954ad0e58b4f38eae",
    "maiyulao-cad-v12.2.0-windows-x86_64-win7.zip":
      "563a4e81d320b4132ba73797981bcf4028d1bbef3e9a2c357ca88bf90c790d54",
  },
  "12.0.0": {
    "maiyulao-cad-v12.0.0-android-aarch64.tar.gz":
      "75eb1cbca061aa867fdb29ec36f1e7f1dff69bfa7b4755edb5cbf9c0d45ab361",
    "maiyulao-cad-v12.0.0-darwin-arm64.tar.gz":
      "b9d894686cbf13bd963af7b6fdcf6927e8a7ac4536ed5d5305ba9bb58af207e6",
    "maiyulao-cad-v12.0.0-darwin-x86_64.tar.gz":
      "f962e6f1eaffb89c646714af1da2acfe19b2825ce54aa5a0d85c4c52c6a1513a",
    "maiyulao-cad-v12.0.0-linux-aarch64.tar.gz":
      "928885c0bb04f78ce3714c295e3d36d84251e7b1f7d04578a7fd94d90f2c90dd",
    "maiyulao-cad-v12.0.0-linux-x86_64.tar.gz":
      "486a1187429b89cfddefd849efade6fdc928f84421be8a9dad12b489ba263da2",
    "maiyulao-cad-v12.0.0-windows-x86_64.zip":
      "79f54ec51bd602f2ac6b1a3a634ffe06c2aca63a0891a2bb3e23d4cb4fc1b109",
    "maiyulao-cad-v12.0.0-windows-x86_64-win7.zip":
      "87e5d7cdce5f097177698e74a383ac6e1645ff71db1cb5bc08884922320bd24f",
  },
  "11.7.0": {
    "maiyulao-cad-v11.7.0-android-aarch64.tar.gz":
      "829bd365b9b372d8b3d79b2251717f7f16cc54ff5f4005455aec100ef76a1793",
    "maiyulao-cad-v11.7.0-darwin-arm64.tar.gz":
      "be66298cd6f9469b332faea8d41121a730c732e09605f804ae0b06ba490c98d9",
    "maiyulao-cad-v11.7.0-darwin-x86_64.tar.gz":
      "b2821a4f47d59a1374c345c9dba7c7cc2d7a6d59a130b0a3b69f923e983500c6",
    "maiyulao-cad-v11.7.0-linux-aarch64.tar.gz":
      "b566373bb590e657c35bc3de1539713623ed8e8df7226a7fc37626bdaf392dcc",
    "maiyulao-cad-v11.7.0-linux-x86_64.tar.gz":
      "0059698a7faa348aeaf19e362db23e24e908844abb048b5137841e8dfe2e8d87",
    "maiyulao-cad-v11.7.0-windows-x86_64.zip":
      "876cdcc2ffd21cef87bee25245bb1a7b95596f1ef9e7444cfe99b7c0b1ff0433",
    "maiyulao-cad-v11.7.0-windows-x86_64-win7.zip":
      "1bdb0bb59973ec64c4decdfb77dad65005acd80859dc29b5e91df05c872509db",
  },
  "11.6.0": {
    "maiyulao-cad-v11.6.0-android-aarch64.tar.gz":
      "ab90c781b4be1bd4f838700a91de4b856888c7877c584f5f5d46bb68e82483f8",
    "maiyulao-cad-v11.6.0-darwin-arm64.tar.gz":
      "96c3fb4f0102c6d9778155b5d7b31d49e7e0f9a549ded3f485059693d057417a",
    "maiyulao-cad-v11.6.0-darwin-x86_64.tar.gz":
      "43cb426f4291dcb75a6645f4c379f2a240ebec7b31a3a646ede446200ab9e97c",
    "maiyulao-cad-v11.6.0-linux-aarch64.tar.gz":
      "28f9f5c9d8167485c5b314de70a289fd5aff05b6f58fff71eccea70f72e67862",
    "maiyulao-cad-v11.6.0-linux-x86_64.tar.gz":
      "f735458bb5c5b9f8b88a8459936a29c6e70169a58fc261aad55842a547e4f4e3",
    "maiyulao-cad-v11.6.0-windows-x86_64.zip":
      "319edcc13256c96bff615212f9de1e9bb3abf3bc6fc11312c1bb343df59515ee",
    "maiyulao-cad-v11.6.0-windows-x86_64-win7.zip":
      "744034fc2507b6713ee3505bdcd2b132829eaec8bf342797505b0639abc71d26",
  },
  "11.5.0": {
    "maiyulao-cad-v11.5.0-android-aarch64.tar.gz":
      "b38824c1da2c8c3d7e3d72c52ad6f8819d2ddd49eecfc71d38c118ab32415f36",
    "maiyulao-cad-v11.5.0-darwin-arm64.tar.gz":
      "1b0d4cd8ac5acfe330d5d1464296965e02ca03a6ab9a96960bb72e8031263f17",
    "maiyulao-cad-v11.5.0-darwin-x86_64.tar.gz":
      "7bcce3fe27465d6dc7f9ced612008f0723435d525764953a99ba8b85af4e9115",
    "maiyulao-cad-v11.5.0-linux-aarch64.tar.gz":
      "dc0b94c85b8bd82b040615863305b98ab434410c4be86bc0cf879ab2ede2f87c",
    "maiyulao-cad-v11.5.0-linux-x86_64.tar.gz":
      "2ec4675622644f92572b8ff3ac9fbe68a12a69ce41095c7f389cd1601ca02744",
    "maiyulao-cad-v11.5.0-windows-x86_64.zip":
      "9f65609cd6aed8056e5ae088a5d50c7da3278a2d476bb9c2fc2733c87970c9e3",
    "maiyulao-cad-v11.5.0-windows-x86_64-win7.zip":
      "2769c53cd073252b99525c6fca8d67c41593001d61a5b22d7b1068d7cf476861",
  },
  "11.4.0": {
    "maiyulao-cad-v11.4.0-android-aarch64.tar.gz":
      "b228c00021726fa8cf8fbef52b87b4f57b3c1ce9476b9ec4bc7e80c1b5c9a2ec",
    "maiyulao-cad-v11.4.0-darwin-arm64.tar.gz":
      "f865b12ccba786a966cdd1bb0b5aee42958029cf47e6f9bc30c12140bd40e0fd",
    "maiyulao-cad-v11.4.0-darwin-x86_64.tar.gz":
      "27f0520bd2c467a33408da15c5a4ba2e706e652b4337ae3d7e7abbf853f3df68",
    "maiyulao-cad-v11.4.0-linux-aarch64.tar.gz":
      "4c995afa6aabaae35546b178679c0dbc4dd1397f267a7d557b3852310c6bdd7d",
    "maiyulao-cad-v11.4.0-linux-x86_64.tar.gz":
      "7cf015514d53d84ae1c4f1c4407c1dd751ceeb97ed704f7ca4028168da63cdb7",
    "maiyulao-cad-v11.4.0-windows-x86_64.zip":
      "3ccc89ca5f57eb56f79074996aaed039171c26145e8521aabefd57e35f530238",
    "maiyulao-cad-v11.4.0-windows-x86_64-win7.zip":
      "003f6e20b26719febc2fb75b5a46c613f7d45d0cc82a62dab864eed72c58ca99",
  },
  "11.3.1": {
    "maiyulao-cad-v11.3.1-android-aarch64.tar.gz":
      "f904e7fd7d049b7ae7fde70245d49c7d3d5dd25756e757e781f2356faf058551",
    "maiyulao-cad-v11.3.1-darwin-arm64.tar.gz":
      "75eada5698a24e1d0888af79f92a1d05f4e30b13527b5364c3dfda98456a3698",
    "maiyulao-cad-v11.3.1-darwin-x86_64.tar.gz":
      "ceb2a6bb612db0e5b85bde8edef2d8004c59057968b6cdddf08df9176d674a08",
    "maiyulao-cad-v11.3.1-linux-aarch64.tar.gz":
      "4e3138b1391447c70fe2b678eaf1ca14a9f34b38cf4193f136fc42ff4531fee7",
    "maiyulao-cad-v11.3.1-linux-x86_64.tar.gz":
      "d12e4a7eb5ccd3a5ab0da01088acb72f49f02904f6e4496b4ee59660d3ccc700",
    "maiyulao-cad-v11.3.1-windows-x86_64.zip":
      "1a31d6356c8d5c498da5bb859aa0fd7e5d33aaa9f9cd7605cd1843e853d1e4cf",
    "maiyulao-cad-v11.3.1-windows-x86_64-win7.zip":
      "4db83234677c64b569a3f7bc1304c23bd2a687b928e5266c4a105286ac0a03dc",
  },
  "11.2.1": {
    "maiyulao-cad-v11.2.1-android-aarch64.tar.gz":
      "021656b853206f1ddef0ff63b713420898a37cc78ca0581c9604fe8638deadb8",
    "maiyulao-cad-v11.2.1-darwin-arm64.tar.gz":
      "72bb146d0b78013f76b27d6fe750117fd76d0904d89816a8388a565b5505a72c",
    "maiyulao-cad-v11.2.1-linux-aarch64.tar.gz":
      "58cb771c6f98e89997b22d19908750354b74058999f06e13779195b3c45d5ec6",
    "maiyulao-cad-v11.2.1-linux-x86_64.tar.gz":
      "ecb008ad96ed09abfe88222c5d081873ff434ca9f471290a33181b43c904476d",
    "maiyulao-cad-v11.2.1-windows-x86_64.zip":
      "59d0020a8196f5c6fafc4daa9f48d7f264d67152ef0fa2ca9a7cecc48c9f2847",
  },
  "11.1.0": {
    "maiyulao-cad-v11.1.0-android-aarch64.tar.gz":
      "b3ea6805f78948dba4cc6c40c62db54a6e7310264083775cf6adc56c004a0e2d",
    "maiyulao-cad-v11.1.0-darwin-arm64.tar.gz":
      "c2cb77959af6886a3b1e0d1365da588e7352b4f611186140f3b553e1b10c2eb4",
    "maiyulao-cad-v11.1.0-darwin-x86_64.tar.gz":
      "08f180d3034bf6964c0472e98a64cb51ae7ba7cd392fd707670ee1729a1410fb",
    "maiyulao-cad-v11.1.0-linux-aarch64.tar.gz":
      "cf095a0e3fbe61b21ab35e0e1384e73b484828929c98c6851c1517584f80487f",
    "maiyulao-cad-v11.1.0-linux-x86_64.tar.gz":
      "2867796cc28535ae89ece9fbf975c475862318fc29f90cfaf91288dcfb49b77a",
    "maiyulao-cad-v11.1.0-windows-x86_64.zip":
      "93341e4f2582a1387fb5f956eb569a86cd48147c48cddc305a01250fabb799b9",
  },
  "11.0.0": {
    "maiyulao-cad-v11.0.0-android-aarch64.tar.gz":
      "866662aa06af781fe955644f60ed2365dea27a11338d50fc3d1590387552f20f",
    "maiyulao-cad-v11.0.0-darwin-arm64.tar.gz":
      "1bd8521f1d3a6844c96eb697a351ca37c7408346ae094e696c5ec720c129a6d0",
    "maiyulao-cad-v11.0.0-darwin-x86_64.tar.gz":
      "a8f135588f23b61328eb45a911b2f9580f1dcd2b21c3182871c653e49c093ee6",
    "maiyulao-cad-v11.0.0-linux-aarch64.tar.gz":
      "0f6331a0dc49430799b7b12baa0d51da6d50bdacae9cbcf43cf6704146707e1a",
    "maiyulao-cad-v11.0.0-linux-x86_64.tar.gz":
      "fd072a947acfe0b67a0ae2b59d2e7451dad71d99b9b119dda88d17e5594f84ed",
    "maiyulao-cad-v11.0.0-windows-x86_64.zip":
      "b1d0b8d096a6f429cddf8f2abd1bf904eef7b7cf5fe58363451d4f6da24fd947",
  },
  "10.0.0": {
    "maiyulao-cad-v10.0.0-android-aarch64.tar.gz":
      "e3c78bd2b06e663435a0c7fb0e71de0ffa3de89826da74852c88764a83ebc660",
    "maiyulao-cad-v10.0.0-darwin-arm64.tar.gz":
      "27818a793faabd08303aea69d6b9092287f630af20284d5664ec4a92b9edf458",
    "maiyulao-cad-v10.0.0-darwin-x86_64.tar.gz":
      "507dbca89badb061a1f56db407adb4e780cb5ca8605464416bee91e088bafb4f",
    "maiyulao-cad-v10.0.0-linux-aarch64.tar.gz":
      "5432a27931f2875d140984ad0ca9e0df26f1fa143ae68ac57e368f8b4db578b9",
    "maiyulao-cad-v10.0.0-linux-x86_64.tar.gz":
      "e74c7681962760e3b4344418d71ee81bade0e4f3211d122bbb4606f65253e474",
    "maiyulao-cad-v10.0.0-windows-x86_64.zip":
      "8b0bb3e43e72c0cb8c16513380a5a09be245aadc471206ea21eba430fe5022ea",
  },
  "8.0.2": {
    "maiyulao-cad-v8.0.2-android-aarch64.tar.gz":
      "3f5e0e6c3c0e4b758c29288aac3ff675a5265f80c951776656fd07c0d3ba8feb",
    "maiyulao-cad-v8.0.2-darwin-arm64.tar.gz":
      "8fc2b9ec07bc067d35519883dca3e6ef1dabe5ec2364c21b7954c35cd6666ebe",
    "maiyulao-cad-v8.0.2-darwin-x86_64.tar.gz":
      "1cd318e9f12f23c09f3030d55bf2b2b52b5289a8dea00110629a0112befaaea2",
    "maiyulao-cad-v8.0.2-linux-aarch64.tar.gz":
      "16ae457d4771563600e3357379fecf56e1bd351f27e5ea9b77c0f600e0a1df72",
    "maiyulao-cad-v8.0.2-linux-x86_64.tar.gz":
      "4b52723ffdcfbfa79938eb6a4aa1e22cd6b96c7cf114a067fdfa5f3d683e8b6f",
    "maiyulao-cad-v8.0.2-windows-x86_64.zip":
      "ddebfdcd01701b5cb07cc7a051654b96fe7e23905189c51233c1a5f9534694a5",
  },
  "8.0.1": {
    "maiyulao-cad-v8.0.1-android-aarch64.tar.gz":
      "c97da098f27fe98e71d82b106eaa107f5d8eb4478d2e418a979b1748899c283e",
    "maiyulao-cad-v8.0.1-darwin-arm64.tar.gz":
      "af93c4e7bbb8bfc3ecdc14f6d45c45e448d09a2150c26a66adf37cb9a3ba404f",
    "maiyulao-cad-v8.0.1-darwin-x86_64.tar.gz":
      "6ec185090d6236bfeb23edd782ad46b9b78b5a3c0099aec7367d800e736fd548",
    "maiyulao-cad-v8.0.1-linux-aarch64.tar.gz":
      "8f44a38acdcab036e414e0da042d695bfadde670a1293912a87338649959bc4a",
    "maiyulao-cad-v8.0.1-linux-x86_64.tar.gz":
      "324f88e6779ef6cf91d92f87cece763317077dc2eba55054042ab344e99d0de9",
    "maiyulao-cad-v8.0.1-windows-x86_64.zip":
      "37df9225236d2b7cf35c8563908822b1a999a0c6491f10defe1598df1f1fbbe2",
  },
};

function selectTargetSpec(
  platform = process.platform,
  arch = process.arch,
  env = process.env,
  osRelease = os.release()
) {
  const key = `${platform}:${arch}`;
  if (key === "win32:x64") {
    const major = Number(String(osRelease || "").split(".")[0]);
    const isWin7 = env.MAIYULAO_CAD_WIN7 === "1" || (Number.isFinite(major) && major > 0 && major < 10);
    return isWin7 ? WIN7_SPEC : TARGET_MAP[key];
  }
  return TARGET_MAP[key] || null;
}

function parseSha256Sums(content, filename) {
  for (const line of content.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const match = trimmed.match(/^([0-9a-fA-F]{64})\s+\*?(.+)$/);
    if (match && match[2].trim() === filename) {
      return match[1].toLowerCase();
    }
  }
  return null;
}

function fileSha256(filePath) {
  return new Promise((resolve, reject) => {
    const hash = crypto.createHash("sha256");
    const stream = fs.createReadStream(filePath);
    stream.on("data", (chunk) => hash.update(chunk));
    stream.on("end", () => resolve(hash.digest("hex").toLowerCase()));
    stream.on("error", reject);
  });
}

function httpsGet(targetUrl, redirects = 0, timeoutMs = 30000) {
  return new Promise((resolve, reject) => {
    if (redirects > MAX_REDIRECTS) {
      return reject(new Error("Too many redirects"));
    }
    let parsed;
    try {
      parsed = new URL(targetUrl);
    } catch (_err) {
      return reject(new Error(`Invalid URL: ${targetUrl}`));
    }
    if (parsed.protocol !== "https:") {
      return reject(new Error(`Refusing non-HTTPS URL: ${targetUrl}`));
    }

    const req = https.get(
      parsed,
      { headers: { "User-Agent": `maiyulao-cad-npm/${VERSION}` }, timeout: timeoutMs },
      (res) => {
        if (
          res.statusCode &&
          res.statusCode >= 300 &&
          res.statusCode < 400 &&
          res.headers.location
        ) {
          res.resume();
          let nextUrl;
          try {
            nextUrl = new URL(res.headers.location, parsed).toString();
          } catch (_err) {
            return reject(new Error(`Invalid redirect location: ${res.headers.location}`));
          }
          return resolve(httpsGet(nextUrl, redirects + 1, timeoutMs));
        }
        if (res.statusCode !== 200) {
          res.resume();
          return reject(new Error(`HTTP ${res.statusCode} fetching ${targetUrl}`));
        }
        resolve(res);
      }
    );
    req.on("error", reject);
    req.on("timeout", () => {
      req.destroy(new Error("Request timed out"));
    });
  });
}

async function download(targetUrl, destPath) {
  const res = await httpsGet(targetUrl);
  await new Promise((resolve, reject) => {
    const out = fs.createWriteStream(destPath);
    res.pipe(out);
    res.on("error", reject);
    out.on("finish", () => out.close((closeErr) => (closeErr ? reject(closeErr) : resolve())));
    out.on("error", reject);
  });
}

async function fetchText(targetUrl, timeoutMs = 20000) {
  const res = await httpsGet(targetUrl, 0, timeoutMs);
  return new Promise((resolve, reject) => {
    const chunks = [];
    res.on("data", (chunk) => chunks.push(chunk));
    res.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    res.on("error", reject);
  });
}

async function resolveExpectedSha256(asset, officialSumsUrl, proxy) {
  const builtin = BUILTIN_SHA256[VERSION] && BUILTIN_SHA256[VERSION][asset];
  if (builtin) {
    const norm = String(builtin).toLowerCase();
    if (!HEX64_RE.test(norm)) {
      throw new Error(`Invalid built-in SHA-256 format for ${asset}`);
    }
    console.log(`[maiyulao-cad] Using built-in official SHA-256 checksum for v${VERSION} (${asset}).`);
    return norm;
  }

  const bundledSumsPath = path.join(__dirname, "SHA256SUMS.txt");
  if (fs.existsSync(bundledSumsPath)) {
    const bundled = parseSha256Sums(fs.readFileSync(bundledSumsPath, "utf8"), asset);
    if (bundled && HEX64_RE.test(bundled)) {
      console.log(`[maiyulao-cad] Using bundled package SHA256SUMS.txt checksum for ${asset}.`);
      return bundled;
    }
  }

  let sumsText;
  try {
    sumsText = await fetchText(officialSumsUrl, 20000);
  } catch (err) {
    if (proxy) {
      const proxySumsUrl = `${proxy}/${officialSumsUrl}`;
      console.warn(
        `[maiyulao-cad] Direct fetch of official SHA256SUMS.txt failed (${err.message}); ` +
          `using user-specified GH_PROXY (${proxy}) for SHA256SUMS.txt.`
      );
      sumsText = await fetchText(proxySumsUrl, 20000);
    } else {
      throw err;
    }
  }

  const parsed = parseSha256Sums(sumsText, asset);
  if (parsed && HEX64_RE.test(parsed)) {
    return parsed;
  }
  throw new Error(`No valid 64-hex SHA256 entry found for ${asset} in SHA256SUMS.txt`);
}

function withStagingDir(vendorDir, fn) {
  fs.mkdirSync(vendorDir, { recursive: true });
  const staging = fs.mkdtempSync(path.join(vendorDir, ".provision-"));
  try {
    return fn(staging);
  } finally {
    fs.rmSync(staging, { recursive: true, force: true });
  }
}

// Move one staged entry over an existing destination. POSIX rename(2) replaces
// an existing file atomically, but fails on non-empty directories (ENOTEMPTY)
// and on type mismatches; Windows rename fails whenever the destination exists.
function replaceEntry(src, dest, platform) {
  let dst = null;
  try {
    dst = fs.lstatSync(dest);
  } catch (_err) {
    dst = null;
  }
  if (dst) {
    const srcStat = fs.lstatSync(src);
    if (dst.isDirectory() || !srcStat.isFile() || !dst.isFile()) {
      fs.rmSync(dest, { recursive: true, force: true });
    } else if (platform === "win32") {
      fs.rmSync(dest, { force: true });
    }
  }
  fs.renameSync(src, dest);
}

// Promote extracted files into vendorDir, moving the primary executable last so
// a live POSIX MCP server keeps its old inode and readers never observe a partial tree.
function promoteStagedTree(staging, vendorDir, binName, platform = process.platform, expectedVersion = null) {
  const stagedBin = path.join(staging, binName);
  let st;
  try {
    st = fs.lstatSync(stagedBin);
  } catch (_err) {
    st = null;
  }
  if (!st || !st.isFile()) {
    throw new Error(`Staged archive is missing expected binary: ${binName}`);
  }
  if (platform !== "win32") {
    fs.chmodSync(stagedBin, 0o755);
  }
  if (expectedVersion && !binaryMatchesVersion(stagedBin, expectedVersion)) {
    throw new Error(`Staged binary ${binName} failed version verification for v${expectedVersion}`);
  }
  for (const entry of fs.readdirSync(staging)) {
    if (entry === binName) continue;
    replaceEntry(path.join(staging, entry), path.join(vendorDir, entry), platform);
  }
  replaceEntry(stagedBin, path.join(vendorDir, binName), platform);
}

function outputMatchesVersion(output, version) {
  if (typeof output !== "string" || !version) return false;
  const escaped = String(version).replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  // Accept the plain version, semver build metadata (+...), or the pure-Rust
  // build suffix (-pure-rust-...) emitted by the shipped binary; reject other
  // prereleases and numeric prefix/suffix collisions (e.g. 112.0.0, 12.0.01).
  return new RegExp(`(^|[^0-9A-Za-z.])v?${escaped}(?=$|[\\s+]|-pure-rust)`).test(output);
}

function binaryMatchesVersion(binPath, version) {
  try {
    const out = execFileSync(binPath, ["--version"], {
      encoding: "utf8",
      timeout: 10000,
      stdio: ["ignore", "pipe", "ignore"],
    });
    return outputMatchesVersion(out, version);
  } catch (_err) {
    return false;
  }
}

async function runPostinstall() {
  if (process.env.MAIYULAO_CAD_SKIP_DOWNLOAD === "1") {
    return;
  }

  const platform = process.env.MAIYULAO_CAD_TARGET_PLATFORM || process.platform;
  const arch = process.env.MAIYULAO_CAD_TARGET_ARCH || process.arch;
  const key = `${platform}:${arch}`;
  if (key === "darwin:x64" && VERSION === "11.2.1") {
    console.error(
      "Intel Mac builds are unavailable for v11.2.1. Use https://github.com/daugf2527/maiyulao-cad/releases/tag/v11.1.0"
    );
    process.exit(1);
  }

  const spec = selectTargetSpec(platform, arch, process.env, os.release());
  if (!spec) {
    console.warn(
      `[maiyulao-cad] No prebuilt binary for ${key}. You can build from source with:\n` +
        `  ${CARGO_INSTALL_HINT}`
    );
    return;
  }

  const vendorDir = process.env.MAIYULAO_CAD_VENDOR_DIR
    ? path.resolve(process.env.MAIYULAO_CAD_VENDOR_DIR)
    : path.join(__dirname, "..", "vendor");
  const binDest = path.join(vendorDir, spec.bin);

  const preprovisioned = (process.env.MAIYULAO_CAD_BINARY_PATH || "").trim();
  if (preprovisioned) {
    let st;
    try {
      st = fs.statSync(preprovisioned);
    } catch (_err) {
      st = null;
    }
    if (!st || !st.isFile()) {
      console.error(`[maiyulao-cad] ERROR: MAIYULAO_CAD_BINARY_PATH does not point to a file: ${preprovisioned}`);
      process.exit(1);
    }
    withStagingDir(vendorDir, (staging) => {
      const stagedBin = path.join(staging, spec.bin);
      fs.copyFileSync(preprovisioned, stagedBin);
      promoteStagedTree(staging, vendorDir, spec.bin, platform);
    });
    console.log(`[maiyulao-cad] Provisioned offline binary from MAIYULAO_CAD_BINARY_PATH -> ${binDest}`);
    return;
  }

  if (fs.existsSync(binDest)) {
    if (binaryMatchesVersion(binDest, VERSION)) {
      return;
    }
    console.warn(
      `[maiyulao-cad] Existing binary at ${binDest} does not report v${VERSION}; replacing it.`
    );
  }

  const asset = `maiyulao-cad-v${VERSION}-${spec.target}.${spec.ext}`;
  const defaultBase = `https://github.com/${REPO}/releases/download/v${VERSION}`;
  const customBase = (process.env.MAIYULAO_CAD_DOWNLOAD_BASE || "").replace(/\/+$/, "");
  const officialSumsUrl = customBase
    ? `${customBase}/SHA256SUMS.txt`
    : `${defaultBase}/SHA256SUMS.txt`;
  const proxy = (process.env.GH_PROXY || "").replace(/\/+$/, "");
  const allowMirror = process.env.MAIYULAO_ALLOW_MIRROR === "1";
  const skipVerify = process.env.MAIYULAO_SKIP_VERIFY === "1";

  const downloadUrls = [];
  if (customBase) {
    downloadUrls.push(`${customBase}/${asset}`);
  } else {
    if (proxy) {
      downloadUrls.push(`${proxy}/${defaultBase}/${asset}`);
    }
    downloadUrls.push(`${defaultBase}/${asset}`);
    if (allowMirror) {
      downloadUrls.push(`https://gh-proxy.com/${defaultBase}/${asset}`);
      downloadUrls.push(`https://ghfast.top/${defaultBase}/${asset}`);
    }
  }

  fs.mkdirSync(vendorDir, { recursive: true });
  const archiveDir = fs.mkdtempSync(path.join(vendorDir, ".dl-"));
  const archivePath = path.join(archiveDir, asset);
  let verifyFailed = false;
  try {
    console.log(`[maiyulao-cad] Downloading ${asset}...`);
    let lastErr = null;
    for (const candidate of downloadUrls) {
      try {
        await download(candidate, archivePath);
        lastErr = null;
        break;
      } catch (e) {
        lastErr = e;
        console.warn(`[maiyulao-cad] Download failed (${e.message}), trying next source...`);
      }
    }
    if (lastErr) {
      throw lastErr;
    }

    if (skipVerify) {
      console.warn(
        `[maiyulao-cad] WARNING: Skipping SHA-256 verification because MAIYULAO_SKIP_VERIFY=1 is set!`
      );
    } else {
      try {
        const expectedHash = await resolveExpectedSha256(asset, officialSumsUrl, proxy);
        const actualHash = await fileSha256(archivePath);
        if (!HEX64_RE.test(actualHash) || actualHash !== expectedHash) {
          throw new Error(
            `SHA-256 mismatch for ${asset}: expected ${expectedHash}, got ${actualHash}. Refusing to extract!`
          );
        }
        console.log(`[maiyulao-cad] SHA-256 verified: ${actualHash}`);
      } catch (verifyErr) {
        verifyFailed = true;
        throw verifyErr;
      }
    }

    withStagingDir(vendorDir, (staging) => {
      if (spec.ext === "tar.gz") {
        execFileSync("tar", ["-xzf", archivePath, "-C", staging], { stdio: "inherit" });
      } else {
        execFileSync(
          "powershell.exe",
          [
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            WINDOWS_ZIP_EXTRACT_SCRIPT,
          ],
          {
            stdio: "inherit",
            env: { ...process.env, MYL_ARCHIVE: archivePath, MYL_DEST: staging },
          }
        );
      }
      promoteStagedTree(staging, vendorDir, spec.bin, platform, VERSION);
    });
    fs.rmSync(archiveDir, { recursive: true, force: true });
    console.log(`[maiyulao-cad] Installed native binary -> ${binDest}`);
  } catch (err) {
    fs.rmSync(archiveDir, { recursive: true, force: true });
    if (verifyFailed) {
      console.error(`[maiyulao-cad] ERROR: ${err.message}`);
      process.exit(1);
    }
    console.warn(
      `[maiyulao-cad] Warning: could not download prebuilt binary (${err.message}).\n` +
        `  China mirror tip: GH_PROXY=https://gh-proxy.com MAIYULAO_ALLOW_MIRROR=1 npm rebuild maiyulao-cad\n` +
        `  Or install from source via Cargo: ${CARGO_INSTALL_HINT}`
    );
  }
}

if (require.main === module) {
  runPostinstall();
}

module.exports = {
  BUILTIN_SHA256,
  TARGET_MAP,
  WIN7_SPEC,
  selectTargetSpec,
  parseSha256Sums,
  fileSha256,
  resolveExpectedSha256,
  withStagingDir,
  promoteStagedTree,
  outputMatchesVersion,
  binaryMatchesVersion,
  CARGO_INSTALL_HINT,
  WINDOWS_ZIP_EXTRACT_SCRIPT,
  runPostinstall,
};
