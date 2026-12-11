class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "11.0.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.0.0/maiyulao-cad-v11.0.0-darwin-arm64.tar.gz"
      sha256 "1bd8521f1d3a6844c96eb697a351ca37c7408346ae094e696c5ec720c129a6d0"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.0.0/maiyulao-cad-v11.0.0-darwin-x86_64.tar.gz"
      sha256 "a8f135588f23b61328eb45a911b2f9580f1dcd2b21c3182871c653e49c093ee6"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.0.0/maiyulao-cad-v11.0.0-linux-aarch64.tar.gz"
      sha256 "0f6331a0dc49430799b7b12baa0d51da6d50bdacae9cbcf43cf6704146707e1a"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.0.0/maiyulao-cad-v11.0.0-linux-x86_64.tar.gz"
      sha256 "fd072a947acfe0b67a0ae2b59d2e7451dad71d99b9b119dda88d17e5594f84ed"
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
