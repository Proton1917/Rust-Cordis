#!/usr/bin/env sh
# Rust-cordis Unix (macOS arm64 / Linux x86_64) one-line installer.
# Downloads the official release archive, verifies SHA-256, and installs into $CORDIS_INSTALL_DIR.

set -eu

REPO="${CORDIS_REPO:-Proton1917/Rust-Cordis}"
VERSION="${CORDIS_VERSION:-latest}"
INSTALL_DIR="${CORDIS_INSTALL_DIR:-$HOME/.cordis}"
BASE_URL="${CORDIS_BASE_URL:-}"
MODIFY_PATH=1

usage() {
  cat <<'EOF'
Usage: install.sh [--version <tag|latest>] [--dir <path>] [--base-url <url>] [--no-modify-path]
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      VERSION="$2"
      shift 2
      ;;
    --dir)
      INSTALL_DIR="$2"
      shift 2
      ;;
    --base-url)
      BASE_URL="$2"
      shift 2
      ;;
    --no-modify-path)
      MODIFY_PATH=0
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      printf 'Unknown argument: %s\n' "$1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  case "${os}:${arch}" in
    Darwin:arm64|Darwin:aarch64)
      printf 'aarch64-apple-darwin'
      ;;
    Linux:x86_64|Linux:amd64)
      printf 'x86_64-unknown-linux-gnu'
      ;;
    *)
      printf 'Unsupported platform: %s %s\n' "$os" "$arch" >&2
      exit 1
      ;;
  esac
}

download_file() {
  url="$1"
  dest="$2"
  case "$url" in
    file://*)
      cp "${url#file://}" "$dest"
      return 0
      ;;
  esac
  if command -v curl >/dev/null 2>&1; then
    curl --fail --location --silent --show-error --retry 2 "$url" -o "$dest"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$dest" "$url"
  else
    printf 'Neither curl nor wget is available.\n' >&2
    exit 1
  fi
}

resolve_latest_version() {
  api_url="https://api.github.com/repos/${REPO}/releases/latest"
  tmp_json="$1"
  download_file "$api_url" "$tmp_json"
  tag="$(sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$tmp_json" | head -n 1)"
  if [ -z "$tag" ]; then
    printf 'Failed to resolve latest release tag from %s\n' "$api_url" >&2
    exit 1
  fi
  printf '%s' "$tag"
}

verify_sha256() {
  archive="$1"
  checksum_file="$2"
  expected="$(awk '{print $1; exit}' "$checksum_file")"
  if [ -z "$expected" ]; then
    printf 'Empty checksum file: %s\n' "$checksum_file" >&2
    exit 1
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$archive" | awk '{print $1}')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$archive" | awk '{print $1}')"
  else
    printf 'Neither sha256sum nor shasum is available for checksum verification.\n' >&2
    exit 1
  fi
  if [ "$actual" != "$expected" ]; then
    printf 'SHA-256 mismatch for %s\n  expected: %s\n  actual:   %s\n' "$archive" "$expected" "$actual" >&2
    exit 1
  fi
}

TARGET="$(detect_target)"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

if [ "$VERSION" = "latest" ]; then
  if [ -n "$BASE_URL" ]; then
    printf 'Explicit --version is required when --base-url is set.\n' >&2
    exit 2
  fi
  VERSION="$(resolve_latest_version "$TMP_DIR/release.json")"
fi

PACKAGE_NAME="cordis-${VERSION}-${TARGET}"
ARCHIVE_NAME="${PACKAGE_NAME}.tar.gz"
if [ -n "$BASE_URL" ]; then
  DOWNLOAD_BASE="${BASE_URL%/}"
else
  DOWNLOAD_BASE="https://github.com/${REPO}/releases/download/${VERSION}"
fi

ARCHIVE_PATH="${TMP_DIR}/${ARCHIVE_NAME}"
CHECKSUM_PATH="${TMP_DIR}/${ARCHIVE_NAME}.sha256"

printf 'Downloading %s...\n' "${DOWNLOAD_BASE}/${ARCHIVE_NAME}"
download_file "${DOWNLOAD_BASE}/${ARCHIVE_NAME}" "$ARCHIVE_PATH"
download_file "${DOWNLOAD_BASE}/${ARCHIVE_NAME}.sha256" "$CHECKSUM_PATH"
verify_sha256 "$ARCHIVE_PATH" "$CHECKSUM_PATH"
printf 'Verified SHA-256 checksum for %s\n' "$ARCHIVE_NAME"

EXTRACT_DIR="${TMP_DIR}/extract"
mkdir -p "$EXTRACT_DIR"
tar -xzf "$ARCHIVE_PATH" -C "$EXTRACT_DIR"
SRC_DIR="${EXTRACT_DIR}/${PACKAGE_NAME}"
if [ ! -d "$SRC_DIR/bin" ]; then
  printf 'Archive layout invalid: missing %s/bin\n' "$PACKAGE_NAME" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR/bin" "$INSTALL_DIR/plugins"
cp -R "$SRC_DIR/bin/." "$INSTALL_DIR/bin/"
if [ -d "$SRC_DIR/plugins" ]; then
  cp -R "$SRC_DIR/plugins/." "$INSTALL_DIR/plugins/"
fi
for meta in LICENSE README.md; do
  if [ -f "$SRC_DIR/$meta" ]; then
    cp "$SRC_DIR/$meta" "$INSTALL_DIR/$meta"
  fi
done
if [ -f "$SRC_DIR/cordis.toml" ]; then
  if [ -e "$INSTALL_DIR/cordis.toml" ]; then
    printf 'Preserving existing %s/cordis.toml\n' "$INSTALL_DIR"
  else
    cp "$SRC_DIR/cordis.toml" "$INSTALL_DIR/cordis.toml"
  fi
fi
chmod +x "$INSTALL_DIR/bin/cordis" "$INSTALL_DIR/bin/cordis-host" "$INSTALL_DIR/bin/cordis-dev"
if [ -f "$INSTALL_DIR/plugins/window/cordis-window" ]; then
  chmod +x "$INSTALL_DIR/plugins/window/cordis-window"
fi

if [ "$MODIFY_PATH" -eq 1 ]; then
  PATH_LINE="export PATH=\"${INSTALL_DIR}/bin:\$PATH\""
  for rc in "$HOME/.zshrc" "$HOME/.bashrc" "$HOME/.profile"; do
    if [ -f "$rc" ]; then
      if ! grep -Fq "${INSTALL_DIR}/bin" "$rc"; then
        printf '\n# Rust-cordis\n%s\n' "$PATH_LINE" >> "$rc"
        printf 'Added %s/bin to %s\n' "$INSTALL_DIR" "$rc"
      fi
      break
    fi
  done
fi

printf 'Installed Rust-cordis %s (%s) to %s\n' "$VERSION" "$TARGET" "$INSTALL_DIR"
"$INSTALL_DIR/bin/cordis" version
"$INSTALL_DIR/bin/cordis-dev" version
printf 'Ensure %s/bin is in your PATH.\n' "$INSTALL_DIR"
