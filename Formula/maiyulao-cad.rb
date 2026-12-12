class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "11.1.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.1.0/maiyulao-cad-v11.1.0-darwin-arm64.tar.gz"
      sha256 "c2cb77959af6886a3b1e0d1365da588e7352b4f611186140f3b553e1b10c2eb4"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.1.0/maiyulao-cad-v11.1.0-darwin-x86_64.tar.gz"
      sha256 "08f180d3034bf6964c0472e98a64cb51ae7ba7cd392fd707670ee1729a1410fb"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.1.0/maiyulao-cad-v11.1.0-linux-aarch64.tar.gz"
      sha256 "cf095a0e3fbe61b21ab35e0e1384e73b484828929c98c6851c1517584f80487f"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v11.1.0/maiyulao-cad-v11.1.0-linux-x86_64.tar.gz"
      sha256 "2867796cc28535ae89ece9fbf975c475862318fc29f90cfaf91288dcfb49b77a"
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
