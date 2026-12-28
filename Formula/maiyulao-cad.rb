class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "13.3.0"
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.3.0/maiyulao-cad-v13.3.0-darwin-arm64.tar.gz"
      sha256 "6ed6516077cf0782c02314361b2879b7750fadf9ef34a5f073e012f0c843feb0"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.3.0/maiyulao-cad-v13.3.0-darwin-x86_64.tar.gz"
      sha256 "6f12ba43a800f8940e58ba5cc9af2c594e8e0cf4b42fa208a5bd964923b332cd"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.3.0/maiyulao-cad-v13.3.0-linux-aarch64.tar.gz"
      sha256 "a440c9d0377aa478727e607720ae81ac83245e457b2ba86eae00566b323ee0b5"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.3.0/maiyulao-cad-v13.3.0-linux-x86_64.tar.gz"
      sha256 "109be7c2a24a6dce7391df651a4b6561107f75438dc358c69561112623c113f4"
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
