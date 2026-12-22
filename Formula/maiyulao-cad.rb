class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "12.0.0"
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.0.0/maiyulao-cad-v12.0.0-darwin-arm64.tar.gz"
      sha256 "b9d894686cbf13bd963af7b6fdcf6927e8a7ac4536ed5d5305ba9bb58af207e6"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.0.0/maiyulao-cad-v12.0.0-darwin-x86_64.tar.gz"
      sha256 "f962e6f1eaffb89c646714af1da2acfe19b2825ce54aa5a0d85c4c52c6a1513a"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.0.0/maiyulao-cad-v12.0.0-linux-aarch64.tar.gz"
      sha256 "928885c0bb04f78ce3714c295e3d36d84251e7b1f7d04578a7fd94d90f2c90dd"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.0.0/maiyulao-cad-v12.0.0-linux-x86_64.tar.gz"
      sha256 "486a1187429b89cfddefd849efade6fdc928f84421be8a9dad12b489ba263da2"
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
