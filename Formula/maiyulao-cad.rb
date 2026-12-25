class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "12.5.0"
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.5.0/maiyulao-cad-v12.5.0-darwin-arm64.tar.gz"
      sha256 "cf7c467c8e8a0ed60685c1f86e565e8ded9f3d0b5ed7ef9888809022dd10b072"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.5.0/maiyulao-cad-v12.5.0-darwin-x86_64.tar.gz"
      sha256 "11707ec17ea3be1bebe5d32cd08a48e68570903deb9f13359e896db5876b7b0c"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.5.0/maiyulao-cad-v12.5.0-linux-aarch64.tar.gz"
      sha256 "2f7edf009bf2ac1707c6ec9f40562cf8c24d642e85d2e4615ee479b23b037407"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.5.0/maiyulao-cad-v12.5.0-linux-x86_64.tar.gz"
      sha256 "b4c3296dc28ff7c04ceca2f26a9be1cfbd983c182021972ef34eb9a3d777eb1b"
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
