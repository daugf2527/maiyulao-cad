class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "12.2.0"
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.2.0/maiyulao-cad-v12.2.0-darwin-arm64.tar.gz"
      sha256 "fbe0930960464eea788ca93009097ec3efd49127a55e20a528f8993b764504c4"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.2.0/maiyulao-cad-v12.2.0-darwin-x86_64.tar.gz"
      sha256 "9c2c9ae031fd4703476afb83e3af2ad06a8e3a658c453998aff3ac40e64c4c39"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.2.0/maiyulao-cad-v12.2.0-linux-aarch64.tar.gz"
      sha256 "31f81f72bc0eb9a8d28c774812b161361e34dff9d8c402ef5d3258238c0e9825"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v12.2.0/maiyulao-cad-v12.2.0-linux-x86_64.tar.gz"
      sha256 "796e1a37c8df9c12e154f34d4fba290786221c36b100d2a24412250622b97173"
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
