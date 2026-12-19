class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "11.6.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.6.0/maiyulao-cad-v11.6.0-darwin-arm64.tar.gz"
      sha256 "96c3fb4f0102c6d9778155b5d7b31d49e7e0f9a549ded3f485059693d057417a"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.6.0/maiyulao-cad-v11.6.0-darwin-x86_64.tar.gz"
      sha256 "43cb426f4291dcb75a6645f4c379f2a240ebec7b31a3a646ede446200ab9e97c"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.6.0/maiyulao-cad-v11.6.0-linux-aarch64.tar.gz"
      sha256 "28f9f5c9d8167485c5b314de70a289fd5aff05b6f58fff71eccea70f72e67862"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.6.0/maiyulao-cad-v11.6.0-linux-x86_64.tar.gz"
      sha256 "f735458bb5c5b9f8b88a8459936a29c6e70169a58fc261aad55842a547e4f4e3"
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
