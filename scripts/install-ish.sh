#!/bin/sh
# Install forge on iSH (32-bit x86 Alpine Linux on iPad and iPhone).
#
#   curl -fsSL https://github.com/VictorXLR/forgecode/releases/latest/download/install-ish.sh | sh
#
# Downloads the static i686 musl build from the latest release of
# VictorXLR/forgecode, checks its SHA-256, makes sure it starts, and falls
# back to the i586 build (no SSE2) if the i686 one does not.
#
# Environment:
#   FORGE_VERSION      release tag to install (default: latest)
#   FORGE_TARGET       i686-unknown-linux-musl or i586-unknown-linux-musl
#   FORGE_INSTALL_DIR  where to put forge (default: /usr/local/bin)
#   FORGE_BASE_URL     download binaries from here instead of GitHub
set -eu

REPO="VictorXLR/forgecode"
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
    *)
        [ -n "${FORGE_TARGET:-}" ] ||
            fail "this installer is for 32-bit x86 (iSH); uname -m says $(uname -m)"
        ;;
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

# Downloads, verifies and smoke-tests one target. Leaves $TMP_DIR/forge on
# success.
try_target() {
    target="$1"
    name="forge-$target"
    say "Downloading $name ..."
    fetch "$BASE_URL/$name" "$TMP_DIR/$name" || return 1
    fetch "$BASE_URL/$name.sha256" "$TMP_DIR/$name.sha256" || return 1

    expected="$(cut -d ' ' -f 1 "$TMP_DIR/$name.sha256")"
    actual="$(sha256sum "$TMP_DIR/$name" | cut -d ' ' -f 1)"
    [ "$expected" = "$actual" ] || fail "checksum mismatch for $name"

    chmod +x "$TMP_DIR/$name"
    say "Checking that $name starts ..."
    if "$TMP_DIR/$name" --version >/dev/null 2>&1; then
        mv "$TMP_DIR/$name" "$TMP_DIR/forge"
        return 0
    fi
    say "$name did not start here."
    return 1
}

if [ -n "${FORGE_TARGET:-}" ]; then
    try_target "$FORGE_TARGET" || fail "forge-$FORGE_TARGET did not install"
elif ! try_target i686-unknown-linux-musl; then
    say "Trying the i586 build, which avoids SSE2 ..."
    try_target i586-unknown-linux-musl || fail "neither build starts on this system"
fi

mkdir -p "$INSTALL_DIR"
mv "$TMP_DIR/forge" "$INSTALL_DIR/forge"
say "Installed $("$INSTALL_DIR/forge" --version) to $INSTALL_DIR/forge"
say "Run: forge"
