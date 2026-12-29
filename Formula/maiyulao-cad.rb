class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "13.5.0"
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.5.0/maiyulao-cad-v13.5.0-darwin-arm64.tar.gz"
      sha256 "0b36b4392776c748e0816344ebf7f51c467e9cff2198386165e62cf2f02a842e"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.5.0/maiyulao-cad-v13.5.0-darwin-x86_64.tar.gz"
      sha256 "0b8beaa522b689395f6662a21cb0a6c9446c731e4e816f2b7e657c9b8f071459"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.5.0/maiyulao-cad-v13.5.0-linux-aarch64.tar.gz"
      sha256 "2808b9b09243c87e237fed519895dcbb096f526d8ce0a9dd7bba06080c559be6"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v13.5.0/maiyulao-cad-v13.5.0-linux-x86_64.tar.gz"
      sha256 "75a9b7e7f6f839c4f62b0043a97dabbe96a4c359ef81ed7950dd71f93bfacc79"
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
