#!/usr/bin/env bash
set -euo pipefail

CPU=""
RELEASE_ROOT=""
OUTPUT_DIR=""
FORCE=0
RUST_TARGET=""
LIPO_ARCH=""
ARCH_TAG=""
REPO_ROOT=""
STAGING_TEMP=""
MOUNT_DIR=""
MOUNTED=0

print_info() { printf '[INFO] %s\n' "$*"; }
print_success() { printf '[OK] %s\n' "$*"; }
print_warning() { printf '[WARN] %s\n' "$*"; }
fail() { printf '[ERROR] suonelo-dmg: %s\n' "$*" >&2; exit 1; }

print_usage() {
  cat <<EOF
Package, verify, privacy-scan, smoke-test, and checksum one macOS release (arm64 or x64).

Usage: ${0##*/} --cpu arm64|x64|amd64 [--release-root DIR] [--output-dir DIR] [--force]

Options:
  --cpu ARCH          Target CPU: arm64, x64, or amd64
  --release-root DIR  Base release folder (default: ./release)
  --output-dir DIR    Override destination directory for the DMG and TXT checksum (used in CI)
  --force             Overwrite existing release folder, DMG, and TXT checksum
  -h, --help          Show this help

Example:
  bash scripts/package-mac.sh --cpu arm64 --force
EOF
}

parse_arguments() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      -h|--help)
        print_usage
        exit 0
        ;;
      --cpu)
        [[ -z "$CPU" && $# -ge 2 ]] || { print_usage >&2; exit 2; }
        CPU="$2"
        shift 2
        ;;
      --release-root)
        [[ -z "$RELEASE_ROOT" && $# -ge 2 ]] || { print_usage >&2; exit 2; }
        RELEASE_ROOT="$2"
        shift 2
        ;;
      --output-dir)
        [[ -z "$OUTPUT_DIR" && $# -ge 2 ]] || { print_usage >&2; exit 2; }
        OUTPUT_DIR="$2"
        shift 2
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

  [[ -n "$CPU" ]] || { print_usage >&2; exit 2; }
  case "$CPU" in
    arm64)
      RUST_TARGET=aarch64-apple-darwin
      LIPO_ARCH=arm64
      ARCH_TAG=arm64
      ;;
    x64|amd64)
      RUST_TARGET=x86_64-apple-darwin
      LIPO_ARCH=x86_64
      ARCH_TAG=x64
      ;;
    *)
      print_usage >&2
      exit 2
      ;;
  esac
}

cleanup_mount() {
  if [[ $MOUNTED -eq 1 && -n "$MOUNT_DIR" ]]; then
    for _ in 1 2 3 4 5; do
      if hdiutil detach -quiet "$MOUNT_DIR" 2>/dev/null; then
        break
      fi
      sleep 1
    done
    hdiutil detach -quiet -force "$MOUNT_DIR" 2>/dev/null || true
  fi
  if [[ -n "$STAGING_TEMP" ]]; then rm -rf -- "$STAGING_TEMP"; fi
  if [[ -n "$MOUNT_DIR" ]]; then rm -rf -- "$MOUNT_DIR"; fi
}

