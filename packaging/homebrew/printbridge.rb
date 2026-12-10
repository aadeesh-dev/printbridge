class Printbridge < Formula
  desc "Universal USB print server, quirks engine, and AirPrint/IPP bridge"
  homepage "https://github.com/__REPO__"
  version "__VERSION__"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/__REPO__/releases/download/v__VERSION__/printbridge-__VERSION__-aarch64-apple-darwin.tar.gz"
      sha256 "__SHA256_MACOS_ARM64__"
    end

    on_intel do
      url "https://github.com/__REPO__/releases/download/v__VERSION__/printbridge-__VERSION__-x86_64-apple-darwin.tar.gz"
      sha256 "__SHA256_MACOS_X86_64__"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/__REPO__/releases/download/v__VERSION__/printbridge-__VERSION__-aarch64-unknown-linux-musl.tar.gz"
      sha256 "__SHA256_LINUX_ARM64__"
    end

    on_intel do
      url "https://github.com/__REPO__/releases/download/v__VERSION__/printbridge-__VERSION__-x86_64-unknown-linux-musl.tar.gz"
      sha256 "__SHA256_LINUX_X86_64__"
    end
  end

  def install
    bin.install "printbridge"
  end

  service do
    run [opt_bin/"printbridge", "serve"]
    keep_alive true
    working_dir var
    log_path var/"log/printbridge.log"
    error_log_path var/"log/printbridge.log"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/printbridge --version")
  end
end
