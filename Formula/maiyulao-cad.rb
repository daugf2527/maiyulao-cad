class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "8.0.2"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v8.0.2/maiyulao-cad-v8.0.2-darwin-arm64.tar.gz"
      sha256 "8fc2b9ec07bc067d35519883dca3e6ef1dabe5ec2364c21b7954c35cd6666ebe"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v8.0.2/maiyulao-cad-v8.0.2-darwin-x86_64.tar.gz"
      sha256 "1cd318e9f12f23c09f3030d55bf2b2b52b5289a8dea00110629a0112befaaea2"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v8.0.2/maiyulao-cad-v8.0.2-linux-aarch64.tar.gz"
      sha256 "16ae457d4771563600e3357379fecf56e1bd351f27e5ea9b77c0f600e0a1df72"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v8.0.2/maiyulao-cad-v8.0.2-linux-x86_64.tar.gz"
      sha256 "4b52723ffdcfbfa79938eb6a4aa1e22cd6b96c7cf114a067fdfa5f3d683e8b6f"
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
