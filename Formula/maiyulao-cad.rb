class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "12.4.0"
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.4.0/maiyulao-cad-v12.4.0-darwin-arm64.tar.gz"
      sha256 "303587444ad9cb7ee35e8a5a7ba44b56144c9e55433602398bcfa9e0a07ec019"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.4.0/maiyulao-cad-v12.4.0-darwin-x86_64.tar.gz"
      sha256 "a226d587ba241480c366f3c53da7b6f7ddd6fa50de5b1740c50d48cd5336f974"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.4.0/maiyulao-cad-v12.4.0-linux-aarch64.tar.gz"
      sha256 "9266bb4792e98147c0abff4f57bec5f869f64b2a11aec654efc1b57c1cc04bb3"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.4.0/maiyulao-cad-v12.4.0-linux-x86_64.tar.gz"
      sha256 "a5a9576d318004061eb8aa0f8165cff93bb7341c012207e4c1c86bc5e2d70acc"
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
