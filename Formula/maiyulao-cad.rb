class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "13.0.0"
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.0.0/maiyulao-cad-v13.0.0-darwin-arm64.tar.gz"
      sha256 "14f4094bd621df08d22d234cc749a427b2f4fba8a4ac9fd0efd0688d0d89ce0d"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.0.0/maiyulao-cad-v13.0.0-darwin-x86_64.tar.gz"
      sha256 "59613e830540b954e955d8cead5262854164261a7e5b1f6ff6ce340db3dc8690"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.0.0/maiyulao-cad-v13.0.0-linux-aarch64.tar.gz"
      sha256 "765217daa686ee5b3e52f1d705d0f6d0b78b3e108e4d1131447c8111e7781497"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.0.0/maiyulao-cad-v13.0.0-linux-x86_64.tar.gz"
      sha256 "5328db87283e2ac0bd1530e2db1a2f89b9207d96ef5be0bcafd6003765494017"
    end
  end

  def install
    bin.install "maiyulao-cad"
    bin.install_symlink "maiyulao-cad" => "cadpeek-rs"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/maiyulao-cad --version")
  end
end
