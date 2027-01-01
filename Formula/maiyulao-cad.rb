class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "14.0.0"
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v14.0.0/maiyulao-cad-v14.0.0-darwin-arm64.tar.gz"
      sha256 "b6210cd2666a284ec74221dc0fd77f6ac2d2d23b1f866239dd770a8d1b7b1dba"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v14.0.0/maiyulao-cad-v14.0.0-darwin-x86_64.tar.gz"
      sha256 "fecaf9a64d09269ffd998aac7e5f9d368f95b9312a4234a3419eab0be29b88c4"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v14.0.0/maiyulao-cad-v14.0.0-linux-aarch64.tar.gz"
      sha256 "6a9bca26041b735e5ec19b105f4c84650183d2f9b59e8f8930f6f06ca92f277a"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v14.0.0/maiyulao-cad-v14.0.0-linux-x86_64.tar.gz"
      sha256 "8ae1d8ad7809acae35a7930a2c1c1c6a0e756e2d4de79774f6a333823a17f84f"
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
