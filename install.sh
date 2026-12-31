#!/usr/bin/env sh
# 卖鱼佬看图王 (Maiyulao CAD) one-line installer for Linux, macOS & Android (Termux)
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
# China mirror:
#   curl -fsSL https://gh-proxy.com/https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | GH_PROXY=https://gh-proxy.com sh
set -eu

REPO="daugf2527/maiyulao-cad"
FALLBACK_VERSION="v14.0.0"
PROXY="${GH_PROXY:-}"
SKIP_VERIFY="${MAIYULAO_SKIP_VERIFY:-0}"
# Desktop launcher (Linux): auto = only inside a graphical session; 1 = always; 0 = never.
DESKTOP_ENTRY="${MAIYULAO_DESKTOP_ENTRY:-auto}"

for arg in "$@"; do
  case "$arg" in
    --skip-verify)
      SKIP_VERIFY="1"
      ;;
    --desktop)
      DESKTOP_ENTRY="1"
      ;;
    --no-desktop)
      DESKTOP_ENTRY="0"
      ;;
    -h|--help)
      echo "Usage: install.sh [--skip-verify] [--desktop|--no-desktop]"
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 1
      ;;
  esac
done

resolve_version() {
  if [ -n "${MAIYULAO_CAD_VERSION:-}" ] && [ "${MAIYULAO_CAD_VERSION}" != "latest" ]; then
    # Release tags start with "v"; accept a bare "12.0.0" as well.
    case "$MAIYULAO_CAD_VERSION" in
      [0-9]*) printf 'v%s' "$MAIYULAO_CAD_VERSION" ;;
      *) printf '%s' "$MAIYULAO_CAD_VERSION" ;;
    esac
    return
  fi
  tag="$(curl -fsSL --connect-timeout 8 --max-time 12 \
    -H "User-Agent: maiyulao-cad-installer" \
    "https://api.github.com/repos/${REPO}/releases/latest" 2>/dev/null \
    | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
    | head -n 1 || true)"
  if [ -n "$tag" ]; then
    printf '%s' "$tag"
  else
    printf '%s' "$FALLBACK_VERSION"
  fi
}

download_with_fallback() {
  raw_url="$1"
  out_file="$2"
  if [ -n "$PROXY" ]; then
    url="${PROXY%/}/${raw_url}"
    echo "   Downloading: ${url}"
    if curl -fL --connect-timeout 15 --speed-limit 1024 --speed-time 30 --progress-bar "$url" -o "$out_file"; then
      return 0
    fi
  fi
  echo "   Downloading: ${raw_url}"
  if curl -fL --connect-timeout 15 --speed-limit 1024 --speed-time 30 --progress-bar "$raw_url" -o "$out_file"; then
    return 0
  fi
  for mirror in "https://gh-proxy.com" "https://ghfast.top"; do
    url="${mirror}/${raw_url}"
    echo "   Direct failed, retrying mirror: ${url}" >&2
    if curl -fL --connect-timeout 15 --speed-limit 1024 --speed-time 30 --progress-bar "$url" -o "$out_file"; then
      return 0
    fi
  done
  return 1
}

