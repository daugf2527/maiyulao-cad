# 卖鱼佬看图王 (Maiyulao CAD) Windows PowerShell installer
# Usage:
#   irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
# Pin version:
#   $env:MAIYULAO_CAD_VERSION="v8.0.0"; irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
param(
    [switch]$SkipVerify,
    # Skip the Start Menu shortcut to the double-click web viewer launcher (#892).
    [switch]$NoShortcut
)
$ErrorActionPreference = "Stop"
# Windows 7 / Server 2008 R2 PowerShell defaults to TLS 1.0; GitHub requires TLS 1.2+.
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {}

$Repo = "daugf2527/maiyulao-cad"
$FallbackVersion = "v14.0.0"

# Pinned official release SHA-256 checksums (prevents mirror tampering even when binaries come via mirrors)
$BuiltinSha256 = @{
    "v14.0.0" = @{
        "maiyulao-cad-v14.0.0-android-aarch64.tar.gz" = "9f484087917db902ff758dd72f04a2389b35a82a0d9cd8ee30936968af6241e0"
        "maiyulao-cad-v14.0.0-darwin-arm64.tar.gz" = "b6210cd2666a284ec74221dc0fd77f6ac2d2d23b1f866239dd770a8d1b7b1dba"
        "maiyulao-cad-v14.0.0-darwin-x86_64.tar.gz" = "fecaf9a64d09269ffd998aac7e5f9d368f95b9312a4234a3419eab0be29b88c4"
        "maiyulao-cad-v14.0.0-linux-aarch64.tar.gz" = "6a9bca26041b735e5ec19b105f4c84650183d2f9b59e8f8930f6f06ca92f277a"
        "maiyulao-cad-v14.0.0-linux-x86_64.tar.gz" = "8ae1d8ad7809acae35a7930a2c1c1c6a0e756e2d4de79774f6a333823a17f84f"
        "maiyulao-cad-v14.0.0-windows-x86_64.zip" = "73e79acdbef5af1188137392dacd2b3dd4134e694b6661122b19a6418ad5c4d7"
        "maiyulao-cad-v14.0.0-windows-x86_64-win7.zip" = "3a6c0e9c39616fb8f622df46b466f3a834b2dc058f026ef6f813e79d47f0eb04"
    }
    "v13.5.0" = @{
        "maiyulao-cad-v13.5.0-android-aarch64.tar.gz" = "f37e2ba567f320a6aa8539167e0578d2052f75b50cc1932beb492793bbe0b8b7"
        "maiyulao-cad-v13.5.0-darwin-arm64.tar.gz" = "0b36b4392776c748e0816344ebf7f51c467e9cff2198386165e62cf2f02a842e"
        "maiyulao-cad-v13.5.0-darwin-x86_64.tar.gz" = "0b8beaa522b689395f6662a21cb0a6c9446c731e4e816f2b7e657c9b8f071459"
        "maiyulao-cad-v13.5.0-linux-aarch64.tar.gz" = "2808b9b09243c87e237fed519895dcbb096f526d8ce0a9dd7bba06080c559be6"
        "maiyulao-cad-v13.5.0-linux-x86_64.tar.gz" = "75a9b7e7f6f839c4f62b0043a97dabbe96a4c359ef81ed7950dd71f93bfacc79"
        "maiyulao-cad-v13.5.0-windows-x86_64.zip" = "f8016454cc9305946f9c25488f83ac290ba5313684749edd82d9ad45a6cca611"
        "maiyulao-cad-v13.5.0-windows-x86_64-win7.zip" = "0e7199efb401c02f1f72d8758b70b43e81efc86e930ccfa3eceb9f08795bab2c"
    }
    "v13.3.0" = @{
        "maiyulao-cad-v13.3.0-android-aarch64.tar.gz" = "15e2654b78a1552eb012653321dc41c3b643575636e14250887d13dffe532bbd"
        "maiyulao-cad-v13.3.0-darwin-arm64.tar.gz" = "6ed6516077cf0782c02314361b2879b7750fadf9ef34a5f073e012f0c843feb0"
        "maiyulao-cad-v13.3.0-darwin-x86_64.tar.gz" = "6f12ba43a800f8940e58ba5cc9af2c594e8e0cf4b42fa208a5bd964923b332cd"
        "maiyulao-cad-v13.3.0-linux-aarch64.tar.gz" = "a440c9d0377aa478727e607720ae81ac83245e457b2ba86eae00566b323ee0b5"
        "maiyulao-cad-v13.3.0-linux-x86_64.tar.gz" = "109be7c2a24a6dce7391df651a4b6561107f75438dc358c69561112623c113f4"
        "maiyulao-cad-v13.3.0-windows-x86_64.zip" = "da5bbf367cb66350f8cbee59eff640a1eccc5889fdaa4ca840b0296714ad16f5"
        "maiyulao-cad-v13.3.0-windows-x86_64-win7.zip" = "df86eade0e0f1e1985d3a87a03229fb0f3388b91891983cf72149039617ca80d"
    }
    "v13.1.0" = @{
        "maiyulao-cad-v13.1.0-android-aarch64.tar.gz" = "1974962d8f091975f6ce630988b2536744182574e8feb7ddb22850a48bed92c5"
        "maiyulao-cad-v13.1.0-darwin-arm64.tar.gz" = "cc758d3d12170f95f031d08670f208b514efb0b27f0e8443de9f3528a34ed2bc"
        "maiyulao-cad-v13.1.0-darwin-x86_64.tar.gz" = "6b8b59f53ed9538e0dcbf005236c8ca0b014ad036f62c51a8a7a723496a4f02e"
        "maiyulao-cad-v13.1.0-linux-aarch64.tar.gz" = "86f7c9ac31a4c71cc6a1be91ccfcd98bb78a71b5aa3aa4eb3e58efde87b0732f"
        "maiyulao-cad-v13.1.0-linux-x86_64.tar.gz" = "7396b5508a816da5b36a95a750e28374937af01756f9c1fdb44e248197b4eb8e"
        "maiyulao-cad-v13.1.0-windows-x86_64.zip" = "b16ed3f8b23074da9bd616d218eac728d3216384932f89a96ce3d57706aaaf7d"
        "maiyulao-cad-v13.1.0-windows-x86_64-win7.zip" = "c39a4e8f84e92eab6cd25da99258915105cb6ac75c0c4703c5d7d93cb0a0ecaa"
    }
    "v13.0.0" = @{
        "maiyulao-cad-v13.0.0-android-aarch64.tar.gz" = "bbcba7e20324546f10e6d9d3646cb8f55d26950064fbfbbcd141ee4879f3d2fc"
        "maiyulao-cad-v13.0.0-darwin-arm64.tar.gz" = "14f4094bd621df08d22d234cc749a427b2f4fba8a4ac9fd0efd0688d0d89ce0d"
        "maiyulao-cad-v13.0.0-darwin-x86_64.tar.gz" = "59613e830540b954e955d8cead5262854164261a7e5b1f6ff6ce340db3dc8690"
        "maiyulao-cad-v13.0.0-linux-aarch64.tar.gz" = "765217daa686ee5b3e52f1d705d0f6d0b78b3e108e4d1131447c8111e7781497"
        "maiyulao-cad-v13.0.0-linux-x86_64.tar.gz" = "5328db87283e2ac0bd1530e2db1a2f89b9207d96ef5be0bcafd6003765494017"
        "maiyulao-cad-v13.0.0-windows-x86_64.zip" = "69ff50dfda44d82e37dcc266e13c41d417424918770192fdfc614cf8811d5232"
        "maiyulao-cad-v13.0.0-windows-x86_64-win7.zip" = "8c7e4878c74ea9de8c02ebed42fc212deffc523a7463afd051e9d0a967bffb52"
    }
    "v12.5.0" = @{
        "maiyulao-cad-v12.5.0-android-aarch64.tar.gz" = "577cdfe559902cb8684b4b171de35f41c76c6619b13dda13eb9b7fcb7cce085b"
        "maiyulao-cad-v12.5.0-darwin-arm64.tar.gz" = "cf7c467c8e8a0ed60685c1f86e565e8ded9f3d0b5ed7ef9888809022dd10b072"
        "maiyulao-cad-v12.5.0-darwin-x86_64.tar.gz" = "11707ec17ea3be1bebe5d32cd08a48e68570903deb9f13359e896db5876b7b0c"
        "maiyulao-cad-v12.5.0-linux-aarch64.tar.gz" = "2f7edf009bf2ac1707c6ec9f40562cf8c24d642e85d2e4615ee479b23b037407"
        "maiyulao-cad-v12.5.0-linux-x86_64.tar.gz" = "b4c3296dc28ff7c04ceca2f26a9be1cfbd983c182021972ef34eb9a3d777eb1b"
        "maiyulao-cad-v12.5.0-windows-x86_64.zip" = "d6e48ebb4218c2540ee635dc0b35397f13ef27e816ded678d4ab4601a643fdc4"
        "maiyulao-cad-v12.5.0-windows-x86_64-win7.zip" = "ae4fd68d4472013fac26d80625d75bdfffa2dd31a11cee02dd80f1fb23a10d00"
    }
    "v12.4.0" = @{
        "maiyulao-cad-v12.4.0-android-aarch64.tar.gz" = "2a659ffe1e37b8703a5124bb2d2bdcb3afe4088f72dd14121884589c9537ead0"
        "maiyulao-cad-v12.4.0-darwin-arm64.tar.gz" = "303587444ad9cb7ee35e8a5a7ba44b56144c9e55433602398bcfa9e0a07ec019"
        "maiyulao-cad-v12.4.0-darwin-x86_64.tar.gz" = "a226d587ba241480c366f3c53da7b6f7ddd6fa50de5b1740c50d48cd5336f974"
        "maiyulao-cad-v12.4.0-linux-aarch64.tar.gz" = "9266bb4792e98147c0abff4f57bec5f869f64b2a11aec654efc1b57c1cc04bb3"
        "maiyulao-cad-v12.4.0-linux-x86_64.tar.gz" = "a5a9576d318004061eb8aa0f8165cff93bb7341c012207e4c1c86bc5e2d70acc"
        "maiyulao-cad-v12.4.0-windows-x86_64.zip" = "b794827a5276d3678a35f3727581d2d6a8c136140bada6f209edd5d2f48648dc"
        "maiyulao-cad-v12.4.0-windows-x86_64-win7.zip" = "ff5ee6cce361e4ca506c8bd54c9e7a3919bc2d722c42c7f5111a8c8c4ce3158b"
    }
    "v12.3.0" = @{
        "maiyulao-cad-v12.3.0-android-aarch64.tar.gz" = "e0841cf727e7ca0e5bb2f4c2f265f5f1770478d6381d0c984fed4be83680fa49"
        "maiyulao-cad-v12.3.0-darwin-arm64.tar.gz" = "ba21fb76ef37a5e208793e10c8921b6d4f1cfaff8a78888b19049fd5afacfb97"
        "maiyulao-cad-v12.3.0-darwin-x86_64.tar.gz" = "5a0dc053177e816d2e43c405256ee9e66935627acd9155df36d4ebf149736fa8"
        "maiyulao-cad-v12.3.0-linux-aarch64.tar.gz" = "ab95a4b7d15bfeb54e6a8ca96c6dda972bcfcf06e0a0e4786458c33c5b2012b0"
        "maiyulao-cad-v12.3.0-linux-x86_64.tar.gz" = "5f033a7c6a40f38375d9b3ce964825a30331598d1bbc2cc81a09b8d0b476c6e0"
        "maiyulao-cad-v12.3.0-windows-x86_64.zip" = "a2d443177cfc341f5e809c9df3a8cbfd558b98827cb0918becea226b30c63e28"
        "maiyulao-cad-v12.3.0-windows-x86_64-win7.zip" = "16860331639a7ea9421b55b785fdffedb27f8811c64d5e9cff1832a4d1c38a6a"
    }
    "v12.2.0" = @{
        "maiyulao-cad-v12.2.0-android-aarch64.tar.gz" = "4076d71d1519b481af9181734686b835289f9d94b8d0181bae258db0f73290fc"
        "maiyulao-cad-v12.2.0-darwin-arm64.tar.gz" = "fbe0930960464eea788ca93009097ec3efd49127a55e20a528f8993b764504c4"
        "maiyulao-cad-v12.2.0-darwin-x86_64.tar.gz" = "9c2c9ae031fd4703476afb83e3af2ad06a8e3a658c453998aff3ac40e64c4c39"
        "maiyulao-cad-v12.2.0-linux-aarch64.tar.gz" = "31f81f72bc0eb9a8d28c774812b161361e34dff9d8c402ef5d3258238c0e9825"
        "maiyulao-cad-v12.2.0-linux-x86_64.tar.gz" = "796e1a37c8df9c12e154f34d4fba290786221c36b100d2a24412250622b97173"
        "maiyulao-cad-v12.2.0-windows-x86_64.zip" = "da06d0935dc5601a605de5014409aaf894f0e9c6d02c767954ad0e58b4f38eae"
        "maiyulao-cad-v12.2.0-windows-x86_64-win7.zip" = "563a4e81d320b4132ba73797981bcf4028d1bbef3e9a2c357ca88bf90c790d54"
    }
    "v12.0.0" = @{
        "maiyulao-cad-v12.0.0-android-aarch64.tar.gz" = "75eb1cbca061aa867fdb29ec36f1e7f1dff69bfa7b4755edb5cbf9c0d45ab361"
        "maiyulao-cad-v12.0.0-darwin-arm64.tar.gz" = "b9d894686cbf13bd963af7b6fdcf6927e8a7ac4536ed5d5305ba9bb58af207e6"
        "maiyulao-cad-v12.0.0-darwin-x86_64.tar.gz" = "f962e6f1eaffb89c646714af1da2acfe19b2825ce54aa5a0d85c4c52c6a1513a"
        "maiyulao-cad-v12.0.0-linux-aarch64.tar.gz" = "928885c0bb04f78ce3714c295e3d36d84251e7b1f7d04578a7fd94d90f2c90dd"
        "maiyulao-cad-v12.0.0-linux-x86_64.tar.gz" = "486a1187429b89cfddefd849efade6fdc928f84421be8a9dad12b489ba263da2"
        "maiyulao-cad-v12.0.0-windows-x86_64.zip" = "79f54ec51bd602f2ac6b1a3a634ffe06c2aca63a0891a2bb3e23d4cb4fc1b109"
        "maiyulao-cad-v12.0.0-windows-x86_64-win7.zip" = "87e5d7cdce5f097177698e74a383ac6e1645ff71db1cb5bc08884922320bd24f"
    }
    "v11.7.0" = @{
        "maiyulao-cad-v11.7.0-android-aarch64.tar.gz" = "829bd365b9b372d8b3d79b2251717f7f16cc54ff5f4005455aec100ef76a1793"
        "maiyulao-cad-v11.7.0-darwin-arm64.tar.gz" = "be66298cd6f9469b332faea8d41121a730c732e09605f804ae0b06ba490c98d9"
        "maiyulao-cad-v11.7.0-darwin-x86_64.tar.gz" = "b2821a4f47d59a1374c345c9dba7c7cc2d7a6d59a130b0a3b69f923e983500c6"
        "maiyulao-cad-v11.7.0-linux-aarch64.tar.gz" = "b566373bb590e657c35bc3de1539713623ed8e8df7226a7fc37626bdaf392dcc"
        "maiyulao-cad-v11.7.0-linux-x86_64.tar.gz" = "0059698a7faa348aeaf19e362db23e24e908844abb048b5137841e8dfe2e8d87"
        "maiyulao-cad-v11.7.0-windows-x86_64.zip" = "876cdcc2ffd21cef87bee25245bb1a7b95596f1ef9e7444cfe99b7c0b1ff0433"
        "maiyulao-cad-v11.7.0-windows-x86_64-win7.zip" = "1bdb0bb59973ec64c4decdfb77dad65005acd80859dc29b5e91df05c872509db"
    }
    "v11.6.0" = @{
        "maiyulao-cad-v11.6.0-android-aarch64.tar.gz" = "ab90c781b4be1bd4f838700a91de4b856888c7877c584f5f5d46bb68e82483f8"
        "maiyulao-cad-v11.6.0-darwin-arm64.tar.gz" = "96c3fb4f0102c6d9778155b5d7b31d49e7e0f9a549ded3f485059693d057417a"
        "maiyulao-cad-v11.6.0-darwin-x86_64.tar.gz" = "43cb426f4291dcb75a6645f4c379f2a240ebec7b31a3a646ede446200ab9e97c"
        "maiyulao-cad-v11.6.0-linux-aarch64.tar.gz" = "28f9f5c9d8167485c5b314de70a289fd5aff05b6f58fff71eccea70f72e67862"
        "maiyulao-cad-v11.6.0-linux-x86_64.tar.gz" = "f735458bb5c5b9f8b88a8459936a29c6e70169a58fc261aad55842a547e4f4e3"
        "maiyulao-cad-v11.6.0-windows-x86_64.zip" = "319edcc13256c96bff615212f9de1e9bb3abf3bc6fc11312c1bb343df59515ee"
        "maiyulao-cad-v11.6.0-windows-x86_64-win7.zip" = "744034fc2507b6713ee3505bdcd2b132829eaec8bf342797505b0639abc71d26"
    }
    "v11.5.0" = @{
        "maiyulao-cad-v11.5.0-android-aarch64.tar.gz" = "b38824c1da2c8c3d7e3d72c52ad6f8819d2ddd49eecfc71d38c118ab32415f36"
        "maiyulao-cad-v11.5.0-darwin-arm64.tar.gz" = "1b0d4cd8ac5acfe330d5d1464296965e02ca03a6ab9a96960bb72e8031263f17"
        "maiyulao-cad-v11.5.0-darwin-x86_64.tar.gz" = "7bcce3fe27465d6dc7f9ced612008f0723435d525764953a99ba8b85af4e9115"
        "maiyulao-cad-v11.5.0-linux-aarch64.tar.gz" = "dc0b94c85b8bd82b040615863305b98ab434410c4be86bc0cf879ab2ede2f87c"
        "maiyulao-cad-v11.5.0-linux-x86_64.tar.gz" = "2ec4675622644f92572b8ff3ac9fbe68a12a69ce41095c7f389cd1601ca02744"
        "maiyulao-cad-v11.5.0-windows-x86_64.zip" = "9f65609cd6aed8056e5ae088a5d50c7da3278a2d476bb9c2fc2733c87970c9e3"
        "maiyulao-cad-v11.5.0-windows-x86_64-win7.zip" = "2769c53cd073252b99525c6fca8d67c41593001d61a5b22d7b1068d7cf476861"
    }
    "v11.4.0" = @{
        "maiyulao-cad-v11.4.0-android-aarch64.tar.gz" = "b228c00021726fa8cf8fbef52b87b4f57b3c1ce9476b9ec4bc7e80c1b5c9a2ec"
        "maiyulao-cad-v11.4.0-darwin-arm64.tar.gz" = "f865b12ccba786a966cdd1bb0b5aee42958029cf47e6f9bc30c12140bd40e0fd"
        "maiyulao-cad-v11.4.0-darwin-x86_64.tar.gz" = "27f0520bd2c467a33408da15c5a4ba2e706e652b4337ae3d7e7abbf853f3df68"
        "maiyulao-cad-v11.4.0-linux-aarch64.tar.gz" = "4c995afa6aabaae35546b178679c0dbc4dd1397f267a7d557b3852310c6bdd7d"
        "maiyulao-cad-v11.4.0-linux-x86_64.tar.gz" = "7cf015514d53d84ae1c4f1c4407c1dd751ceeb97ed704f7ca4028168da63cdb7"
        "maiyulao-cad-v11.4.0-windows-x86_64.zip" = "3ccc89ca5f57eb56f79074996aaed039171c26145e8521aabefd57e35f530238"
        "maiyulao-cad-v11.4.0-windows-x86_64-win7.zip" = "003f6e20b26719febc2fb75b5a46c613f7d45d0cc82a62dab864eed72c58ca99"
    }
    "v11.3.1" = @{
        "maiyulao-cad-v11.3.1-android-aarch64.tar.gz" = "f904e7fd7d049b7ae7fde70245d49c7d3d5dd25756e757e781f2356faf058551"
        "maiyulao-cad-v11.3.1-darwin-arm64.tar.gz" = "75eada5698a24e1d0888af79f92a1d05f4e30b13527b5364c3dfda98456a3698"
        "maiyulao-cad-v11.3.1-darwin-x86_64.tar.gz" = "ceb2a6bb612db0e5b85bde8edef2d8004c59057968b6cdddf08df9176d674a08"
        "maiyulao-cad-v11.3.1-linux-aarch64.tar.gz" = "4e3138b1391447c70fe2b678eaf1ca14a9f34b38cf4193f136fc42ff4531fee7"
        "maiyulao-cad-v11.3.1-linux-x86_64.tar.gz" = "d12e4a7eb5ccd3a5ab0da01088acb72f49f02904f6e4496b4ee59660d3ccc700"
        "maiyulao-cad-v11.3.1-windows-x86_64.zip" = "1a31d6356c8d5c498da5bb859aa0fd7e5d33aaa9f9cd7605cd1843e853d1e4cf"
        "maiyulao-cad-v11.3.1-windows-x86_64-win7.zip" = "4db83234677c64b569a3f7bc1304c23bd2a687b928e5266c4a105286ac0a03dc"
    }
    "v11.2.1" = @{
        "maiyulao-cad-v11.2.1-android-aarch64.tar.gz" = "021656b853206f1ddef0ff63b713420898a37cc78ca0581c9604fe8638deadb8"
        "maiyulao-cad-v11.2.1-darwin-arm64.tar.gz" = "72bb146d0b78013f76b27d6fe750117fd76d0904d89816a8388a565b5505a72c"
        "maiyulao-cad-v11.2.1-linux-aarch64.tar.gz" = "58cb771c6f98e89997b22d19908750354b74058999f06e13779195b3c45d5ec6"
        "maiyulao-cad-v11.2.1-linux-x86_64.tar.gz" = "ecb008ad96ed09abfe88222c5d081873ff434ca9f471290a33181b43c904476d"
        "maiyulao-cad-v11.2.1-windows-x86_64.zip" = "59d0020a8196f5c6fafc4daa9f48d7f264d67152ef0fa2ca9a7cecc48c9f2847"
    }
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
        # Release tags start with "v"; accept a bare "12.0.0" as well.
        return ($env:MAIYULAO_CAD_VERSION -replace '^(?=[0-9])', 'v')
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

function Move-InstalledBinaryAside {
    param([string]$Dir)
    Get-ChildItem -LiteralPath $Dir -Filter "maiyulao-cad.exe.*.old" -ErrorAction SilentlyContinue | ForEach-Object {
        Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue
    }
    $Current = Join-Path $Dir "maiyulao-cad.exe"
    if (-not (Test-Path -LiteralPath $Current)) {
        return $null
    }
    $AsideName = "maiyulao-cad.exe.$([guid]::NewGuid().ToString('N')).old"
    Rename-Item -LiteralPath $Current -NewName $AsideName
    return (Join-Path $Dir $AsideName)
}

function Publish-EnvironmentChange {
    if (-not ("MaiyulaoCad.NativeMethods" -as [type])) {
        Add-Type -Namespace MaiyulaoCad -Name NativeMethods -MemberDefinition @'
[DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
public static extern IntPtr SendMessageTimeout(IntPtr hWnd, uint Msg, UIntPtr wParam, string lParam, uint fuFlags, uint uTimeout, out UIntPtr lpdwResult);
'@
    }
    $Result = [UIntPtr]::Zero
    [void][MaiyulaoCad.NativeMethods]::SendMessageTimeout([IntPtr]0xffff, 0x1A, [UIntPtr]::Zero, "Environment", 2, 5000, [ref]$Result)
}

function Add-WebViewerShortcut {
    # Start Menu entry for the launcher shipped in newer archives: it runs
    # `maiyulao-cad.exe web --open [file]` in a visible console, so closing that window
    # stops the viewer, and a .dwg/.dxf dropped on the shortcut opens directly.
    param([string]$Dir)
    $Launcher = Join-Path $Dir "Maiyulao-CAD-Web.cmd"
    if (-not (Test-Path -LiteralPath $Launcher)) {
        return $null
    }
    $Programs = [Environment]::GetFolderPath([Environment+SpecialFolder]::Programs)
    if (-not $Programs) {
        return $null
    }
    $LinkPath = Join-Path $Programs "Maiyulao CAD Web Viewer.lnk"
    $Shell = New-Object -ComObject WScript.Shell
    $Link = $Shell.CreateShortcut($LinkPath)
    $Link.TargetPath = $Launcher
    $Link.WorkingDirectory = $Dir
    $Link.IconLocation = (Join-Path $Dir "maiyulao-cad.exe") + ",0"
    $Link.Description = "Open DWG/DXF drawings in the Maiyulao CAD web viewer"
    $Link.Save()
    return $LinkPath
}

function Add-UserPathEntry {
    param(
        [string]$Dir,
        [string]$EnvironmentKey = "Environment"
    )
    $Key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($EnvironmentKey)
    try {
        $Raw = [string]$Key.GetValue("Path", "", [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        $Wanted = $Dir.TrimEnd('\')
        foreach ($Entry in ($Raw -split ';')) {
            if ($Entry -and ([Environment]::ExpandEnvironmentVariables($Entry).TrimEnd('\') -ieq $Wanted)) {
                return $false
            }
        }
        $NewPath = if ($Raw) { "$Dir;$Raw" } else { $Dir }
        $Key.SetValue("Path", $NewPath, [Microsoft.Win32.RegistryValueKind]::ExpandString)
    } finally {
        $Key.Close()
    }
    Publish-EnvironmentChange
    return $true
}

$Version = Resolve-LatestVersion
$InstallDir = if ($env:MAIYULAO_CAD_INSTALL_DIR) { $env:MAIYULAO_CAD_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "maiyulao-cad\bin" }
# A relative directory in PATH would be looked up from the current folder of every program.
$InstallDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallDir)
$IsLegacyWin = ($env:MAIYULAO_CAD_WIN7 -eq "1") -or ([System.Environment]::OSVersion.Version -lt [Version]"10.0")
$TargetSuffix = if ($IsLegacyWin) { "windows-x86_64-win7" } else { "windows-x86_64" }
$Asset = "maiyulao-cad-$Version-$TargetSuffix.zip"
$Base = if ($env:MAIYULAO_CAD_DOWNLOAD_BASE) { $env:MAIYULAO_CAD_DOWNLOAD_BASE.TrimEnd('/') } else { "https://github.com/$Repo/releases/download/$Version" }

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
            $ExpectedHash = $BuiltinSha256[$Version][$Asset].ToLowerInvariant()
            if ($ExpectedHash -notmatch '^[0-9a-f]{64}$') {
                throw "Invalid built-in SHA256 format for ${Asset}: $ExpectedHash. Refusing to install."
            }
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
    $Aside = Move-InstalledBinaryAside -Dir $InstallDir
    try {
        Expand-Archive -Path $ZipPath -DestinationPath $InstallDir -Force
    } catch {
        if ($Aside) {
            Move-Item -LiteralPath $Aside -Destination (Join-Path $InstallDir "maiyulao-cad.exe") -Force -ErrorAction SilentlyContinue
        }
        throw
    }
    if ($Aside) {
        Remove-Item -LiteralPath $Aside -Force -ErrorAction SilentlyContinue
        if (Test-Path -LiteralPath $Aside) {
            Write-Warning "The previous maiyulao-cad.exe is still running (for example as an MCP server). Restart that application to use $Version; the old copy is removed on the next install."
        }
    }

    if (Add-UserPathEntry -Dir $InstallDir) {
        $env:Path = "$InstallDir;$env:Path"
        Write-Host "Added $InstallDir to user PATH."
    }

    $BinPath = Join-Path $InstallDir "maiyulao-cad.exe"
    Write-Host "Installed to $BinPath"
    & $BinPath --version
    if (-not $NoShortcut -and $env:MAIYULAO_NO_SHORTCUT -ne "1") {
        try {
            $LinkPath = Add-WebViewerShortcut -Dir $InstallDir
            if ($LinkPath) {
                Write-Host "Start Menu: $LinkPath (double-click, or drop a .dwg/.dxf on it)"
            }
        } catch {
            Write-Warning "Could not create the Start Menu shortcut: $($_.Exception.Message)"
        }
    }
    Write-Host "Web viewer: maiyulao-cad web --open [drawing.dwg]  (close the window or Ctrl+C to stop)"
} finally {
    Remove-Item -Recurse -Force $TmpDir -ErrorAction SilentlyContinue
}
