#!/bin/sh
# Install a64-on-rv on a RISC-V 64 Linux machine, as a normal user (no root): the a64rv
# translator, an AArch64 root (Debian arm64 glibc and a few tools, unpacked from Debian's
# packages) and, if asked for, Claude Code and/or OpenAI's Codex CLI, downloaded from their
# official sources and checked against their published SHA-256 digests.
#
#   sh install.sh [--claude] [--codex] [--all] [options]
#
#   --claude              install Claude Code (linux-arm64 build, downloads.claude.ai)
#   --codex               install the Codex CLI (aarch64 musl build, github.com/openai/codex)
#   --all                 both
#   --claude-version V    stable (default), latest or a version number
#   --codex-version TAG   a release tag such as rust-v0.174.0 (default: the latest release)
#   --a64rv PATH          use this a64rv instead of downloading the released one
#   --a64rv-url URL       download a64rv from here (URL.sha256 must hold its digest)
#   --prefix DIR          where everything goes (default ~/.local/share/a64-on-rv)
#   --bindir DIR          where the claude/codex commands go (default ~/.local/bin)
#   --sysroot-only DIR    only fetch the AArch64 root into DIR (any machine; used by
#                         scripts/fetch-sysroot.sh), with --cache DIR, --packages "..." and
#                         --arch A (a Debian architecture, default arm64; DIST=... in the
#                         environment picks the release, default bookworm)
#
# Run it again to update: it fetches the current versions and replaces the installed ones.
# Claude Code's own updater is turned off in its launcher (claude.env): it would replace the
# AArch64 binary in a layout it does not know about.
#
# Claude Code and Codex are not part of a64-on-rv and are not redistributed by it: they are
# downloaded here, from Anthropic's and OpenAI's distribution, and are subject to their own
# licenses and terms.
set -eu

A64RV_URL=${A64RV_URL:-https://github.com/joakimeriksson/a64-on-rv/releases/latest/download/a64rv-riscv64}
CLAUDE_BASE=https://downloads.claude.ai/claude-code-releases
CODEX_REPO=openai/codex
DEBIAN_MIRROR=${MIRROR:-https://deb.debian.org/debian}
DEBIAN_DIST=${DIST:-bookworm}
# glibc for Claude Code, and command-line tools for programs that run AArch64 commands
# (Codex's sandbox can only run AArch64 programs where the kernel has no seccomp)
RUNTIME_PACKAGES="libc6 libgcc-s1 libstdc++6 coreutils libacl1 libattr1 libselinux1 libpcre2-8-0 libgmp10 bash libtinfo6 grep sed findutils diffutils"

PREFIX=${HOME}/.local/share/a64-on-rv
BINDIR=${HOME}/.local/bin
WANT_CLAUDE= WANT_CODEX= A64RV_LOCAL= CLAUDE_VERSION=stable CODEX_TAG=
SYSROOT_ONLY= CACHE= PACKAGES= DEB_ARCH=arm64

say() { printf '%s\n' "$*" >&2; }
die() { say "install.sh: $*"; exit 1; }
usage() { sed -n '2,/^set -eu/p' "$0" | sed -e '/^set -eu/d' -e 's/^# \{0,1\}//' >&2; exit 2; }

while [ $# -gt 0 ]; do
    case $1 in
    --claude) WANT_CLAUDE=1 ;;
    --codex) WANT_CODEX=1 ;;
    --all) WANT_CLAUDE=1 WANT_CODEX=1 ;;
    --claude-version) CLAUDE_VERSION=${2:?}; shift ;;
    --codex-version) CODEX_TAG=${2:?}; shift ;;
    --a64rv) A64RV_LOCAL=${2:?}; shift ;;
    --a64rv-url) A64RV_URL=${2:?}; shift ;;
    --prefix) PREFIX=${2:?}; shift ;;
    --bindir) BINDIR=${2:?}; shift ;;
    --sysroot-only) SYSROOT_ONLY=${2:?}; shift ;;
    --cache) CACHE=${2:?}; shift ;;
    --packages) PACKAGES=${2:?}; shift ;;
    --arch) DEB_ARCH=${2:?}; shift ;;
    -h | --help) usage ;;
    *) say "install.sh: unknown option $1"; usage ;;
    esac
    shift
done

# ---- tools ----

have() { command -v "$1" > /dev/null 2>&1; }
fetch() { # url file
    if have curl; then
        curl -fsSL --retry 3 -o "$2" "$1" || { rm -f "$2"; die "cannot download $1"; }
    elif have wget; then
        wget -q -O "$2" "$1" || { rm -f "$2"; die "cannot download $1"; }
    else
        die "neither curl nor wget is installed"
    fi
}
sha256() {
    if have sha256sum; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi
}
verify() { # file expected-sha256 what
    got=$(sha256 "$1")
    [ "$got" = "$2" ] || { rm -f "$1"; die "$3: SHA-256 mismatch (expected $2, got $got)"; }
}

