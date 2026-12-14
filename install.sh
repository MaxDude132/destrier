#!/bin/sh
# Installs `mur`, the Murmur compiler, from the GitHub releases.
#
#     curl -fsSL https://raw.githubusercontent.com/MaxDude132/murmurlang/main/install.sh | sh
#     curl -fsSL .../install.sh | sh -s -- --nightly
#     sh install.sh --version 0.1.0 --dir /usr/local/bin
#
# It picks the archive for this system, checks it against the release's
# SHA256SUMS, and puts `mur` in ~/.local/bin unless --dir says otherwise.
# While the repository is private, it downloads through the GitHub CLI (`gh`,
# signed in with `gh auth login`).
set -eu

repository=MaxDude132/murmurlang
# Where release files are; the tests point it at a local folder.
base=${MURMUR_RELEASES_URL:-https://github.com/$repository/releases/download}
version=latest
directory=$HOME/.local/bin

usage() {
    cat <<'TEXT'
Usage: install.sh [--version X.Y.Z | --nightly] [--dir folder]

  --version X.Y.Z  install that release instead of the latest one
  --nightly        install the nightly build of main
  --dir folder     where to put mur (default: ~/.local/bin)
TEXT
}

while [ $# -gt 0 ]; do
    case $1 in
        --version) version=${2:?--version needs a version, like 0.1.0}; version=${version#v}; shift 2 ;;
        --nightly) version=nightly; shift ;;
        --dir) directory=${2:?--dir needs a folder}; shift 2 ;;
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
    *) fail "no prebuilt mur for $(uname -s); on Windows, run this inside WSL, or build from source (see the README)" ;;
esac
case $(uname -m) in
    x86_64 | amd64) machine=x86_64 ;;
    arm64 | aarch64) machine=arm64 ;;
    *) fail "no prebuilt mur for $(uname -m) processors; build from source (see the README)" ;;
esac
# A shell running under Rosetta on an Apple Silicon Mac reports x86_64.
if [ "$system" = macos ] && [ "$machine" = x86_64 ] &&
    [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = 1 ]; then
    machine=arm64
fi
platform=$system-$machine

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Downloads release files: plain HTTPS works once the repository is public;
# until then, the GitHub CLI does.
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
    [ -n "$tag" ] || fail "cannot find the latest release of $repository (while the repository is private, install the GitHub CLI and run \`gh auth login\` first)"
    version=${tag#v}
elif [ "$version" = nightly ]; then
    tag=nightly
else
    tag=v$version
fi

archive=mur-$version-$platform.tar.gz
echo "Downloading $archive"
download "$tag" "$archive" SHA256SUMS 2> /dev/null ||
    download_with_gh "$tag" "$archive" SHA256SUMS ||
    fail "cannot download $archive from release $tag of $repository (while the repository is private, install the GitHub CLI and run \`gh auth login\` first)"

expected=$(grep " $archive\$" "$work/SHA256SUMS" | cut -d ' ' -f 1)
[ -n "$expected" ] || fail "SHA256SUMS has no line for $archive"
if command -v sha256sum > /dev/null; then
    actual=$(sha256sum "$work/$archive" | cut -d ' ' -f 1)
else
    actual=$(shasum -a 256 "$work/$archive" | cut -d ' ' -f 1)
fi
[ "$actual" = "$expected" ] || fail "$archive does not match its SHA-256 sum; try again"

tar -xzf "$work/$archive" -C "$work"
mkdir -p "$directory"
# Replacing the file, rather than writing into it, is safe while mur runs.
cp "$work/mur-$version-$platform/mur" "$directory/mur.new"
chmod +x "$directory/mur.new"
mv "$directory/mur.new" "$directory/mur"
echo "Installed $("$directory/mur" --version) in $directory"

case ":$PATH:" in
    *":$directory:"*) ;;
    *) echo "Add $directory to your PATH, for example: export PATH=\"$directory:\$PATH\"" ;;
esac
if ! command -v "${CC:-cc}" > /dev/null; then
    case $system in
        macos) echo "mur needs a C compiler to link programs: run \`xcode-select --install\`" ;;
        linux) echo "mur needs a C compiler to link programs: install gcc or clang (for example \`sudo apt install gcc\`)" ;;
    esac
fi