# Pinned official release SHA-256 checksums (prevents mirror tampering even when binaries come via mirrors)
lookup_builtin_sha256() {
  ver="$1"
  asset_name="$2"
  case "${ver}:${asset_name}" in
    v14.0.0:maiyulao-cad-v14.0.0-android-aarch64.tar.gz)
      printf '%s' "9f484087917db902ff758dd72f04a2389b35a82a0d9cd8ee30936968af6241e0"
      ;;
    v14.0.0:maiyulao-cad-v14.0.0-darwin-arm64.tar.gz)
      printf '%s' "b6210cd2666a284ec74221dc0fd77f6ac2d2d23b1f866239dd770a8d1b7b1dba"
      ;;
    v14.0.0:maiyulao-cad-v14.0.0-darwin-x86_64.tar.gz)
      printf '%s' "fecaf9a64d09269ffd998aac7e5f9d368f95b9312a4234a3419eab0be29b88c4"
      ;;
    v14.0.0:maiyulao-cad-v14.0.0-linux-aarch64.tar.gz)
      printf '%s' "6a9bca26041b735e5ec19b105f4c84650183d2f9b59e8f8930f6f06ca92f277a"
      ;;
    v14.0.0:maiyulao-cad-v14.0.0-linux-x86_64.tar.gz)
      printf '%s' "8ae1d8ad7809acae35a7930a2c1c1c6a0e756e2d4de79774f6a333823a17f84f"
      ;;
    v14.0.0:maiyulao-cad-v14.0.0-windows-x86_64.zip)
      printf '%s' "73e79acdbef5af1188137392dacd2b3dd4134e694b6661122b19a6418ad5c4d7"
      ;;
    v14.0.0:maiyulao-cad-v14.0.0-windows-x86_64-win7.zip)
      printf '%s' "3a6c0e9c39616fb8f622df46b466f3a834b2dc058f026ef6f813e79d47f0eb04"
      ;;
    v13.5.0:maiyulao-cad-v13.5.0-android-aarch64.tar.gz)
      printf '%s' "f37e2ba567f320a6aa8539167e0578d2052f75b50cc1932beb492793bbe0b8b7"
      ;;
    v13.5.0:maiyulao-cad-v13.5.0-darwin-arm64.tar.gz)
      printf '%s' "0b36b4392776c748e0816344ebf7f51c467e9cff2198386165e62cf2f02a842e"
      ;;
    v13.5.0:maiyulao-cad-v13.5.0-darwin-x86_64.tar.gz)
      printf '%s' "0b8beaa522b689395f6662a21cb0a6c9446c731e4e816f2b7e657c9b8f071459"
      ;;
    v13.5.0:maiyulao-cad-v13.5.0-linux-aarch64.tar.gz)
      printf '%s' "2808b9b09243c87e237fed519895dcbb096f526d8ce0a9dd7bba06080c559be6"
      ;;
    v13.5.0:maiyulao-cad-v13.5.0-linux-x86_64.tar.gz)
      printf '%s' "75a9b7e7f6f839c4f62b0043a97dabbe96a4c359ef81ed7950dd71f93bfacc79"
      ;;
    v13.5.0:maiyulao-cad-v13.5.0-windows-x86_64.zip)
      printf '%s' "f8016454cc9305946f9c25488f83ac290ba5313684749edd82d9ad45a6cca611"
      ;;
    v13.5.0:maiyulao-cad-v13.5.0-windows-x86_64-win7.zip)
      printf '%s' "0e7199efb401c02f1f72d8758b70b43e81efc86e930ccfa3eceb9f08795bab2c"
      ;;
    v13.3.0:maiyulao-cad-v13.3.0-android-aarch64.tar.gz)
      printf '%s' "15e2654b78a1552eb012653321dc41c3b643575636e14250887d13dffe532bbd"
      ;;
    v13.3.0:maiyulao-cad-v13.3.0-darwin-arm64.tar.gz)
      printf '%s' "6ed6516077cf0782c02314361b2879b7750fadf9ef34a5f073e012f0c843feb0"
      ;;
    v13.3.0:maiyulao-cad-v13.3.0-darwin-x86_64.tar.gz)
      printf '%s' "6f12ba43a800f8940e58ba5cc9af2c594e8e0cf4b42fa208a5bd964923b332cd"
      ;;
    v13.3.0:maiyulao-cad-v13.3.0-linux-aarch64.tar.gz)
      printf '%s' "a440c9d0377aa478727e607720ae81ac83245e457b2ba86eae00566b323ee0b5"
      ;;
    v13.3.0:maiyulao-cad-v13.3.0-linux-x86_64.tar.gz)
      printf '%s' "109be7c2a24a6dce7391df651a4b6561107f75438dc358c69561112623c113f4"
      ;;
    v13.3.0:maiyulao-cad-v13.3.0-windows-x86_64.zip)
      printf '%s' "da5bbf367cb66350f8cbee59eff640a1eccc5889fdaa4ca840b0296714ad16f5"
      ;;
    v13.3.0:maiyulao-cad-v13.3.0-windows-x86_64-win7.zip)
      printf '%s' "df86eade0e0f1e1985d3a87a03229fb0f3388b91891983cf72149039617ca80d"
      ;;
    v13.1.0:maiyulao-cad-v13.1.0-android-aarch64.tar.gz)
      printf '%s' "1974962d8f091975f6ce630988b2536744182574e8feb7ddb22850a48bed92c5"
      ;;
    v13.1.0:maiyulao-cad-v13.1.0-darwin-arm64.tar.gz)
      printf '%s' "cc758d3d12170f95f031d08670f208b514efb0b27f0e8443de9f3528a34ed2bc"
      ;;
    v13.1.0:maiyulao-cad-v13.1.0-darwin-x86_64.tar.gz)
      printf '%s' "6b8b59f53ed9538e0dcbf005236c8ca0b014ad036f62c51a8a7a723496a4f02e"
      ;;
    v13.1.0:maiyulao-cad-v13.1.0-linux-aarch64.tar.gz)
      printf '%s' "86f7c9ac31a4c71cc6a1be91ccfcd98bb78a71b5aa3aa4eb3e58efde87b0732f"
      ;;
    v13.1.0:maiyulao-cad-v13.1.0-linux-x86_64.tar.gz)
      printf '%s' "7396b5508a816da5b36a95a750e28374937af01756f9c1fdb44e248197b4eb8e"
      ;;
    v13.1.0:maiyulao-cad-v13.1.0-windows-x86_64.zip)
      printf '%s' "b16ed3f8b23074da9bd616d218eac728d3216384932f89a96ce3d57706aaaf7d"
      ;;
    v13.1.0:maiyulao-cad-v13.1.0-windows-x86_64-win7.zip)
      printf '%s' "c39a4e8f84e92eab6cd25da99258915105cb6ac75c0c4703c5d7d93cb0a0ecaa"
      ;;
    v13.0.0:maiyulao-cad-v13.0.0-android-aarch64.tar.gz)
      printf '%s' "bbcba7e20324546f10e6d9d3646cb8f55d26950064fbfbbcd141ee4879f3d2fc"
      ;;
    v13.0.0:maiyulao-cad-v13.0.0-darwin-arm64.tar.gz)
      printf '%s' "14f4094bd621df08d22d234cc749a427b2f4fba8a4ac9fd0efd0688d0d89ce0d"
      ;;
    v13.0.0:maiyulao-cad-v13.0.0-darwin-x86_64.tar.gz)
      printf '%s' "59613e830540b954e955d8cead5262854164261a7e5b1f6ff6ce340db3dc8690"
      ;;
    v13.0.0:maiyulao-cad-v13.0.0-linux-aarch64.tar.gz)
      printf '%s' "765217daa686ee5b3e52f1d705d0f6d0b78b3e108e4d1131447c8111e7781497"
      ;;
    v13.0.0:maiyulao-cad-v13.0.0-linux-x86_64.tar.gz)
      printf '%s' "5328db87283e2ac0bd1530e2db1a2f89b9207d96ef5be0bcafd6003765494017"
      ;;
    v13.0.0:maiyulao-cad-v13.0.0-windows-x86_64.zip)
      printf '%s' "69ff50dfda44d82e37dcc266e13c41d417424918770192fdfc614cf8811d5232"
      ;;
    v13.0.0:maiyulao-cad-v13.0.0-windows-x86_64-win7.zip)
      printf '%s' "8c7e4878c74ea9de8c02ebed42fc212deffc523a7463afd051e9d0a967bffb52"
      ;;
    v12.5.0:maiyulao-cad-v12.5.0-android-aarch64.tar.gz)
      printf '%s' "577cdfe559902cb8684b4b171de35f41c76c6619b13dda13eb9b7fcb7cce085b"
      ;;
    v12.5.0:maiyulao-cad-v12.5.0-darwin-arm64.tar.gz)
      printf '%s' "cf7c467c8e8a0ed60685c1f86e565e8ded9f3d0b5ed7ef9888809022dd10b072"
      ;;
    v12.5.0:maiyulao-cad-v12.5.0-darwin-x86_64.tar.gz)
      printf '%s' "11707ec17ea3be1bebe5d32cd08a48e68570903deb9f13359e896db5876b7b0c"
      ;;
    v12.5.0:maiyulao-cad-v12.5.0-linux-aarch64.tar.gz)
      printf '%s' "2f7edf009bf2ac1707c6ec9f40562cf8c24d642e85d2e4615ee479b23b037407"
      ;;
    v12.5.0:maiyulao-cad-v12.5.0-linux-x86_64.tar.gz)
      printf '%s' "b4c3296dc28ff7c04ceca2f26a9be1cfbd983c182021972ef34eb9a3d777eb1b"
      ;;
    v12.5.0:maiyulao-cad-v12.5.0-windows-x86_64.zip)
      printf '%s' "d6e48ebb4218c2540ee635dc0b35397f13ef27e816ded678d4ab4601a643fdc4"
      ;;
    v12.5.0:maiyulao-cad-v12.5.0-windows-x86_64-win7.zip)
      printf '%s' "ae4fd68d4472013fac26d80625d75bdfffa2dd31a11cee02dd80f1fb23a10d00"
      ;;
    v12.4.0:maiyulao-cad-v12.4.0-android-aarch64.tar.gz)
      printf '%s' "2a659ffe1e37b8703a5124bb2d2bdcb3afe4088f72dd14121884589c9537ead0"
      ;;
    v12.4.0:maiyulao-cad-v12.4.0-darwin-arm64.tar.gz)
      printf '%s' "303587444ad9cb7ee35e8a5a7ba44b56144c9e55433602398bcfa9e0a07ec019"
      ;;
    v12.4.0:maiyulao-cad-v12.4.0-darwin-x86_64.tar.gz)
      printf '%s' "a226d587ba241480c366f3c53da7b6f7ddd6fa50de5b1740c50d48cd5336f974"
      ;;
    v12.4.0:maiyulao-cad-v12.4.0-linux-aarch64.tar.gz)
      printf '%s' "9266bb4792e98147c0abff4f57bec5f869f64b2a11aec654efc1b57c1cc04bb3"
      ;;
    v12.4.0:maiyulao-cad-v12.4.0-linux-x86_64.tar.gz)
      printf '%s' "a5a9576d318004061eb8aa0f8165cff93bb7341c012207e4c1c86bc5e2d70acc"
      ;;
    v12.4.0:maiyulao-cad-v12.4.0-windows-x86_64.zip)
      printf '%s' "b794827a5276d3678a35f3727581d2d6a8c136140bada6f209edd5d2f48648dc"
      ;;
    v12.4.0:maiyulao-cad-v12.4.0-windows-x86_64-win7.zip)
      printf '%s' "ff5ee6cce361e4ca506c8bd54c9e7a3919bc2d722c42c7f5111a8c8c4ce3158b"
      ;;
    v12.3.0:maiyulao-cad-v12.3.0-android-aarch64.tar.gz)
      printf '%s' "e0841cf727e7ca0e5bb2f4c2f265f5f1770478d6381d0c984fed4be83680fa49"
      ;;
    v12.3.0:maiyulao-cad-v12.3.0-darwin-arm64.tar.gz)
      printf '%s' "ba21fb76ef37a5e208793e10c8921b6d4f1cfaff8a78888b19049fd5afacfb97"
      ;;
    v12.3.0:maiyulao-cad-v12.3.0-darwin-x86_64.tar.gz)
      printf '%s' "5a0dc053177e816d2e43c405256ee9e66935627acd9155df36d4ebf149736fa8"
      ;;
    v12.3.0:maiyulao-cad-v12.3.0-linux-aarch64.tar.gz)
      printf '%s' "ab95a4b7d15bfeb54e6a8ca96c6dda972bcfcf06e0a0e4786458c33c5b2012b0"
      ;;
    v12.3.0:maiyulao-cad-v12.3.0-linux-x86_64.tar.gz)
      printf '%s' "5f033a7c6a40f38375d9b3ce964825a30331598d1bbc2cc81a09b8d0b476c6e0"
      ;;
    v12.3.0:maiyulao-cad-v12.3.0-windows-x86_64.zip)
      printf '%s' "a2d443177cfc341f5e809c9df3a8cbfd558b98827cb0918becea226b30c63e28"
      ;;
    v12.3.0:maiyulao-cad-v12.3.0-windows-x86_64-win7.zip)
      printf '%s' "16860331639a7ea9421b55b785fdffedb27f8811c64d5e9cff1832a4d1c38a6a"
      ;;
    v12.2.0:maiyulao-cad-v12.2.0-android-aarch64.tar.gz)
      printf '%s' "4076d71d1519b481af9181734686b835289f9d94b8d0181bae258db0f73290fc"
      ;;
    v12.2.0:maiyulao-cad-v12.2.0-darwin-arm64.tar.gz)
      printf '%s' "fbe0930960464eea788ca93009097ec3efd49127a55e20a528f8993b764504c4"
      ;;
    v12.2.0:maiyulao-cad-v12.2.0-darwin-x86_64.tar.gz)
      printf '%s' "9c2c9ae031fd4703476afb83e3af2ad06a8e3a658c453998aff3ac40e64c4c39"
      ;;
    v12.2.0:maiyulao-cad-v12.2.0-linux-aarch64.tar.gz)
      printf '%s' "31f81f72bc0eb9a8d28c774812b161361e34dff9d8c402ef5d3258238c0e9825"
      ;;
    v12.2.0:maiyulao-cad-v12.2.0-linux-x86_64.tar.gz)
      printf '%s' "796e1a37c8df9c12e154f34d4fba290786221c36b100d2a24412250622b97173"
      ;;
    v12.2.0:maiyulao-cad-v12.2.0-windows-x86_64.zip)
      printf '%s' "da06d0935dc5601a605de5014409aaf894f0e9c6d02c767954ad0e58b4f38eae"
      ;;
    v12.2.0:maiyulao-cad-v12.2.0-windows-x86_64-win7.zip)
      printf '%s' "563a4e81d320b4132ba73797981bcf4028d1bbef3e9a2c357ca88bf90c790d54"
      ;;
    v12.0.0:maiyulao-cad-v12.0.0-android-aarch64.tar.gz)
      printf '%s' "75eb1cbca061aa867fdb29ec36f1e7f1dff69bfa7b4755edb5cbf9c0d45ab361" ;;
    v12.0.0:maiyulao-cad-v12.0.0-darwin-arm64.tar.gz)
      printf '%s' "b9d894686cbf13bd963af7b6fdcf6927e8a7ac4536ed5d5305ba9bb58af207e6" ;;
    v12.0.0:maiyulao-cad-v12.0.0-darwin-x86_64.tar.gz)
      printf '%s' "f962e6f1eaffb89c646714af1da2acfe19b2825ce54aa5a0d85c4c52c6a1513a" ;;
    v12.0.0:maiyulao-cad-v12.0.0-linux-aarch64.tar.gz)
      printf '%s' "928885c0bb04f78ce3714c295e3d36d84251e7b1f7d04578a7fd94d90f2c90dd" ;;
    v12.0.0:maiyulao-cad-v12.0.0-linux-x86_64.tar.gz)
      printf '%s' "486a1187429b89cfddefd849efade6fdc928f84421be8a9dad12b489ba263da2" ;;
    v12.0.0:maiyulao-cad-v12.0.0-windows-x86_64.zip)
      printf '%s' "79f54ec51bd602f2ac6b1a3a634ffe06c2aca63a0891a2bb3e23d4cb4fc1b109" ;;
    v12.0.0:maiyulao-cad-v12.0.0-windows-x86_64-win7.zip)
      printf '%s' "87e5d7cdce5f097177698e74a383ac6e1645ff71db1cb5bc08884922320bd24f" ;;
    v11.7.0:maiyulao-cad-v11.7.0-android-aarch64.tar.gz)
      printf '%s' "829bd365b9b372d8b3d79b2251717f7f16cc54ff5f4005455aec100ef76a1793"
      ;;
    v11.7.0:maiyulao-cad-v11.7.0-darwin-arm64.tar.gz)
      printf '%s' "be66298cd6f9469b332faea8d41121a730c732e09605f804ae0b06ba490c98d9"
      ;;
    v11.7.0:maiyulao-cad-v11.7.0-darwin-x86_64.tar.gz)
      printf '%s' "b2821a4f47d59a1374c345c9dba7c7cc2d7a6d59a130b0a3b69f923e983500c6"
      ;;
    v11.7.0:maiyulao-cad-v11.7.0-linux-aarch64.tar.gz)
      printf '%s' "b566373bb590e657c35bc3de1539713623ed8e8df7226a7fc37626bdaf392dcc"
      ;;
    v11.7.0:maiyulao-cad-v11.7.0-linux-x86_64.tar.gz)
      printf '%s' "0059698a7faa348aeaf19e362db23e24e908844abb048b5137841e8dfe2e8d87"
      ;;
    v11.7.0:maiyulao-cad-v11.7.0-windows-x86_64.zip)
      printf '%s' "876cdcc2ffd21cef87bee25245bb1a7b95596f1ef9e7444cfe99b7c0b1ff0433"
      ;;
    v11.7.0:maiyulao-cad-v11.7.0-windows-x86_64-win7.zip)
      printf '%s' "1bdb0bb59973ec64c4decdfb77dad65005acd80859dc29b5e91df05c872509db"
      ;;
    v11.6.0:maiyulao-cad-v11.6.0-android-aarch64.tar.gz)
      printf '%s' "ab90c781b4be1bd4f838700a91de4b856888c7877c584f5f5d46bb68e82483f8"
      ;;
    v11.6.0:maiyulao-cad-v11.6.0-darwin-arm64.tar.gz)
      printf '%s' "96c3fb4f0102c6d9778155b5d7b31d49e7e0f9a549ded3f485059693d057417a"
      ;;
    v11.6.0:maiyulao-cad-v11.6.0-darwin-x86_64.tar.gz)
      printf '%s' "43cb426f4291dcb75a6645f4c379f2a240ebec7b31a3a646ede446200ab9e97c"
      ;;
    v11.6.0:maiyulao-cad-v11.6.0-linux-aarch64.tar.gz)
      printf '%s' "28f9f5c9d8167485c5b314de70a289fd5aff05b6f58fff71eccea70f72e67862"
      ;;
    v11.6.0:maiyulao-cad-v11.6.0-linux-x86_64.tar.gz)
      printf '%s' "f735458bb5c5b9f8b88a8459936a29c6e70169a58fc261aad55842a547e4f4e3"
      ;;
    v11.6.0:maiyulao-cad-v11.6.0-windows-x86_64.zip)
      printf '%s' "319edcc13256c96bff615212f9de1e9bb3abf3bc6fc11312c1bb343df59515ee"
      ;;
    v11.6.0:maiyulao-cad-v11.6.0-windows-x86_64-win7.zip)
      printf '%s' "744034fc2507b6713ee3505bdcd2b132829eaec8bf342797505b0639abc71d26"
      ;;
    v11.5.0:maiyulao-cad-v11.5.0-android-aarch64.tar.gz)
      printf '%s' "b38824c1da2c8c3d7e3d72c52ad6f8819d2ddd49eecfc71d38c118ab32415f36"
      ;;
    v11.5.0:maiyulao-cad-v11.5.0-darwin-arm64.tar.gz)
      printf '%s' "1b0d4cd8ac5acfe330d5d1464296965e02ca03a6ab9a96960bb72e8031263f17"
      ;;
    v11.5.0:maiyulao-cad-v11.5.0-darwin-x86_64.tar.gz)
      printf '%s' "7bcce3fe27465d6dc7f9ced612008f0723435d525764953a99ba8b85af4e9115"
      ;;
    v11.5.0:maiyulao-cad-v11.5.0-linux-aarch64.tar.gz)
      printf '%s' "dc0b94c85b8bd82b040615863305b98ab434410c4be86bc0cf879ab2ede2f87c"
      ;;
    v11.5.0:maiyulao-cad-v11.5.0-linux-x86_64.tar.gz)
      printf '%s' "2ec4675622644f92572b8ff3ac9fbe68a12a69ce41095c7f389cd1601ca02744"
      ;;
    v11.5.0:maiyulao-cad-v11.5.0-windows-x86_64.zip)
      printf '%s' "9f65609cd6aed8056e5ae088a5d50c7da3278a2d476bb9c2fc2733c87970c9e3"
      ;;
    v11.5.0:maiyulao-cad-v11.5.0-windows-x86_64-win7.zip)
      printf '%s' "2769c53cd073252b99525c6fca8d67c41593001d61a5b22d7b1068d7cf476861"
      ;;
    v11.4.0:maiyulao-cad-v11.4.0-android-aarch64.tar.gz)
      printf '%s' "b228c00021726fa8cf8fbef52b87b4f57b3c1ce9476b9ec4bc7e80c1b5c9a2ec"
      ;;
    v11.4.0:maiyulao-cad-v11.4.0-darwin-arm64.tar.gz)
      printf '%s' "f865b12ccba786a966cdd1bb0b5aee42958029cf47e6f9bc30c12140bd40e0fd"
      ;;
    v11.4.0:maiyulao-cad-v11.4.0-darwin-x86_64.tar.gz)
      printf '%s' "27f0520bd2c467a33408da15c5a4ba2e706e652b4337ae3d7e7abbf853f3df68"
      ;;
    v11.4.0:maiyulao-cad-v11.4.0-linux-aarch64.tar.gz)
      printf '%s' "4c995afa6aabaae35546b178679c0dbc4dd1397f267a7d557b3852310c6bdd7d"
      ;;
    v11.4.0:maiyulao-cad-v11.4.0-linux-x86_64.tar.gz)
      printf '%s' "7cf015514d53d84ae1c4f1c4407c1dd751ceeb97ed704f7ca4028168da63cdb7"
      ;;
    v11.4.0:maiyulao-cad-v11.4.0-windows-x86_64.zip)
      printf '%s' "3ccc89ca5f57eb56f79074996aaed039171c26145e8521aabefd57e35f530238"
      ;;
    v11.4.0:maiyulao-cad-v11.4.0-windows-x86_64-win7.zip)
      printf '%s' "003f6e20b26719febc2fb75b5a46c613f7d45d0cc82a62dab864eed72c58ca99"
      ;;
    v11.3.1:maiyulao-cad-v11.3.1-android-aarch64.tar.gz)
      printf '%s' "f904e7fd7d049b7ae7fde70245d49c7d3d5dd25756e757e781f2356faf058551"
      ;;
    v11.3.1:maiyulao-cad-v11.3.1-darwin-arm64.tar.gz)
      printf '%s' "75eada5698a24e1d0888af79f92a1d05f4e30b13527b5364c3dfda98456a3698"
      ;;
    v11.3.1:maiyulao-cad-v11.3.1-darwin-x86_64.tar.gz)
      printf '%s' "ceb2a6bb612db0e5b85bde8edef2d8004c59057968b6cdddf08df9176d674a08"
      ;;
    v11.3.1:maiyulao-cad-v11.3.1-linux-aarch64.tar.gz)
      printf '%s' "4e3138b1391447c70fe2b678eaf1ca14a9f34b38cf4193f136fc42ff4531fee7"
      ;;
    v11.3.1:maiyulao-cad-v11.3.1-linux-x86_64.tar.gz)
      printf '%s' "d12e4a7eb5ccd3a5ab0da01088acb72f49f02904f6e4496b4ee59660d3ccc700"
      ;;
    v11.3.1:maiyulao-cad-v11.3.1-windows-x86_64.zip)
      printf '%s' "1a31d6356c8d5c498da5bb859aa0fd7e5d33aaa9f9cd7605cd1843e853d1e4cf"
      ;;
    v11.3.1:maiyulao-cad-v11.3.1-windows-x86_64-win7.zip)
      printf '%s' "4db83234677c64b569a3f7bc1304c23bd2a687b928e5266c4a105286ac0a03dc"
      ;;
    v11.2.1:maiyulao-cad-v11.2.1-android-aarch64.tar.gz)
      printf '%s' "021656b853206f1ddef0ff63b713420898a37cc78ca0581c9604fe8638deadb8"
      ;;
    v11.2.1:maiyulao-cad-v11.2.1-darwin-arm64.tar.gz)
      printf '%s' "72bb146d0b78013f76b27d6fe750117fd76d0904d89816a8388a565b5505a72c"
      ;;
    v11.2.1:maiyulao-cad-v11.2.1-linux-aarch64.tar.gz)
      printf '%s' "58cb771c6f98e89997b22d19908750354b74058999f06e13779195b3c45d5ec6"
      ;;
    v11.2.1:maiyulao-cad-v11.2.1-linux-x86_64.tar.gz)
      printf '%s' "ecb008ad96ed09abfe88222c5d081873ff434ca9f471290a33181b43c904476d"
      ;;
    v11.2.1:maiyulao-cad-v11.2.1-windows-x86_64.zip)
      printf '%s' "59d0020a8196f5c6fafc4daa9f48d7f264d67152ef0fa2ca9a7cecc48c9f2847"
      ;;
    v11.1.0:maiyulao-cad-v11.1.0-android-aarch64.tar.gz)
      printf '%s' "b3ea6805f78948dba4cc6c40c62db54a6e7310264083775cf6adc56c004a0e2d"
      ;;
    v11.1.0:maiyulao-cad-v11.1.0-darwin-arm64.tar.gz)
      printf '%s' "c2cb77959af6886a3b1e0d1365da588e7352b4f611186140f3b553e1b10c2eb4"
      ;;
    v11.1.0:maiyulao-cad-v11.1.0-darwin-x86_64.tar.gz)
      printf '%s' "08f180d3034bf6964c0472e98a64cb51ae7ba7cd392fd707670ee1729a1410fb"
      ;;
    v11.1.0:maiyulao-cad-v11.1.0-linux-aarch64.tar.gz)
      printf '%s' "cf095a0e3fbe61b21ab35e0e1384e73b484828929c98c6851c1517584f80487f"
      ;;
    v11.1.0:maiyulao-cad-v11.1.0-linux-x86_64.tar.gz)
      printf '%s' "2867796cc28535ae89ece9fbf975c475862318fc29f90cfaf91288dcfb49b77a"
      ;;
    v11.1.0:maiyulao-cad-v11.1.0-windows-x86_64.zip)
      printf '%s' "93341e4f2582a1387fb5f956eb569a86cd48147c48cddc305a01250fabb799b9"
      ;;
    v11.0.0:maiyulao-cad-v11.0.0-android-aarch64.tar.gz)
      printf '%s' "866662aa06af781fe955644f60ed2365dea27a11338d50fc3d1590387552f20f"
      ;;
    v11.0.0:maiyulao-cad-v11.0.0-darwin-arm64.tar.gz)
      printf '%s' "1bd8521f1d3a6844c96eb697a351ca37c7408346ae094e696c5ec720c129a6d0"
      ;;
    v11.0.0:maiyulao-cad-v11.0.0-darwin-x86_64.tar.gz)
      printf '%s' "a8f135588f23b61328eb45a911b2f9580f1dcd2b21c3182871c653e49c093ee6"
      ;;
    v11.0.0:maiyulao-cad-v11.0.0-linux-aarch64.tar.gz)
      printf '%s' "0f6331a0dc49430799b7b12baa0d51da6d50bdacae9cbcf43cf6704146707e1a"
      ;;
    v11.0.0:maiyulao-cad-v11.0.0-linux-x86_64.tar.gz)
      printf '%s' "fd072a947acfe0b67a0ae2b59d2e7451dad71d99b9b119dda88d17e5594f84ed"
      ;;
    v11.0.0:maiyulao-cad-v11.0.0-windows-x86_64.zip)
      printf '%s' "b1d0b8d096a6f429cddf8f2abd1bf904eef7b7cf5fe58363451d4f6da24fd947"
      ;;
    v10.0.0:maiyulao-cad-v10.0.0-android-aarch64.tar.gz)
      printf '%s' "e3c78bd2b06e663435a0c7fb0e71de0ffa3de89826da74852c88764a83ebc660"
      ;;
    v10.0.0:maiyulao-cad-v10.0.0-darwin-arm64.tar.gz)
      printf '%s' "27818a793faabd08303aea69d6b9092287f630af20284d5664ec4a92b9edf458"
      ;;
    v10.0.0:maiyulao-cad-v10.0.0-darwin-x86_64.tar.gz)
      printf '%s' "507dbca89badb061a1f56db407adb4e780cb5ca8605464416bee91e088bafb4f"
      ;;
    v10.0.0:maiyulao-cad-v10.0.0-linux-aarch64.tar.gz)
      printf '%s' "5432a27931f2875d140984ad0ca9e0df26f1fa143ae68ac57e368f8b4db578b9"
      ;;
    v10.0.0:maiyulao-cad-v10.0.0-linux-x86_64.tar.gz)
      printf '%s' "e74c7681962760e3b4344418d71ee81bade0e4f3211d122bbb4606f65253e474"
      ;;
    v10.0.0:maiyulao-cad-v10.0.0-windows-x86_64.zip)
      printf '%s' "8b0bb3e43e72c0cb8c16513380a5a09be245aadc471206ea21eba430fe5022ea"
      ;;
    v8.0.2:maiyulao-cad-v8.0.2-android-aarch64.tar.gz)
      printf '%s' "3f5e0e6c3c0e4b758c29288aac3ff675a5265f80c951776656fd07c0d3ba8feb"
      ;;
    v8.0.2:maiyulao-cad-v8.0.2-darwin-arm64.tar.gz)
      printf '%s' "8fc2b9ec07bc067d35519883dca3e6ef1dabe5ec2364c21b7954c35cd6666ebe"
      ;;
    v8.0.2:maiyulao-cad-v8.0.2-darwin-x86_64.tar.gz)
      printf '%s' "1cd318e9f12f23c09f3030d55bf2b2b52b5289a8dea00110629a0112befaaea2"
      ;;
    v8.0.2:maiyulao-cad-v8.0.2-linux-aarch64.tar.gz)
      printf '%s' "16ae457d4771563600e3357379fecf56e1bd351f27e5ea9b77c0f600e0a1df72"
      ;;
    v8.0.2:maiyulao-cad-v8.0.2-linux-x86_64.tar.gz)
      printf '%s' "4b52723ffdcfbfa79938eb6a4aa1e22cd6b96c7cf114a067fdfa5f3d683e8b6f"
      ;;
    v8.0.2:maiyulao-cad-v8.0.2-windows-x86_64.zip)
      printf '%s' "ddebfdcd01701b5cb07cc7a051654b96fe7e23905189c51233c1a5f9534694a5"
      ;;
    v8.0.1:maiyulao-cad-v8.0.1-android-aarch64.tar.gz)
      printf '%s' "c97da098f27fe98e71d82b106eaa107f5d8eb4478d2e418a979b1748899c283e"
      ;;
    v8.0.1:maiyulao-cad-v8.0.1-darwin-arm64.tar.gz)
      printf '%s' "af93c4e7bbb8bfc3ecdc14f6d45c45e448d09a2150c26a66adf37cb9a3ba404f"
      ;;
    v8.0.1:maiyulao-cad-v8.0.1-darwin-x86_64.tar.gz)
      printf '%s' "6ec185090d6236bfeb23edd782ad46b9b78b5a3c0099aec7367d800e736fd548"
      ;;
    v8.0.1:maiyulao-cad-v8.0.1-linux-aarch64.tar.gz)
      printf '%s' "8f44a38acdcab036e414e0da042d695bfadde670a1293912a87338649959bc4a"
      ;;
    v8.0.1:maiyulao-cad-v8.0.1-linux-x86_64.tar.gz)
      printf '%s' "324f88e6779ef6cf91d92f87cece763317077dc2eba55054042ab344e99d0de9"
      ;;
    v8.0.1:maiyulao-cad-v8.0.1-windows-x86_64.zip)
      printf '%s' "37df9225236d2b7cf35c8563908822b1a999a0c6491f10defe1598df1f1fbbe2"
      ;;
    *)
      return 1
      ;;
  esac
}

