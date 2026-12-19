#!/usr/bin/env bash
# Runs once when a Codespace or dev container is created (postCreateCommand).
# Builds forge from this checkout, so `forge` in the terminal is this fork's
# code rather than the npm release.
set -euo pipefail

sudo apt-get update
sudo apt-get install -y fzf fd-find unzip curl

# forge_repo's build script compiles protobufs, so it needs protoc.
# Same version as Cross.toml uses for the release builds.
PROTOC_VERSION=28.3
case "$(uname -m)" in
  x86_64) PROTOC_ARCH=x86_64 ;;
  aarch64 | arm64) PROTOC_ARCH=aarch_64 ;;
  *) echo "unsupported architecture: $(uname -m)" >&2; exit 1 ;;
esac
tmp="$(mktemp -d)"
curl -fsSL --retry 3 -o "$tmp/protoc.zip" \
  "https://github.com/protocolbuffers/protobuf/releases/download/v${PROTOC_VERSION}/protoc-${PROTOC_VERSION}-linux-${PROTOC_ARCH}.zip"
sudo unzip -o -q "$tmp/protoc.zip" -d /usr/local bin/protoc 'include/*'
sudo chmod 755 /usr/local/bin/protoc
rm -rf "$tmp"

rustup component add clippy rustfmt

# Release build without LTO: a few times faster to link than the shipped
# profile on a small Codespace, and still quick to run.
CARGO_PROFILE_RELEASE_LTO=false \
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
  cargo install --path crates/forge_main --locked
forge --version

cargo install cargo-insta cargo-nextest ast-grep
