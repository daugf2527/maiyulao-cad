class MaiyulaoCad < Formula
  desc "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) viewer, renderer, vector PDF, Scene-IR & MCP CLI"
  homepage "https://github.com/daugf2527/maiyulao-cad"
  version "10.0.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v10.0.0/maiyulao-cad-v10.0.0-darwin-arm64.tar.gz"
      sha256 "27818a793faabd08303aea69d6b9092287f630af20284d5664ec4a92b9edf458"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v10.0.0/maiyulao-cad-v10.0.0-darwin-x86_64.tar.gz"
      sha256 "507dbca89badb061a1f56db407adb4e780cb5ca8605464416bee91e088bafb4f"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v10.0.0/maiyulao-cad-v10.0.0-linux-aarch64.tar.gz"
      sha256 "5432a27931f2875d140984ad0ca9e0df26f1fa143ae68ac57e368f8b4db578b9"
    else
      url "https://github.com/daugf2527/maiyulao-cad/releases/download/v10.0.0/maiyulao-cad-v10.0.0-linux-x86_64.tar.gz"
      sha256 "e74c7681962760e3b4344418d71ee81bade0e4f3211d122bbb4606f65253e474"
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