parse_sha256sums() {
  sums_file="$1"
  asset_name="$2"
  tr -d '\r' < "$sums_file" | awk -v f="${asset_name}" '{name=$2; sub(/^\*/, "", name); if (name == f) {print $1; exit}}' | tr '[:upper:]' '[:lower:]'
}

is_valid_sha256() {
  val="$1"
  [ "${#val}" -eq 64 ] || return 1
  case "$val" in
    *[!0-9a-f]*) return 1 ;;
    *) return 0 ;;
  esac
}

resolve_expected_sha256() {
  ver="$1"
  asset_name="$2"
  sums_url="$3"
  sums_file="$4"

  if builtin_hash="$(lookup_builtin_sha256 "$ver" "$asset_name" 2>/dev/null || true)" && [ -n "$builtin_hash" ]; then
    if ! is_valid_sha256 "$builtin_hash"; then
      echo "❌ Invalid built-in SHA256 format for ${asset_name}: ${builtin_hash}" >&2
      return 1
    fi
    echo "   Using built-in official SHA256 checksum for ${asset_name}." >&2
    printf '%s' "$builtin_hash"
    return 0
  fi

  echo "   Fetching official SHA256SUMS.txt..." >&2
  if curl -fsSL --proto '=https' --connect-timeout 8 --max-time 20 "$sums_url" -o "$sums_file"; then
    :
  elif [ -n "$PROXY" ]; then
    proxy_clean="${PROXY%/}"
    case "$proxy_clean" in
      https://*) ;;
      *)
        echo "❌ Refusing non-HTTPS GH_PROXY (${proxy_clean}) for SHA256SUMS.txt verification." >&2
        return 1
        ;;
    esac
    proxy_sums_url="${proxy_clean}/${sums_url}"
    echo "   Direct fetch failed; using user-specified GH_PROXY for SHA256SUMS.txt: ${proxy_sums_url}" >&2
    if ! curl -fsSL --proto '=https' --connect-timeout 8 --max-time 20 "$proxy_sums_url" -o "$sums_file"; then
      echo "❌ Failed to download SHA256SUMS.txt via direct GitHub and user-specified GH_PROXY." >&2
      echo "   Refusing to install without verification (pass --skip-verify or MAIYULAO_SKIP_VERIFY=1 to override)." >&2
      return 1
    fi
  else
    echo "❌ Failed to download official SHA256SUMS.txt from ${sums_url}." >&2
    echo "   Refusing to install without verification (set GH_PROXY if behind a trusted proxy, or pass --skip-verify / MAIYULAO_SKIP_VERIFY=1 to override)." >&2
    return 1
  fi

  expected_hash="$(parse_sha256sums "$sums_file" "$asset_name")"
  if [ -z "$expected_hash" ]; then
    echo "❌ No SHA256 entry found for ${asset_name} in SHA256SUMS.txt." >&2
    return 1
  fi
  if ! is_valid_sha256 "$expected_hash"; then
    echo "❌ Invalid SHA256 format for ${asset_name}: ${expected_hash}" >&2
    return 1
  fi
  printf '%s' "$expected_hash"
}