# ---- the AArch64 root, from Debian's arm64 packages ----

# Absolute symbolic links in the root point into the host's /: make them relative.
relink() { # root
    find "$1" -type l | while read -r l; do
        t=$(readlink "$l")
        case $t in
        /*)
            d=${l#"$1"/}
            d=$(dirname "$d")
            up=
            while [ "$d" != . ] && [ "$d" != / ]; do up="../$up"; d=$(dirname "$d"); done
            ln -sfn "${up}${t#/}" "$l" ;;
        esac
    done
}

fetch_sysroot() { # root cache packages
    root=$1 cache=$2 pkgs=$3
    mkdir -p "$root" "$cache"
    # the package index, checked against the release file (signed by Debian: verified with
    # gpgv where the Debian archive keyring is installed)
    fetch "$DEBIAN_MIRROR/dists/$DEBIAN_DIST/InRelease" "$cache/InRelease"
    keyring=/usr/share/keyrings/debian-archive-keyring.gpg
    if have gpgv && [ -f "$keyring" ]; then
        # signed by several keys, some of which a stock keyring may not have: at least one
        # good signature from the keyring and no bad one
        status=$(gpgv --status-fd 1 --keyring "$keyring" "$cache/InRelease" 2> /dev/null || true)
        if ! printf '%s\n' "$status" | grep -q '^\[GNUPG:\] VALIDSIG' ||
            printf '%s\n' "$status" | grep -q '^\[GNUPG:\] BADSIG'; then
            die "the Debian release file's signature does not verify"
        fi
    else
        say "note: gpgv or the Debian archive keyring is missing: the release file's signature is not checked (HTTPS only)"
    fi
    want=$(awk '/^SHA256:/ { s = 1; next } /^[A-Za-z]/ { s = 0 } s && $3 == "main/binary-'"$DEB_ARCH"'/Packages.gz" { print $1 }' "$cache/InRelease")
    [ -n "$want" ] || die "main/binary-$DEB_ARCH/Packages.gz is not in the release file"
    if [ ! -f "$cache/Packages.gz" ] || [ "$(sha256 "$cache/Packages.gz")" != "$want" ]; then
        fetch "$DEBIAN_MIRROR/dists/$DEBIAN_DIST/main/binary-$DEB_ARCH/Packages.gz" "$cache/Packages.gz"
        verify "$cache/Packages.gz" "$want" "Packages.gz"
    fi
    gzip -dc "$cache/Packages.gz" > "$cache/Packages"
    for p in $pkgs; do
        line=$(awk -v p="$p" 'BEGIN { RS = ""; FS = "\n" }
            { name = ""; fn = ""; sum = ""
              for (i = 1; i <= NF; i++) {
                if ($i ~ /^Package: /) name = substr($i, 10)
                if ($i ~ /^Filename: /) fn = substr($i, 11)
                if ($i ~ /^SHA256: /) sum = substr($i, 9) }
              if (name == p) { print fn " " sum; exit } }' "$cache/Packages")
        [ -n "$line" ] || die "package $p not found"
        fn=${line% *} sum=${line#* }
        deb="$cache/$(basename "$fn")"
        if [ ! -f "$deb" ] || [ "$(sha256 "$deb")" != "$sum" ]; then
            say "fetching $fn"
            fetch "$DEBIAN_MIRROR/$fn" "$deb"
            verify "$deb" "$sum" "$fn"
        fi
        if have dpkg-deb; then
            dpkg-deb -x "$deb" "$root"
        else
            member=$(ar t "$deb" | grep '^data\.tar')
            case $member in
            *.xz) dec="xz -dc" ;;
            *.zst) dec="zstd -dc" ;;
            *.gz) dec="gzip -dc" ;;
            *) dec=cat ;;
            esac
            ar p "$deb" "$member" | $dec | tar -xf - -C "$root"
        fi
    done
    relink "$root"
}

if [ -n "$SYSROOT_ONLY" ]; then
    fetch_sysroot "$SYSROOT_ONLY" "${CACHE:-$SYSROOT_ONLY.cache}" "${PACKAGES:-$RUNTIME_PACKAGES}"
    say "$DEB_ARCH root ready: $SYSROOT_ONLY"
    exit 0
fi

# ---- install ----

[ "$(uname -s)" = Linux ] && [ "$(uname -m)" = riscv64 ] || die "this is for RISC-V 64 Linux (found $(uname -s) $(uname -m))"
mkdir -p "$PREFIX" "$BINDIR"
tmp=$(mktemp -d "$PREFIX/.install.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

# a64rv: replaced through a new name and a rename (a running copy keeps its file)
if [ -n "$A64RV_LOCAL" ]; then
    cp "$A64RV_LOCAL" "$tmp/a64rv"
else
    say "downloading a64rv from $A64RV_URL"
    fetch "$A64RV_URL" "$tmp/a64rv"
    fetch "$A64RV_URL.sha256" "$tmp/a64rv.sha256"
    verify "$tmp/a64rv" "$(cut -d' ' -f1 < "$tmp/a64rv.sha256")" "a64rv"
fi
chmod 755 "$tmp/a64rv"
"$tmp/a64rv" --help > /dev/null 2>&1 || [ $? = 2 ] || die "the a64rv binary does not run here"
mv "$tmp/a64rv" "$PREFIX/a64rv"
say "a64rv installed: $PREFIX/a64rv"

fetch_sysroot "$PREFIX/sysroot" "$tmp/debs" "$RUNTIME_PACKAGES"
say "AArch64 root ready: $PREFIX/sysroot"

launcher() { # name
    cp "$PREFIX/a64rv" "$tmp/$1"
    mv "$tmp/$1" "$PREFIX/$1"
    ln -sfn "$PREFIX/$1" "$BINDIR/$1"
}

if [ -n "$WANT_CLAUDE" ]; then
    # Anthropic's distribution: a version file, a manifest with each platform's SHA-256
    fetch "$CLAUDE_BASE/$CLAUDE_VERSION" "$tmp/version"
    version=$(tr -d ' \n\r' < "$tmp/version")
    case $version in [0-9]*.[0-9]*.[0-9]*) ;; *) die "no Claude Code version from $CLAUDE_BASE/$CLAUDE_VERSION" ;; esac
    fetch "$CLAUDE_BASE/$version/manifest.json" "$tmp/manifest.json"
    sum=$(tr -d ' \n\r\t' < "$tmp/manifest.json" | sed -n 's/.*"linux-arm64":{[^{}]*"checksum":"\([0-9a-f]\{64\}\)".*/\1/p')
    [ -n "$sum" ] || die "linux-arm64 is not in Claude Code $version's manifest"
    if [ -f "$PREFIX/claude.arm64" ] && [ "$(sha256 "$PREFIX/claude.arm64")" = "$sum" ]; then
        say "Claude Code $version is installed already"
    else
        say "downloading Claude Code $version (linux-arm64)"
        fetch "$CLAUDE_BASE/$version/linux-arm64/claude" "$tmp/claude.arm64"
        verify "$tmp/claude.arm64" "$sum" "Claude Code"
        chmod 755 "$tmp/claude.arm64"
        mv "$tmp/claude.arm64" "$PREFIX/claude.arm64"
    fi
    printf '# settings for Claude Code under a64rv (see install.sh)\nDISABLE_AUTOUPDATER=1\n' > "$PREFIX/claude.env"
    launcher claude
    say "Claude Code $version: $BINDIR/claude"
fi

if [ -n "$WANT_CODEX" ]; then
    asset=codex-aarch64-unknown-linux-musl.tar.gz
    if [ -n "$CODEX_TAG" ]; then api="https://api.github.com/repos/$CODEX_REPO/releases/tags/$CODEX_TAG"; else api="https://api.github.com/repos/$CODEX_REPO/releases/latest"; fi
    fetch "$api" "$tmp/release.json"
    # GitHub's release description, one "key":value per line (it comes pretty-printed or not)
    tr ',{}[]' '\n\n\n\n\n' < "$tmp/release.json" | sed 's/^[[:space:]]*"\([a-z_]*\)":[[:space:]]*/"\1":/' > "$tmp/release.txt"
    tag=$(sed -n 's/^"tag_name":"\([^"]*\)"$/\1/p' "$tmp/release.txt" | head -1)
    # the asset's digest follows its name
    sum=$(awk -v a="\"name\":\"$asset\"" '$0 == a { f = 1 } f && /^"digest":"sha256:/ { sub(/^"digest":"sha256:/, ""); sub(/".*/, ""); print; exit }' "$tmp/release.txt")
    [ -n "$tag" ] && [ -n "$sum" ] || die "no $asset with a SHA-256 digest in the Codex release"
    if [ -f "$PREFIX/codex.arm64" ] && [ "$(cat "$PREFIX/codex.sha256" 2> /dev/null)" = "$sum" ]; then
        say "Codex $tag is installed already"
    else
        say "downloading Codex $tag ($asset)"
        fetch "https://github.com/$CODEX_REPO/releases/download/$tag/$asset" "$tmp/$asset"
        verify "$tmp/$asset" "$sum" "Codex"
        mkdir -p "$tmp/unpack"
        tar -xzf "$tmp/$asset" -C "$tmp/unpack"
        bin=$(find "$tmp/unpack" -type f -name 'codex*' | head -1)
        [ -n "$bin" ] || die "no codex binary in $asset"
        chmod 755 "$bin"
        mv "$bin" "$PREFIX/codex.arm64"
        echo "$sum" > "$PREFIX/codex.sha256"
    fi
    launcher codex
    say "Codex $tag: $BINDIR/codex"
fi

case ":$PATH:" in *":$BINDIR:"*) ;; *) say "note: add $BINDIR to your PATH" ;; esac
say "done. Run install.sh again to update."
