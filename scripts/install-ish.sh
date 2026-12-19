#!/bin/sh
# Install forge on iSH (32-bit x86 Alpine Linux on iPad and iPhone).
#
#   curl -fsSL https://github.com/VictorXLR/forgecode/releases/latest/download/install-ish.sh | sh
#
# Downloads the static i686 musl build from the latest release of
# VictorXLR/forgecode, checks its SHA-256, makes sure it starts and puts it
# in /usr/local/bin.
#
# Environment:
#   FORGE_VERSION      release tag to install (default: latest)
#   FORGE_INSTALL_DIR  where to put forge (default: /usr/local/bin)
#   FORGE_BASE_URL     download from here instead of GitHub releases
set -eu

REPO="VictorXLR/forgecode"
TARGET="i686-unknown-linux-musl"
NAME="forge-$TARGET"
INSTALL_DIR="${FORGE_INSTALL_DIR:-/usr/local/bin}"

if [ -n "${FORGE_BASE_URL:-}" ]; then
    BASE_URL="$FORGE_BASE_URL"
elif [ -n "${FORGE_VERSION:-}" ]; then
    BASE_URL="https://github.com/$REPO/releases/download/$FORGE_VERSION"
else
    BASE_URL="https://github.com/$REPO/releases/latest/download"
fi

say() { printf '%s\n' "$*"; }
fail() { say "error: $*" >&2; exit 1; }

case "$(uname -m)" in
    i386 | i486 | i586 | i686 | x86) ;;
    *) fail "this installer is for 32-bit x86 (iSH); uname -m says $(uname -m)" ;;
esac

if command -v curl >/dev/null 2>&1; then
    fetch() { curl -fsSL --retry 3 -o "$2" "$1"; }
elif command -v wget >/dev/null 2>&1; then
    fetch() { wget -q -O "$2" "$1"; }
else
    fail "need curl or wget (apk add curl)"
fi

command -v sha256sum >/dev/null 2>&1 || fail "need sha256sum"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

say "Downloading $NAME ..."
fetch "$BASE_URL/$NAME" "$TMP_DIR/$NAME" || fail "could not download $BASE_URL/$NAME"
fetch "$BASE_URL/$NAME.sha256" "$TMP_DIR/$NAME.sha256" ||
    fail "could not download $BASE_URL/$NAME.sha256"

expected="$(cut -d ' ' -f 1 "$TMP_DIR/$NAME.sha256")"
actual="$(sha256sum "$TMP_DIR/$NAME" | cut -d ' ' -f 1)"
[ "$expected" = "$actual" ] || fail "checksum mismatch for $NAME"

chmod +x "$TMP_DIR/$NAME"
"$TMP_DIR/$NAME" --version >/dev/null 2>&1 ||
    fail "$NAME downloaded but does not start on this system"

mkdir -p "$INSTALL_DIR"
mv "$TMP_DIR/$NAME" "$INSTALL_DIR/forge"
say "Installed $("$INSTALL_DIR/forge" --version) to $INSTALL_DIR/forge"
say "Run: forge"