VERSION="$(resolve_version)"
OS="$(uname -s)"
OS_O="$(uname -o 2>/dev/null || true)"
ARCH="$(uname -m)"

IS_ANDROID=0
if [ "$OS_O" = "Android" ] || [ -n "${TERMUX_VERSION:-}" ] || [ -d "/system/fonts" ]; then
  IS_ANDROID=1
fi

if [ "$IS_ANDROID" = "1" ]; then
  DEFAULT_DIR="${PREFIX:-$HOME/.local}/bin"
  case "$ARCH" in
    aarch64|arm64)
      OS_TAG="android"
      ARCH_TAG="aarch64"
      ;;
    x86_64|amd64)
      echo "⚠️  Detected Android/Waydroid environment on ${ARCH}; using linux-x86_64 binary instead of android-aarch64." >&2
      OS_TAG="linux"
      ARCH_TAG="x86_64"
      ;;
    *)
      echo "Unsupported Android architecture: $ARCH (only aarch64/arm64 and x86_64 fallback are supported)" >&2
      exit 1
      ;;
  esac
else
  DEFAULT_DIR="$HOME/.local/bin"
  case "$OS" in
    Linux)  OS_TAG="linux" ;;
    Darwin) OS_TAG="darwin" ;;
    *)
      echo "Unsupported OS: $OS (Windows users: use install.ps1)" >&2
      exit 1
      ;;
  esac
  case "$ARCH" in
    x86_64|amd64)  ARCH_TAG="x86_64" ;;
    aarch64|arm64)
      if [ "$OS_TAG" = "darwin" ]; then ARCH_TAG="arm64"; else ARCH_TAG="aarch64"; fi
      ;;
    *)
      echo "Unsupported architecture: $ARCH" >&2
      exit 1
      ;;
  esac
