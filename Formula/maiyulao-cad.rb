class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "11.7.0"
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.7.0/maiyulao-cad-v11.7.0-darwin-arm64.tar.gz"
      sha256 "be66298cd6f9469b332faea8d41121a730c732e09605f804ae0b06ba490c98d9"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.7.0/maiyulao-cad-v11.7.0-darwin-x86_64.tar.gz"
      sha256 "b2821a4f47d59a1374c345c9dba7c7cc2d7a6d59a130b0a3b69f923e983500c6"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.7.0/maiyulao-cad-v11.7.0-linux-aarch64.tar.gz"
      sha256 "b566373bb590e657c35bc3de1539713623ed8e8df7226a7fc37626bdaf392dcc"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.7.0/maiyulao-cad-v11.7.0-linux-x86_64.tar.gz"
      sha256 "0059698a7faa348aeaf19e362db23e24e908844abb048b5137841e8dfe2e8d87"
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
