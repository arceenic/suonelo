#!/usr/bin/env bash
set -euo pipefail

RELEASE_ROOT=""
CLEAN_NPM=0
SKIP_TESTS=0
FORCE=0
RUST_TARGET="x86_64-unknown-linux-gnu"
REPO_ROOT=""

print_info() { printf '[INFO] %s\n' "$*"; }
print_success() { printf '[OK] %s\n' "$*"; }
print_warning() { printf '[WARN] %s\n' "$*"; }
fail() { printf '[ERROR] suonelo-linux: %s\n' "$*" >&2; exit 1; }

print_usage() {
  cat <<EOF
Build, verify, and package the Linux x64 Suonelo release (.deb, .AppImage, Licenses, and TXT checksum).

Usage: ${0##*/} [--release-root DIR] [--clean-npm] [--skip-tests] [--force]

Options:
  --release-root DIR  Base release folder (default: ./release)
  --clean-npm         Force a fresh npm ci even when node_modules matches package-lock.json
  --skip-tests        Skip cargo test execution
  --force             Overwrite existing release folder, packages, and TXT checksum
  -h, --help          Show this help

Example:
  bash scripts/build-linux.sh --force
EOF
}

parse_arguments() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      -h|--help)
        print_usage
        exit 0
        ;;
      --release-root)
        [[ -z "$RELEASE_ROOT" && $# -ge 2 ]] || { print_usage >&2; exit 2; }
        RELEASE_ROOT="$2"
        shift 2
        ;;
      --clean-npm)
        CLEAN_NPM=1
        shift
        ;;
      --skip-tests)
        SKIP_TESTS=1
        shift
        ;;
      --force)
        FORCE=1
        shift
        ;;
      *)
        print_warning "Unknown argument: $1"
        print_usage >&2
        exit 2
        ;;
    esac
  done
}

verify_linux_host() {
  if [[ "$(uname -sm)" != 'Linux x86_64' ]]; then
    fail 'Run this build on x86-64 Linux.'
  fi
  local tool
  for tool in node npm cargo rustc python3 sha256sum flock; do
    command -v "$tool" >/dev/null || fail "Missing tool: $tool"
  done
}

configure_linux_environment() {
  export CARGO_TARGET_DIR="$REPO_ROOT/target"
  export NEXT_PUBLIC_SUONELO_PLATFORM=linux
  export NEXT_TELEMETRY_DISABLED=1

  local cargo_home rustup_home
  cargo_home="${CARGO_HOME:-$HOME/.cargo}"
  rustup_home="${RUSTUP_HOME:-$HOME/.rustup}"

  local -a remap_flags=(
    "--remap-path-prefix=$REPO_ROOT=/build/source"
    "--remap-path-prefix=$HOME=/build/home"
    "--remap-path-prefix=$cargo_home=/build/cargo"
    "--remap-path-prefix=$rustup_home=/build/rustup"
    "-C"
    "debuginfo=0"
  )
  local IFS=$'\x1f'
  export CARGO_ENCODED_RUSTFLAGS="${remap_flags[*]}"

  mkdir -p -- "$CARGO_TARGET_DIR"
  exec 9>"$CARGO_TARGET_DIR/build-linux.lock"
  flock 9
}

node_modules_is_current() {
  [[ -f package-lock.json && -f node_modules/.package-lock.json ]] || return 1
  [[ package-lock.json -ot node_modules/.package-lock.json ]] || return 1
  return 0
}

install_frontend_dependencies() {
  if [[ $CLEAN_NPM -eq 0 ]] && node_modules_is_current; then
    print_info 'node_modules matches package-lock.json; skipping npm ci (use --clean-npm to force).'
    return
  fi
  print_info 'Installing frontend dependencies via npm ci...'
  npm ci --no-audit
}

build_linux_bundles() {
  if [[ $SKIP_TESTS -eq 0 ]]; then
    print_info 'Running Linux release unit tests...'
    cargo test --release --locked --target "$RUST_TARGET" --manifest-path Cargo.toml
  fi
  print_info 'Building Linux release binary and .deb / .AppImage bundles...'
  npm run tauri -- build --target "$RUST_TARGET" --bundles deb,appimage \
    --config '{"bundle":{"useLocalToolsDir":true}}' -- --locked
}

copy_linux_licenses() {
  local dest="$1"
  mkdir -p -- "$dest"
  cp LICENSE "$dest/REPOSITORY-MIT-LICENSE.txt"
  cp docs/licenses/ASSET-NOTICES.md "$dest/ASSET-NOTICES.md"
  local file
  for file in docs/licenses/*.txt; do
    cp "$file" "$dest/"
  done
}

stage_and_package_linux_release() {
  local version artifact bundle_dir release_root release_dir packages_dir deb_pkg appimage_pkg checksum_txt
  version="$(node -p 'require("./tauri.conf.json").version')"
  artifact="suonelo-$version-linux-x64"
  bundle_dir="$CARGO_TARGET_DIR/$RUST_TARGET/release/bundle"
  release_root="${RELEASE_ROOT:-$REPO_ROOT/release}"
  release_dir="$release_root/$artifact"
  packages_dir="$release_root/packages/linux"
  deb_pkg="$packages_dir/$artifact.deb"
  appimage_pkg="$packages_dir/$artifact.AppImage"
  checksum_txt="$packages_dir/$artifact.txt"

  local found=""
  local path
  for path in "$release_dir" "$deb_pkg" "$appimage_pkg" "$checksum_txt"; do
    if [[ -e "$path" ]]; then
      found="${found:+$found, }$path"
    fi
  done

  if [[ -n "$found" ]]; then
    if [[ $FORCE -eq 0 ]]; then
      fail "Release output already exists ($found). Pass --force to replace it."
    fi
    rm -rf -- "$release_dir" "$deb_pkg" "$appimage_pkg" "$checksum_txt"
  fi

  mkdir -p -- "$release_dir" "$packages_dir"
  install -m 0644 "$bundle_dir/deb/suonelo_${version}_amd64.deb" "$release_dir/$artifact.deb"
  install -m 0755 "$bundle_dir/appimage/suonelo_${version}_amd64.AppImage" "$release_dir/$artifact.AppImage"
  cp docs/CHANGELOG.md "$release_dir/CHANGELOG.md"
  copy_linux_licenses "$release_dir/Licenses"

  print_info 'Verifying Debian package structure and runtime dependencies...'
  python3 scripts/tests/check-linux-package.py "$release_dir/$artifact.deb"

  install -m 0644 "$release_dir/$artifact.deb" "$deb_pkg"
  install -m 0755 "$release_dir/$artifact.AppImage" "$appimage_pkg"
  (
    cd -- "$packages_dir"
    sha256sum "$artifact.deb" "$artifact.AppImage" > "$artifact.txt"
    sha256sum -c "$artifact.txt"
  )

  print_success "Release folder: $release_dir"
  print_success "Packages: $deb_pkg, $appimage_pkg"
  print_success "Checksum file: $checksum_txt"
}

run_linux_build() {
  REPO_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
  cd -- "$REPO_ROOT"

  verify_linux_host
  configure_linux_environment
  install_frontend_dependencies
  build_linux_bundles
  stage_and_package_linux_release
}

parse_arguments "$@"
run_linux_build