fi

if [ "$OS_TAG-$ARCH_TAG" = "darwin-x86_64" ] && [ "$VERSION" = "v11.2.1" ]; then
  printf '%s\n' 'Intel Mac builds are unavailable for v11.2.1. Use https://github.com/daugf2527/maiyulao-cad/releases/tag/v11.1.0' >&2
  exit 1
fi
INSTALL_DIR="${MAIYULAO_CAD_INSTALL_DIR:-$DEFAULT_DIR}"
ASSET="maiyulao-cad-${VERSION}-${OS_TAG}-${ARCH_TAG}.tar.gz"
BASE="${MAIYULAO_CAD_DOWNLOAD_BASE:-https://github.com/${REPO}/releases/download/${VERSION}}"
BASE="${BASE%/}"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "🐟 Installing 卖鱼佬看图王 (maiyulao-cad ${VERSION}) for ${OS_TAG}-${ARCH_TAG}..."
if [ -n "${MAIYULAO_CAD_DOWNLOAD_BASE:-}" ]; then
  curl -fL --connect-timeout 15 --speed-limit 1024 --speed-time 30 --progress-bar "${BASE}/${ASSET}" -o "${TMP_DIR}/${ASSET}"
else
  download_with_fallback "${BASE}/${ASSET}" "${TMP_DIR}/${ASSET}"
