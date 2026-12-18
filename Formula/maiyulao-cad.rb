class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "11.4.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-darwin-arm64.tar.gz"
      sha256 "f865b12ccba786a966cdd1bb0b5aee42958029cf47e6f9bc30c12140bd40e0fd"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-darwin-x86_64.tar.gz"
      sha256 "27f0520bd2c467a33408da15c5a4ba2e706e652b4337ae3d7e7abbf853f3df68"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-linux-aarch64.tar.gz"
      sha256 "4c995afa6aabaae35546b178679c0dbc4dd1397f267a7d557b3852310c6bdd7d"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-linux-x86_64.tar.gz"
      sha256 "7cf015514d53d84ae1c4f1c4407c1dd751ceeb97ed704f7ca4028168da63cdb7"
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
