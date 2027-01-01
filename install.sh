#!/bin/sh
# Installs `dst`, the Destrier compiler, from the GitHub releases.
#
#     curl -fsSL https://raw.githubusercontent.com/MaxDude132/destrier/main/install.sh | sh
#     curl -fsSL .../install.sh | sh -s -- --nightly
#     sh install.sh --version 1.6.4 --dir /usr/local/bin
#     sh install.sh --verify
#
# It picks the archive for this system, checks it against the release's
# SHA256SUMS, and puts `dst` in ~/.local/bin unless --dir says otherwise.
# If a plain download fails, it tries the GitHub CLI (`gh`) instead.
set -eu

repository=MaxDude132/destrier
# Where release files are; the tests point it at a local folder.
base=${DESTRIER_RELEASES_URL:-https://github.com/$repository/releases/download}
version=latest
directory=$HOME/.local/bin
verify=no

usage() {
    cat <<'TEXT'
Usage: install.sh [--version X.Y.Z | --nightly] [--dir folder] [--verify]

  --version X.Y.Z  install that release instead of the latest one
  --nightly        install the nightly build of main
  --dir folder     where to put dst (default: ~/.local/bin)
  --verify         also check GitHub's signed statement that the release
                   workflow built the archive (needs the GitHub CLI, gh)
TEXT
}

while [ $# -gt 0 ]; do
    case $1 in
        --version) version=${2:?--version needs a version, like 1.6.4}; version=${version#v}; shift 2 ;;
        --nightly) version=nightly; shift ;;
        --dir) directory=${2:?--dir needs a folder}; shift 2 ;;
        --verify) verify=yes; shift ;;
        -h | --help) usage; exit 0 ;;
        *) echo "install.sh: unknown option \`$1\`" >&2; usage >&2; exit 2 ;;
    esac
done

fail() {
    echo "install.sh: $*" >&2
    exit 1
}

case $(uname -s) in
    Linux) system=linux ;;
    Darwin) system=macos ;;
    *) fail "no prebuilt dst for $(uname -s); on Windows, use install.ps1 in PowerShell (see docs/installing.md)" ;;
esac
case $(uname -m) in
    x86_64 | amd64) machine=x86_64 ;;
    arm64 | aarch64) machine=arm64 ;;
    *) fail "no prebuilt dst for $(uname -m) processors; build from source (see the README)" ;;
esac
# A shell running under Rosetta on an Apple Silicon Mac reports x86_64.
if [ "$system" = macos ] && [ "$machine" = x86_64 ]; then
    if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = 1 ]; then
        machine=arm64
    else
        fail "no prebuilt dst for Intel Macs: releases are built for Apple Silicon Macs only; build from source (see the README)"
    fi
fi
platform=$system-$machine

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Downloads release files over plain HTTPS, or through the GitHub CLI.
download() { # tag, files...
    tag=$1
    shift
    for file in "$@"; do
        curl -fsSL -o "$work/$file" "$base/$tag/$file" ||
            return 1
    done
}
download_with_gh() { # tag, files...
    tag=$1
    shift
    command -v gh > /dev/null || return 1
    for file in "$@"; do
        gh release download "$tag" --repo "$repository" --pattern "$file" --dir "$work" --clobber ||
            return 1
    done
}

if [ "$version" = latest ]; then
    # The latest release's page address ends with its tag.
    tag=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/$repository/releases/latest" 2>/dev/null |
        sed -n 's|.*/releases/tag/||p')
    if [ -z "$tag" ] && command -v gh > /dev/null; then
        tag=$(gh release view --repo "$repository" --json tagName --jq .tagName 2>/dev/null || true)
    fi
    [ -n "$tag" ] || fail "cannot find a release of $repository: if none is tagged yet, install the nightly build with --nightly"
    version=${tag#v}
elif [ "$version" = nightly ]; then
    tag=nightly
else
    tag=v$version
fi

archive=dst-$version-$platform.tar.gz
echo "Downloading $archive"
download "$tag" "$archive" SHA256SUMS 2> /dev/null ||
    download_with_gh "$tag" "$archive" SHA256SUMS ||
    fail "cannot download $archive from release $tag of $repository"

expected=$(grep " $archive\$" "$work/SHA256SUMS" | cut -d ' ' -f 1)
[ -n "$expected" ] || fail "SHA256SUMS has no line for $archive"
if command -v sha256sum > /dev/null; then
    actual=$(sha256sum "$work/$archive" | cut -d ' ' -f 1)
else
    actual=$(shasum -a 256 "$work/$archive" | cut -d ' ' -f 1)
fi
[ "$actual" = "$expected" ] || fail "$archive does not match its SHA-256 sum; try again"
# The sums come from where the archive does; the signed statement does not.
if [ "$verify" = yes ]; then
    command -v gh > /dev/null || fail "--verify needs the GitHub CLI (https://cli.github.com)"
    gh attestation verify "$work/$archive" --repo "$repository" \
        --signer-workflow "$repository/.github/workflows/release.yml" > /dev/null ||
        fail "$archive has no signed statement that $repository's release workflow built it"
fi

tar -xzf "$work/$archive" -C "$work"
mkdir -p "$directory"
# Replacing the file, rather than writing into it, is safe while dst runs.
cp "$work/dst-$version-$platform/dst" "$directory/dst.new"
chmod +x "$directory/dst.new"
mv "$directory/dst.new" "$directory/dst"
# The screen readers' library, which windows load from dst's folder.
for library in "$work/dst-$version-$platform"/libdestrier_access.*; do
    [ -f "$library" ] || continue
    name=$(basename "$library")
    cp "$library" "$directory/$name.new"
    mv "$directory/$name.new" "$directory/$name"
done
echo "Installed $("$directory/dst" --version) in $directory"

case ":$PATH:" in
    *":$directory:"*) ;;
    *) echo "Add $directory to your PATH, for example: export PATH=\"$directory:\$PATH\"" ;;
esac
if ! command -v "${CC:-cc}" > /dev/null; then
    case $system in
        macos) echo "dst needs a C compiler to link programs: run \`xcode-select --install\`" ;;
        linux) echo "dst needs a C compiler to link programs: install gcc or clang (for example \`sudo apt install gcc\`)" ;;
    esac
fi