fi

if [ "$SKIP_VERIFY" = "1" ]; then
  echo "⚠️  WARNING: Skipping SHA256 verification (--skip-verify / MAIYULAO_SKIP_VERIFY=1). Proceeding without integrity check!" >&2
else
  expected="$(resolve_expected_sha256 "${VERSION}" "${ASSET}" "${BASE}/SHA256SUMS.txt" "${TMP_DIR}/SHA256SUMS.txt")"
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "${TMP_DIR}/${ASSET}" | awk '{print $1}' | tr '[:upper:]' '[:lower:]')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "${TMP_DIR}/${ASSET}" | awk '{print $1}' | tr '[:upper:]' '[:lower:]')"
  elif command -v openssl >/dev/null 2>&1; then
    actual="$(openssl dgst -sha256 "${TMP_DIR}/${ASSET}" | awk '{print $NF}' | tr '[:upper:]' '[:lower:]')"
  else
    echo "❌ Cannot verify ${ASSET}: neither sha256sum, shasum, nor openssl is installed." >&2
    exit 1
  fi
  if [ "$actual" != "$expected" ]; then
    echo "❌ SHA256 mismatch for ${ASSET}: expected ${expected}, got ${actual}" >&2
    exit 1
  fi
  echo "   SHA256 verified: ${actual}"
