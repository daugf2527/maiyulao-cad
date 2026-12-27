class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "13.1.0"
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.1.0/maiyulao-cad-v13.1.0-darwin-arm64.tar.gz"
      sha256 "cc758d3d12170f95f031d08670f208b514efb0b27f0e8443de9f3528a34ed2bc"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.1.0/maiyulao-cad-v13.1.0-darwin-x86_64.tar.gz"
      sha256 "6b8b59f53ed9538e0dcbf005236c8ca0b014ad036f62c51a8a7a723496a4f02e"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.1.0/maiyulao-cad-v13.1.0-linux-aarch64.tar.gz"
      sha256 "86f7c9ac31a4c71cc6a1be91ccfcd98bb78a71b5aa3aa4eb3e58efde87b0732f"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.1.0/maiyulao-cad-v13.1.0-linux-x86_64.tar.gz"
      sha256 "7396b5508a816da5b36a95a750e28374937af01756f9c1fdb44e248197b4eb8e"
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
