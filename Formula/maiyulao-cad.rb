class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "12.3.0"
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.3.0/maiyulao-cad-v12.3.0-darwin-arm64.tar.gz"
      sha256 "ba21fb76ef37a5e208793e10c8921b6d4f1cfaff8a78888b19049fd5afacfb97"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.3.0/maiyulao-cad-v12.3.0-darwin-x86_64.tar.gz"
      sha256 "5a0dc053177e816d2e43c405256ee9e66935627acd9155df36d4ebf149736fa8"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.3.0/maiyulao-cad-v12.3.0-linux-aarch64.tar.gz"
      sha256 "ab95a4b7d15bfeb54e6a8ca96c6dda972bcfcf06e0a0e4786458c33c5b2012b0"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.3.0/maiyulao-cad-v12.3.0-linux-x86_64.tar.gz"
      sha256 "5f033a7c6a40f38375d9b3ce964825a30331598d1bbc2cc81a09b8d0b476c6e0"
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
