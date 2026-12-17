#!/bin/sh
# One-script installer for flashbrowse.
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/nhrbuilds/flashbrowse/main/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/nhrbuilds/flashbrowse/main/install.sh | sh -s -- --version v0.1.0
#   curl -fsSL .../install.sh | INSTALL_DIR=/tmp/bin sh
#
# The downloaded archive is checked against the release's SHA256SUMS before
# anything is installed. A tag published before checksums existed carries no
# SHA256SUMS; installing one of those is refused unless
# FLASHBROWSE_SKIP_CHECKSUM=1 is set, which warns that it is unverified.
set -eu

REPO="nhrbuilds/flashbrowse"
# The Linux binaries link against the glibc of the release runner (Ubuntu
# 24.04). release.yml refuses to publish an asset that needs a newer floor than
# this value, and README.md states the same requirement.
MIN_GLIBC="2.39"
VERSION="${1:-}"
if [ "$VERSION" = "--version" ] || [ "$VERSION" = "-v" ]; then
  shift
  VERSION="${1:-}"
fi
INSTALL_DIR="${INSTALL_DIR:-$HOME/.local/bin}"

os="$(uname -s)"
arch="$(uname -m)"
case "$os-$arch" in
  Linux-x86_64) ASSET="flashbrowse-linux-x86_64" ;;
  Linux-aarch64|Linux-arm64) ASSET="flashbrowse-linux-aarch64" ;;
  Darwin-arm64) ASSET="flashbrowse-macos-aarch64" ;;
  Darwin-x86_64) ASSET="flashbrowse-macos-x86_64" ;;
  *) echo "Unsupported platform: $os/$arch - build from source: git clone https://github.com/$REPO && cargo build --release" >&2; exit 1 ;;
esac

# Resolve tag (latest by default via GitHub redirect).
if [ -z "$VERSION" ]; then
  VERSION="$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/$REPO/releases/latest" | sed 's/.*releases\/tag\///')"
fi
TAG="$VERSION"
# Normalise: releases use tags like v0.1.0.
case "$TAG" in v*) ;; *) TAG="v$TAG" ;; esac

# The prebuilt executable needs the glibc of the runner that built it, so the
# check happens before the 4 MB download rather than as a linker error on the
# first run. `sort -V` compares the two versions as numbers, not as text.
if [ "$os" = "Linux" ]; then
  libc="$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{ print $2 }')" || libc=""
  if [ -z "$libc" ]; then
    echo "-> Linux without a readable glibc version (musl, or no getconf): the prebuilt binary needs glibc $MIN_GLIBC or newer." >&2
    echo "   Build from source instead: git clone https://github.com/$REPO && cargo build --release" >&2
    exit 1
  fi
  if [ "$(printf '%s\n%s\n' "$MIN_GLIBC" "$libc" | sort -V | head -n 1)" != "$MIN_GLIBC" ]; then
    echo "-> $ASSET ($TAG) needs glibc $MIN_GLIBC or newer; this system has $libc." >&2
    echo "   Build from source instead: git clone https://github.com/$REPO && cargo build --release" >&2
    exit 1
  fi
fi

URL="https://github.com/$REPO/releases/download/$TAG/$ASSET.tar.gz"
SUMS_URL="https://github.com/$REPO/releases/download/$TAG/SHA256SUMS"
TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT

echo "-> Downloading $ASSET ($TAG) ..."
curl -fsSL "$URL" -o "$TMPDIR/$ASSET.tar.gz"

# The digest comes from the release itself, over the same TLS connection the
# archive came from, so it catches a truncated or corrupted download and a
# substituted asset. It is not a signature: a compromised release account
# could publish both files.
skip_check="${FLASHBROWSE_SKIP_CHECKSUM:-}"
if [ "$skip_check" = "1" ]; then
  echo "-> FLASHBROWSE_SKIP_CHECKSUM=1: installing $ASSET.tar.gz without verifying it" >&2
else
  if ! curl -fsSL "$SUMS_URL" -o "$TMPDIR/SHA256SUMS"; then
    echo "-> $TAG publishes no SHA256SUMS, so $ASSET.tar.gz cannot be verified." >&2
    echo "   Pin a release that publishes one, or set FLASHBROWSE_SKIP_CHECKSUM=1 to install it unverified." >&2
    exit 1
  fi
  expected="$(awk -v name="$ASSET.tar.gz" '{ name2 = $2; sub(/^\*/, "", name2); sub(/^\.\//, "", name2); if (name2 == name) { print $1; exit } }' "$TMPDIR/SHA256SUMS")"
  if [ -z "$expected" ]; then
    echo "-> SHA256SUMS for $TAG has no entry for $ASSET.tar.gz; refusing to install an archive it does not cover." >&2
    exit 1
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$TMPDIR/$ASSET.tar.gz" | awk '{ print $1 }')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$TMPDIR/$ASSET.tar.gz" | awk '{ print $1 }')"
  else
    echo "-> Neither sha256sum nor shasum is installed, so $ASSET.tar.gz cannot be verified." >&2
    exit 1
  fi
  if [ "$actual" != "$expected" ]; then
    echo "-> SHA-256 mismatch for $ASSET.tar.gz: expected $expected, got $actual." >&2
    echo "   Nothing was installed. Retry, or report the mismatch at https://github.com/$REPO/issues" >&2
    exit 1
  fi
  echo "-> Verified SHA-256 $expected"
fi

tar -xzf "$TMPDIR/$ASSET.tar.gz" -C "$TMPDIR"

mkdir -p "$INSTALL_DIR"
install -m 0755 "$TMPDIR/flashbrowse" "$INSTALL_DIR/flashbrowse"

# macOS: clear the quarantine flag on the binary we just installed. The
# attribute is only set when a file is downloaded through a browser; curl
# does not set it, but users who fetch the tarball by hand and then run this
# script would hit Gatekeeper without this.
if [ "$os" = "Darwin" ]; then
  xattr -dr com.apple.quarantine "$INSTALL_DIR/flashbrowse" 2>/dev/null || true
fi

echo "Installed: $INSTALL_DIR/flashbrowse ($TAG)"
echo "Add to PATH if needed:  export PATH=\"$INSTALL_DIR:\$PATH\""
echo "Then:"
echo "  flashbrowse setup            # downloads managed Chrome (~120MB, once)"
echo "  flashbrowse setup --chrome full   # the full build (~200MB, for cross-site iframes)"
echo "  flashbrowse open https://example.com"
echo "  flashbrowse mcp              # for Claude Code / Cursor / Codex"
