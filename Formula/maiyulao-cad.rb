class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "8.0.1"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v8.0.1/maiyulao-cad-v8.0.1-darwin-arm64.tar.gz"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v8.0.1/maiyulao-cad-v8.0.1-darwin-x86_64.tar.gz"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v8.0.1/maiyulao-cad-v8.0.1-linux-aarch64.tar.gz"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v8.0.1/maiyulao-cad-v8.0.1-linux-x86_64.tar.gz"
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