copy_macos_licenses() {
  local dest="$1"
  mkdir -p "$dest"
  cp LICENSE "$dest/REPOSITORY-MIT-LICENSE.txt"
  cp docs/licenses/ASSET-NOTICES.md "$dest/ASSET-NOTICES.md"
  local file
  for file in docs/licenses/*.txt; do
    cp "$file" "$dest/"
  done
}

prepare_output_paths() {
  local release_dir="$1"
  local dmg="$2"
  local checksum="$3"
  local found=""
  local path
  for path in "$release_dir" "$dmg" "$checksum"; do
    if [[ -e "$path" ]]; then
      found="${found:+$found, }$path"
    fi
  done

  if [[ -n "$found" ]]; then
    if [[ $FORCE -eq 0 ]]; then
      fail "Release output already exists ($found). Pass --force to replace it."
    fi
    rm -rf -- "$release_dir" "$dmg" "$checksum"
  fi
  mkdir -p "$release_dir" "$(dirname -- "$dmg")"
}

verify_mounted_dmg() {
  local app="$1"
  local version="$2"
  local dmg="$3"

  hdiutil attach -quiet -readonly -nobrowse -mountpoint "$MOUNT_DIR" "$dmg"
  MOUNTED=1

  local mounted_app executable binary notice
  mounted_app="$MOUNT_DIR/suonelo.app"
  codesign --verify --deep --strict "$mounted_app"
  executable="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$mounted_app/Contents/Info.plist")"
  binary="$mounted_app/Contents/MacOS/$executable"
  test -x "$binary"
  cmp -s "$app/Contents/MacOS/$executable" "$binary"
  test "$(lipo -archs "$binary")" = "$LIPO_ARCH"
  [[ "$(file -b "$binary")" == "Mach-O 64-bit executable $LIPO_ARCH"* ]]
  test "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$mounted_app/Contents/Info.plist")" = "$version"
  test "$(readlink "$MOUNT_DIR/Applications")" = /Applications
  cmp -s "$STAGING_TEMP/CHANGELOG.md" "$MOUNT_DIR/CHANGELOG.md"

  for notice in "$STAGING_TEMP/Licenses/"*; do
    cmp -s "$notice" "$MOUNT_DIR/Licenses/${notice##*/}"
  done

  LOGNAME=ci python3 scripts/tests/scan-macos-release-privacy.py "$mounted_app"
  LOGNAME=ci python3 scripts/tests/scan-macos-release-privacy.py "$MOUNT_DIR/Licenses"

  if [[ "$ARCH_TAG" == x64 ]]; then
    if ! /usr/bin/arch -x86_64 /usr/bin/true 2>/dev/null; then
      sudo /usr/sbin/softwareupdate --install-rosetta --agree-to-license
    fi
  fi

  bash scripts/build-mac.sh --cpu "$ARCH_TAG" --smoke-mounted "$mounted_app"
}

run_macos_package() {
  REPO_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
  cd -- "$REPO_ROOT"

  local version artifact app release_root packages_dir release_dir dmg checksum temp_root signature
  version="$(node -p 'require("./package.json").version')"
  artifact="suonelo-$version-macOS-$ARCH_TAG"
  app="target/$RUST_TARGET/release/bundle/macos/suonelo.app"
  [[ -d "$app" ]] || fail "Missing app bundle at $app"

  release_root="${RELEASE_ROOT:-$REPO_ROOT/release}"
  packages_dir="${OUTPUT_DIR:-$release_root/packages/macOS}"
  release_dir="$release_root/$artifact"
  dmg="$packages_dir/$artifact.dmg"
  checksum="$packages_dir/$artifact.txt"

  prepare_output_paths "$release_dir" "$dmg" "$checksum"

  temp_root="${RUNNER_TEMP:-${TMPDIR:-/tmp}}"
  STAGING_TEMP="$(mktemp -d "$temp_root/dmg-source-$ARCH_TAG.XXXXXX")"
  MOUNT_DIR="$(mktemp -d "$temp_root/dmg-mount-$ARCH_TAG.XXXXXX")"
  trap cleanup_mount EXIT

  print_info "Staging unpacked macOS release in $release_dir..."
  ditto --norsrc --noextattr --noqtn "$app" "$release_dir/suonelo.app"
  cp docs/CHANGELOG.md "$release_dir/CHANGELOG.md"
  copy_macos_licenses "$release_dir/Licenses"

  ditto --norsrc --noextattr --noqtn "$release_dir/suonelo.app" "$STAGING_TEMP/suonelo.app"
  ln -s /Applications "$STAGING_TEMP/Applications"
  cp "$release_dir/CHANGELOG.md" "$STAGING_TEMP/CHANGELOG.md"
  cp -R "$release_dir/Licenses" "$STAGING_TEMP/Licenses"
  sync

  print_info "Creating unsigned APFS DMG $dmg..."
  hdiutil create -quiet -volname suonelo -fs APFS -srcfolder "$STAGING_TEMP" -format UDZO "$dmg"
  hdiutil verify -quiet "$dmg"

  if signature="$(LC_ALL=C codesign --display "$dmg" 2>&1)" ||
     [[ "$signature" != *'code object is not signed at all'* ]]; then
    fail 'Expected an unsigned DMG.'
  fi

  verify_mounted_dmg "$app" "$version" "$dmg"

  (
    cd -- "$packages_dir"
    shasum -a 256 "$artifact.dmg" > "$artifact.txt"
    shasum -a 256 -c "$artifact.txt"
  )

  print_success "Release folder: $release_dir"
  print_success "Verified DMG: $dmg"
  print_success "Checksum file: $checksum"
}

parse_arguments "$@"
run_macos_package