fi

tar -xzf "${TMP_DIR}/${ASSET}" -C "$TMP_DIR"
mkdir -p "$INSTALL_DIR"
install -m 0755 "${TMP_DIR}/maiyulao-cad" "${INSTALL_DIR}/maiyulao-cad"
ln -sf maiyulao-cad "${INSTALL_DIR}/cadpeek-rs"

INSTALLED_BIN="${INSTALL_DIR}/maiyulao-cad"
echo "✅ Installed to ${INSTALLED_BIN} (alias: cadpeek-rs)"
PATH_BIN="$(command -v maiyulao-cad || true)"
if [ -z "$PATH_BIN" ] || ! [ "$PATH_BIN" -ef "$INSTALLED_BIN" ]; then
  if [ -n "$PATH_BIN" ]; then
    printf '⚠️  PATH currently resolves maiyulao-cad to %s, not the binary just installed.\n' "$PATH_BIN" >&2
  fi
  PATH_DIR="$(CDPATH= cd -- "$INSTALL_DIR" && pwd -P)" || PATH_DIR="$INSTALL_DIR"
  printf '💡 Add to PATH: put %s first.\n' "$PATH_DIR"
fi
"$INSTALLED_BIN" --version

# Desktop web viewer entry (#892): newer release archives carry install-desktop-entry.sh.
# By default it is only added inside a graphical Linux session, so headless/CI installs
# never touch ~/.local/share/applications.
want_desktop=0
if [ "$OS_TAG" = "linux" ] && [ "$IS_ANDROID" = "0" ]; then
  case "$DESKTOP_ENTRY" in
    1) want_desktop=1 ;;
    auto) if [ -n "${DISPLAY:-}" ] || [ -n "${WAYLAND_DISPLAY:-}" ]; then want_desktop=1; fi ;;
  esac
fi
if [ "$want_desktop" = "1" ]; then
  if [ -f "${TMP_DIR}/install-desktop-entry.sh" ]; then
    if ! sh "${TMP_DIR}/install-desktop-entry.sh" --exe "$INSTALLED_BIN"; then
      echo "⚠️  Could not add the desktop launcher; run: ${INSTALLED_BIN} web --open" >&2
    fi
  else
    echo "💡 This release has no desktop launcher; open the web viewer with: ${INSTALLED_BIN} web --open"
  fi
else
  echo "💡 Web viewer: ${INSTALLED_BIN} web --open [drawing.dwg]  (close the terminal or Ctrl+C to stop)"
fi
