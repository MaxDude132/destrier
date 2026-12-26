#!/bin/sh
# Writes the Homebrew formula for one release of dst to standard output,
# taking each archive's SHA-256 sum from the release's SHA256SUMS file.
#
#     packaging/homebrew-formula.sh 1.0.0 SHA256SUMS > destrier.rb
#
# .github/workflows/publish.yml puts the result in the tap repository
# MaxDude132/homebrew-tap as Formula/destrier.rb, so that
# `brew install maxdude132/tap/destrier` installs it.
set -eu

version=${1:?usage: homebrew-formula.sh VERSION SHA256SUMS}
sums=${2:?usage: homebrew-formula.sh VERSION SHA256SUMS}
version=${version#v}

sum() {
    found=$(awk -v file="dst-$version-$1.tar.gz" '$2 == file || $2 == "*" file { print $1 }' "$sums")
    if [ -z "$found" ]; then
        echo "homebrew-formula.sh: $sums has no sum for dst-$version-$1.tar.gz" >&2
        exit 1
    fi
    echo "$found"
}
macos_arm64=$(sum macos-arm64)
linux_arm64=$(sum linux-arm64)
linux_x86_64=$(sum linux-x86_64)
base="https://github.com/MaxDude132/destrier/releases/download/v$version"

cat <<FORMULA
# Written by packaging/homebrew-formula.sh in MaxDude132/destrier for each
# release; edit that script rather than this file.
class Destrier < Formula
  desc "Compiler for Destrier, a language with implicit dataflow concurrency"
  homepage "https://maxdude132.github.io/destrier/"

  on_macos do
    # There is no prebuilt dst for Intel Macs.
    depends_on arch: :arm64

    on_arm do
      url "$base/dst-$version-macos-arm64.tar.gz"
      sha256 "$macos_arm64"
    end
  end

  on_linux do
    on_arm do
      url "$base/dst-$version-linux-arm64.tar.gz"
      sha256 "$linux_arm64"
    end
    on_intel do
      url "$base/dst-$version-linux-x86_64.tar.gz"
      sha256 "$linux_x86_64"
    end
  end

  def install
    # dst looks for the screen readers' library (libdestrier_access, in
    # newer releases) in its own folder, so both go in libexec and bin
    # gets a script that runs dst from there.
    libexec.install "dst"
    libexec.install Dir["libdestrier_access.*"]
    bin.write_exec_script libexec/"dst"
  end

  def caveats
    <<~EOS
      dst links each program with a C compiler: on macOS the Xcode Command
      Line Tools (xcode-select --install), on Linux gcc or clang.
    EOS
  end

  test do
    assert_equal "dst #{version}", shell_output("#{bin}/dst --version").strip
    (testpath/"hello.dst").write 'print("Hello, world")'
    assert_equal "Hello, world", shell_output("#{bin}/dst run hello.dst").strip
  end
end
FORMULA
