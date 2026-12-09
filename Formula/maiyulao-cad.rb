# NOTE: Intentionally pinned at published v8.0.1 with verified release SHA-256 checksums.
# Do NOT bump to 8.0.2 until the v8.0.2 GitHub Release artifacts and SHA256SUMS.txt exist,
# otherwise `brew install` will fail with a SHA-256 mismatch (Catch-22).
class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "8.0.1"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v8.0.1/maiyulao-cad-v8.0.1-darwin-arm64.tar.gz"
      sha256 "af93c4e7bbb8bfc3ecdc14f6d45c45e448d09a2150c26a66adf37cb9a3ba404f"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v8.0.1/maiyulao-cad-v8.0.1-darwin-x86_64.tar.gz"
      sha256 "6ec185090d6236bfeb23edd782ad46b9b78b5a3c0099aec7367d800e736fd548"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v8.0.1/maiyulao-cad-v8.0.1-linux-aarch64.tar.gz"
      sha256 "8f44a38acdcab036e414e0da042d695bfadde670a1293912a87338649959bc4a"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v8.0.1/maiyulao-cad-v8.0.1-linux-x86_64.tar.gz"
      sha256 "324f88e6779ef6cf91d92f87cece763317077dc2eba55054042ab344e99d0de9"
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
