#!/bin/sh
# tail-logs installer for macOS and Linux.
#
#   curl -fsSL https://github.com/gwdhost/tail-logs/releases/latest/download/tail-logs-installer.sh | sh
#
# Environment:
#   TAIL_LOGS_INSTALL_DIR  Install directory (default: $HOME/.local/bin)
#   TAIL_LOGS_VERSION      Version to install, e.g. 1.4.0 (default: latest)
set -eu

REPO="gwdhost/tail-logs"
INSTALL_DIR="${TAIL_LOGS_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${TAIL_LOGS_VERSION:-latest}"

say() { printf '%s\n' "$*"; }
fail() { printf 'tail-logs installer: %s\n' "$*" >&2; exit 1; }

case "$(uname -s)" in
  Darwin) os="apple-darwin" ;;
  Linux) os="unknown-linux-musl" ;;
  *) fail "unsupported OS $(uname -s). On Windows use: irm https://github.com/$REPO/releases/latest/download/tail-logs-installer.ps1 | iex" ;;
esac

case "$(uname -m)" in
  x86_64 | amd64) arch="x86_64" ;;
  arm64 | aarch64) arch="aarch64" ;;
  *) fail "unsupported architecture $(uname -m)" ;;
esac

# Rosetta: prefer the native arm64 build on Apple Silicon.
if [ "$os" = "apple-darwin" ] && [ "$arch" = "x86_64" ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = "1" ]; then
  arch="aarch64"
fi

target="$arch-$os"
archive="tail-logs-$target.tar.gz"
if [ "$VERSION" = "latest" ]; then
  base="https://github.com/$REPO/releases/latest/download"
else
  base="https://github.com/$REPO/releases/download/v${VERSION#v}"
fi

download() {
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$1" -o "$2"
  elif command -v wget >/dev/null 2>&1; then
    wget -q "$1" -O "$2"
  else
    fail "curl or wget is required"
  fi
}

tmp="$(mktemp -d 2>/dev/null || mktemp -d -t tail-logs)"
trap 'rm -rf "$tmp"' EXIT INT TERM

say "Downloading tail-logs ($target)..."
download "$base/$archive" "$tmp/$archive" || fail "download failed: $base/$archive"

if download "$base/$archive.sha256" "$tmp/$archive.sha256" 2>/dev/null; then
  expected="$(cut -d ' ' -f 1 < "$tmp/$archive.sha256")"
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$tmp/$archive" | cut -d ' ' -f 1)"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$tmp/$archive" | cut -d ' ' -f 1)"
  else
    actual="$expected"
  fi
  [ "$actual" = "$expected" ] || fail "checksum mismatch for $archive"
fi

tar -xzf "$tmp/$archive" -C "$tmp"
[ -f "$tmp/tail-logs" ] || fail "archive did not contain the tail-logs binary"

mkdir -p "$INSTALL_DIR"
# Copy next to the destination, then rename, so a running tail-logs is replaced atomically.
cp "$tmp/tail-logs" "$INSTALL_DIR/.tail-logs.new"
chmod 755 "$INSTALL_DIR/.tail-logs.new"
mv -f "$INSTALL_DIR/.tail-logs.new" "$INSTALL_DIR/tail-logs"

say "Installed $("$INSTALL_DIR/tail-logs" --version 2>/dev/null || echo tail-logs) to $INSTALL_DIR/tail-logs"

case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *)
    say ""
    say "Add $INSTALL_DIR to your PATH, e.g.:"
    say "  echo 'export PATH=\"$INSTALL_DIR:\$PATH\"' >> ~/.zshrc   # or ~/.bashrc"
    ;;
esac
