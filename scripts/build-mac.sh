#!/usr/bin/env bash
set -euo pipefail

MODE=""
CPU_OVERRIDE=""
SMOKE_BUNDLE=""
RELEASE_ROOT=""
OUTPUT_DIR=""
FORCE=0
SKIP_FRONTEND_SETUP=0
CLEAN_NPM=0
RELEASE_TESTS=0
SKIP_TESTS=0
SKIP_SMOKE=0
REMAP_PATHS=1

HOST_ARCH=""
HOST_TARGET=""
HOST_NODE_ARCH=""
ARCH=""
ARCH_TAG=""
TARGET=""
CALLER_PWD=""
REPO_ROOT=""

ARTIFACT_NAME=""
RESOLVED_RELEASE_ROOT=""
RESOLVED_PACKAGES_DIR=""
RESOLVED_RELEASE_DIR=""
RESOLVED_DMG=""
RESOLVED_CHECKSUM=""

SMOKE_TEMP=""
SMOKE_PROFILE_DIR=""
ACTOOL_TEMP=""
STAGING_TEMP=""
MOUNT_DIR=""
MOUNTED=0

detach_mounted_dmg() {
  if [[ $MOUNTED -eq 1 && -n "$MOUNT_DIR" ]]; then
    local attempt
    for attempt in 1 2 3 4 5; do
      if hdiutil detach -quiet "$MOUNT_DIR" 2>/dev/null; then
        break
      fi
      sleep 1
    done
    hdiutil detach -quiet -force "$MOUNT_DIR" 2>/dev/null || true
    MOUNTED=0
  fi
}

cleanup_all() {
  detach_mounted_dmg
  if [[ -n "$SMOKE_TEMP" ]]; then rm -rf -- "$SMOKE_TEMP"; SMOKE_TEMP=""; fi
  if [[ -n "$SMOKE_PROFILE_DIR" ]]; then rm -rf -- "$SMOKE_PROFILE_DIR"; SMOKE_PROFILE_DIR=""; fi
  if [[ -n "$ACTOOL_TEMP" ]]; then rm -rf -- "$ACTOOL_TEMP"; ACTOOL_TEMP=""; fi
  if [[ -n "$STAGING_TEMP" ]]; then rm -rf -- "$STAGING_TEMP"; STAGING_TEMP=""; fi
  if [[ -n "$MOUNT_DIR" ]]; then rm -rf -- "$MOUNT_DIR"; MOUNT_DIR=""; fi
}
trap cleanup_all EXIT

print_info() { printf '[INFO] %s\n' "$*"; }
print_success() { printf '[OK] %s\n' "$*"; }
print_warning() { printf '[WARN] %s\n' "$*"; }
fail() { printf '[ERROR] suonelo: %s\n' "$*" >&2; exit 1; }

needs_app_bundle() { [[ "$MODE" == --release || "$MODE" == --app ]]; }
needs_package() { [[ "$MODE" == --release || "$MODE" == --package-only ]]; }

print_usage() {
  cat <<EOF
Build, compile, verify, sign, and package a macOS Suonelo release (.app bundle, .dmg, and SHA-256 .txt).

Usage: ${0##*/} [mode] [options]

Modes (mutually exclusive; default: --release):
  --release              Build, verify/sign suonelo.app, stage ./release/suonelo-X.Y.Z-macOS-ARCH/,
                         and package verified .dmg + .txt checksum in ./release/packages/macOS/ (default)
  --app                  Build, compile adaptive Assets.car (when Xcode is installed), verify, and ad-hoc sign suonelo.app only
  --package-only         Stage, package, verify, privacy-scan, smoke-test, and checksum an existing suonelo.app
  --check                Run frontend/typecheck/tests without creating .app bundle or .dmg
  --smoke-mounted APP    Verify and offline smoke-test a mounted .app bundle

Options:
  --cpu ARCH             Target CPU architecture: arm64, x64, or amd64 (default: host CPU)
  --release-root DIR     Base release folder (default: ./release)
  --output-dir DIR       Override destination directory for the DMG and TXT checksum (default: <release-root>/packages/macOS)
  --force                Overwrite existing release folder, DMG, and TXT checksum
  --skip-frontend-setup  Reuse prebuilt src/frontend/out/index.html (used in CI)
  --clean-npm            Force a fresh npm ci even when node_modules matches package-lock.json
  --release-tests        Run Rust tests in release mode
  --skip-tests           Skip cargo test execution
  --skip-smoke           Skip offline GUI launch smoke test during DMG verification
  --no-remap             Disable compiler privacy path remapping
  -h, --help             Show this help

Examples:
  bash scripts/build-mac.sh
  bash scripts/build-mac.sh --cpu arm64 --force
  bash scripts/build-mac.sh --cpu x64 --skip-tests --force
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
        [[ -z "$CPU_OVERRIDE" && $# -ge 2 && -n "$2" ]] || { print_usage >&2; exit 2; }
        CPU_OVERRIDE="$2"
        shift 2
        ;;
      --cpu=*)
        [[ -z "$CPU_OVERRIDE" && -n "${1#--cpu=}" ]] || { print_usage >&2; exit 2; }
        CPU_OVERRIDE="${1#--cpu=}"
        shift
        ;;
      --release-root)
        [[ -z "$RELEASE_ROOT" && $# -ge 2 && -n "$2" ]] || { print_usage >&2; exit 2; }
        RELEASE_ROOT="$2"
        shift 2
        ;;
      --release-root=*)
        [[ -z "$RELEASE_ROOT" && -n "${1#--release-root=}" ]] || { print_usage >&2; exit 2; }
        RELEASE_ROOT="${1#--release-root=}"
        shift
        ;;
      --output-dir)
        [[ -z "$OUTPUT_DIR" && $# -ge 2 && -n "$2" ]] || { print_usage >&2; exit 2; }
        OUTPUT_DIR="$2"
        shift 2
        ;;
      --output-dir=*)
        [[ -z "$OUTPUT_DIR" && -n "${1#--output-dir=}" ]] || { print_usage >&2; exit 2; }
        OUTPUT_DIR="${1#--output-dir=}"
        shift
        ;;
      --release|--check|--app|--package-only)
        [[ -z "$MODE" ]] || { print_usage >&2; exit 2; }
        MODE="$1"
        shift
        ;;
      --smoke-mounted)
        [[ -z "$MODE" && $# -ge 2 && -n "$2" ]] || { print_usage >&2; exit 2; }
        MODE=--smoke-mounted
        SMOKE_BUNDLE="$2"
        shift 2
        ;;
      --smoke-mounted=*)
        [[ -z "$MODE" && -n "${1#--smoke-mounted=}" ]] || { print_usage >&2; exit 2; }
        MODE=--smoke-mounted
        SMOKE_BUNDLE="${1#--smoke-mounted=}"
        shift
        ;;
      --force)
        FORCE=1
        shift
        ;;
      --skip-frontend-setup)
        SKIP_FRONTEND_SETUP=1
        shift
        ;;
      --clean-npm)
        CLEAN_NPM=1
        shift
        ;;
      --release-tests)
        [[ $SKIP_TESTS -eq 0 ]] || { print_usage >&2; exit 2; }
        RELEASE_TESTS=1
        shift
        ;;
      --skip-tests)
        [[ $RELEASE_TESTS -eq 0 ]] || { print_usage >&2; exit 2; }
        SKIP_TESTS=1
        shift
        ;;
      --skip-smoke)
        SKIP_SMOKE=1
        shift
        ;;
      --no-remap)
        REMAP_PATHS=0
        shift
        ;;
      *)
        print_warning "Unknown argument: $1"
        print_usage >&2
        exit 2
        ;;
    esac
  done
  MODE="${MODE:---release}"
}

resolve_caller_path() {
  local raw="$1"
  if [[ "$raw" == /* ]]; then
    printf '%s\n' "$raw"
  else
    printf '%s/%s\n' "$CALLER_PWD" "$raw"
  fi
}

resolve_host_and_target() {
  [[ "$(uname -s)" == Darwin ]] || fail 'Run in a native macOS shell.'
  [[ "$(sysctl -in sysctl.proc_translated 2>/dev/null || true)" != 1 ]] ||
    fail 'Open a native terminal session outside Rosetta.'

  HOST_ARCH="$(uname -m)"
  case "$HOST_ARCH" in
    arm64) HOST_TARGET=aarch64-apple-darwin; HOST_NODE_ARCH=arm64 ;;
    x86_64) HOST_TARGET=x86_64-apple-darwin; HOST_NODE_ARCH=x64 ;;
    *) fail "Unsupported macOS host architecture: $HOST_ARCH" ;;
  esac

  if [[ -n "$CPU_OVERRIDE" ]]; then
    case "$CPU_OVERRIDE" in
      x64|amd64) ARCH=x86_64 ;;
      arm64) ARCH=arm64 ;;
      *) print_usage >&2; exit 2 ;;
    esac
  else
    ARCH="$HOST_ARCH"
  fi

  case "$ARCH" in
    arm64) TARGET=aarch64-apple-darwin; ARCH_TAG=arm64 ;;
    x86_64) TARGET=x86_64-apple-darwin; ARCH_TAG=x64 ;;
  esac
}

run_smoke_mounted() {
  local bundle="$1"
  if [[ "$ARCH" == arm64 && "$HOST_ARCH" != arm64 ]]; then
    fail "Cannot run an arm64 app smoke check on an $HOST_ARCH host."
  fi

  local plist binary libraries suffix profile profile_dir smoke app_pid
  plist="$bundle/Contents/Info.plist"
  [[ -f "$plist" ]] || fail "Missing bundle Info.plist at $plist"
  binary="$bundle/Contents/MacOS/$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$plist")"

  test -x "$binary"
  codesign --verify --deep --strict "$bundle"
  test "$(lipo -archs "$binary")" = "$ARCH"

  libraries="$(otool -L "$binary")"
  printf '%s\n' "$libraries"
  awk 'NR > 1 && $1 !~ /^\/(usr\/lib|System\/Library)\// { print > "/dev/stderr"; bad=1 } END { exit bad }' <<< "$libraries"

  if [[ -n "${GITHUB_RUN_ID:-}" ]]; then
    suffix="${GITHUB_RUN_ID}-${GITHUB_RUN_ATTEMPT:-1}"
  else
    suffix="local-$$-$(date +%s)"
  fi
  profile="ci-${suffix}-${ARCH//_/-}"
  profile_dir="$HOME/Library/Application Support/com.suonelo.desktop/qa/$profile"
  test ! -e "$profile_dir"
  SMOKE_PROFILE_DIR="$profile_dir"

  SMOKE_TEMP="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/dmg-smoke.XXXXXX")"
  smoke="$SMOKE_TEMP"
  cat > "$smoke/check-window.swift" <<'SWIFT'
import CoreGraphics
import Foundation
import Darwin

let pid = Int(CommandLine.arguments[1])!
for _ in 0..<30 {
    if kill(pid_t(pid), 0) != 0 { exit(1) }
    let windows = CGWindowListCopyWindowInfo(.optionAll, kCGNullWindowID) as? [[String: Any]] ?? []
    if windows.contains(where: { window in
        guard window[kCGWindowOwnerPID as String] as? Int == pid,
              window[kCGWindowLayer as String] as? Int == 0,
              let bounds = window[kCGWindowBounds as String] as? [String: Double] else {
            return false
        }
        return (bounds["Width"] ?? 0) >= 320 && (bounds["Height"] ?? 0) >= 520
    }) { exit(0) }
    Thread.sleep(forTimeInterval: 1)
}
exit(1)
SWIFT
  xcrun swiftc "$smoke/check-window.swift" -o "$smoke/check-window"

  (
    PATH=/usr/bin:/bin:/usr/sbin:/sbin /usr/bin/sandbox-exec \
      -p '(version 1) (allow default) (deny network* (remote ip "*:*"))' \
      /usr/bin/arch "-$ARCH" "$binary" "--qa-profile=$profile" > "$smoke/app.log" 2>&1 &
    app_pid=$!
    trap 'kill "$app_pid" 2>/dev/null || true; wait "$app_pid" 2>/dev/null || true' EXIT
    if ! "$smoke/check-window" "$app_pid" ||
       ! test -d "$profile_dir/data" || ! test -d "$profile_dir/data/webview" || ! kill -0 "$app_pid"; then
      cat "$smoke/app.log" >&2
      fail 'The mounted app did not open a window and initialize the isolated profile offline.'
    fi
  )

  rm -rf -- "$SMOKE_TEMP"
  SMOKE_TEMP=""
  rm -rf -- "$SMOKE_PROFILE_DIR"
  SMOKE_PROFILE_DIR=""
  print_success "Mounted app smoke verification passed for $ARCH."
}

verify_toolchain_and_versions() {
  local required_tools tool sdk
  if [[ "$MODE" == --package-only ]]; then
    required_tools=(node file lipo codesign shasum ditto hdiutil python3)
    if [[ $SKIP_SMOKE -eq 0 ]]; then
      required_tools+=(xcrun otool)
    fi
    for tool in "${required_tools[@]}"; do
      command -v "$tool" >/dev/null || fail "Missing tool: $tool"
    done
    return 0
  fi

  required_tools=(rustc cargo rustup xcode-select xcrun file lipo otool codesign shasum)
  if [[ $SKIP_FRONTEND_SETUP -eq 0 ]] || needs_app_bundle; then
    required_tools=(node npm "${required_tools[@]}")
  fi
  if needs_package; then
    required_tools+=(ditto hdiutil python3)
  fi
  for tool in "${required_tools[@]}"; do
    command -v "$tool" >/dev/null || fail "Missing tool: $tool"
  done

  xcode-select -p >/dev/null
  sdk="$(xcrun --sdk macosx --show-sdk-path)"
  [[ -d "$sdk" ]] || fail 'The selected Xcode tools have no macOS SDK.'
  xcrun --sdk macosx --find clang >/dev/null

  [[ "$(rustc -vV | awk '/^host: /{print $2}')" == "$HOST_TARGET" ]] ||
    fail "Rust must run with host $HOST_TARGET."
  rustup target list --installed | grep -Fx "$TARGET" >/dev/null ||
    fail "Install $TARGET with: rustup target add $TARGET"

  if [[ $SKIP_FRONTEND_SETUP -eq 0 ]]; then
    node - "$HOST_NODE_ARCH" <<'NODE'
const fs = require("node:fs");
const expectedArch = process.argv[2];
const app = require("./package.json");
const lock = require("./package-lock.json");
const cargoVersion = file => fs.readFileSync(file, "utf8")
  .match(/name = "suonelo"\r?\nversion = "([^"]+)"/)?.[1];
const tauri = require("./tauri.conf.json");
const versions = [lock.version, lock.packages[""].version, cargoVersion("Cargo.toml"),
  cargoVersion("Cargo.lock"), tauri.version];
const [major, minor] = process.versions.node.split(".").map(Number);
if (process.platform !== "darwin" || process.arch !== expectedArch || major < 20 || (major === 20 && minor < 9)) {
  throw Error("Use native " + expectedArch + " Node satisfying " + app.engines.node);
}
if (!/^\d+\.\d+\.\d+$/.test(app.version)) {
  throw Error("Invalid application version in package.json: " + app.version);
}
if (versions.some(version => version !== app.version)) {
  throw Error("Synchronize the application version across manifests and lockfiles.");
}
console.log("suonelo " + app.version + " using Node " + process.version);
NODE
  fi
}

configure_build_environment() {
  export CARGO_TARGET_DIR="$REPO_ROOT/target"
  export MACOSX_DEPLOYMENT_TARGET=13.0
  export NEXT_PUBLIC_SUONELO_PLATFORM=darwin
  export NEXT_TELEMETRY_DISABLED=1

  if [[ $REMAP_PATHS -eq 0 || "$MODE" == --package-only ]]; then
    return
  fi

  local sysroot resolved_root cargo_home rustup_home
  sysroot="$(rustc --print sysroot)"
  resolved_root="$(pwd -P)"
  cargo_home="${CARGO_HOME:-$HOME/.cargo}"
  rustup_home="${RUSTUP_HOME:-$HOME/.rustup}"

  local -a remap_flags=(
    "--remap-path-prefix=$HOME=/build/home"
    "--remap-path-prefix=$sysroot=/build/rust"
    "--remap-path-prefix=$REPO_ROOT=/build/suonelo"
    "--remap-path-prefix=$resolved_root=/build/suonelo"
    "--remap-path-prefix=$cargo_home=/build/cargo"
    "--remap-path-prefix=$rustup_home=/build/rustup"
  )
  local IFS=$'\x1f'
  export CARGO_ENCODED_RUSTFLAGS="${remap_flags[*]}"
  export CFLAGS="-ffile-prefix-map=$HOME=/build/home -ffile-prefix-map=$resolved_root=/build/suonelo"
  export CXXFLAGS="$CFLAGS"
}

verify_macos_overlay() {
  needs_app_bundle || return 0
  [[ -f tauri.macos.conf.json ]] || fail 'The macOS Tauri overlay is missing.'
  node - <<'NODE'
const fs = require("node:fs");
const config = require("./tauri.macos.conf.json");
const icons = config.bundle?.icon || [];
if (config.bundle?.active !== true || config.bundle?.macOS?.minimumSystemVersion !== "13.0" ||
    !icons.some(icon => icon.endsWith(".icns") && fs.existsSync(icon))) {
  throw Error("The macOS overlay must enable bundling, set macOS 13.0 and include a generated ICNS.");
}
NODE
}

read_app_version() {
  local version
  version="$(node -p 'require("./package.json").version')"
  [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "Invalid application version: $version"
  printf '%s\n' "$version"
}

resolve_release_paths() {
  local version="$1"
  ARTIFACT_NAME="suonelo-$version-macOS-$ARCH_TAG"
  RESOLVED_RELEASE_ROOT="${RELEASE_ROOT:-$REPO_ROOT/release}"
  RESOLVED_PACKAGES_DIR="${OUTPUT_DIR:-$RESOLVED_RELEASE_ROOT/packages/macOS}"
  RESOLVED_RELEASE_DIR="$RESOLVED_RELEASE_ROOT/$ARTIFACT_NAME"
  RESOLVED_DMG="$RESOLVED_PACKAGES_DIR/$ARTIFACT_NAME.dmg"
  RESOLVED_CHECKSUM="$RESOLVED_PACKAGES_DIR/$ARTIFACT_NAME.txt"
}

find_existing_release_outputs() {
  local found="" path
  for path in "$RESOLVED_RELEASE_DIR" "$RESOLVED_DMG" "$RESOLVED_CHECKSUM"; do
    if [[ -e "$path" ]]; then
      found="${found:+$found, }$path"
    fi
  done
  printf '%s' "$found"
}

check_existing_release_outputs_early() {
  needs_package || return 0
  local version found
  version="$(read_app_version)"
  resolve_release_paths "$version"
  found="$(find_existing_release_outputs)"
  if [[ -n "$found" && $FORCE -eq 0 ]]; then
    fail "Release output already exists ($found). Pass --force to replace it."
  fi
}

node_modules_is_current() {
  [[ -f package-lock.json && -f node_modules/.package-lock.json ]] || return 1
  [[ ! package-lock.json -nt node_modules/.package-lock.json ]] || return 1
  [[ -x node_modules/.bin/next && -x node_modules/.bin/tsc && -x node_modules/.bin/tauri ]] || return 1
  return 0
}

install_frontend_dependencies() {
  if [[ $CLEAN_NPM -eq 0 ]] && node_modules_is_current; then
    print_info 'node_modules matches package-lock.json; skipping npm ci (use --clean-npm to force).'
    return
  fi
  print_info 'Installing frontend dependencies via npm ci --include=optional...'
  npm ci --include=optional --no-audit
}

build_frontend_and_bundle() {
  if [[ $SKIP_FRONTEND_SETUP -eq 1 ]]; then
    [[ -f src/frontend/out/index.html ]] || fail 'Prebuilt frontend export is missing at src/frontend/out/index.html.'
    if needs_app_bundle; then
      npm run tauri -- build --target "$TARGET" --bundles app --no-sign --config '{"build":{"beforeBuildCommand":null}}' -- --locked
    fi
    return
  fi

  install_frontend_dependencies
  npm run typecheck
  if needs_app_bundle; then
    npm run tauri -- build --target "$TARGET" --bundles app --no-sign -- --locked
  else
    npm run build -- --webpack
  fi
}

run_rust_tests() {
  [[ $SKIP_TESTS -eq 0 ]] || return 0
  local -a cmd=(cargo test --locked --target "$TARGET" --manifest-path Cargo.toml)
  if [[ $RELEASE_TESTS -eq 1 ]]; then
    cmd=(cargo test --release --locked --target "$TARGET" --manifest-path Cargo.toml)
  fi
  if [[ "$ARCH" != "$HOST_ARCH" ]]; then
    print_info "Cross-compiling $TARGET on $HOST_ARCH; compiling tests without executing."
    cmd+=(--no-run)
  fi
  "${cmd[@]}"
}

compile_macos_adaptive_icon() {
  local bundle="$1"
  local plist="$bundle/Contents/Info.plist"
  local resources="$bundle/Contents/Resources"

  if ! xcrun --find actool >/dev/null 2>&1; then
    print_warning 'Xcode actool is unavailable; keeping legacy icon.icns fallback.'
    return 0
  fi

  local work compiled
  ACTOOL_TEMP="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/actool-icon.XXXXXX")"
  work="$ACTOOL_TEMP"
  compiled=0

  if [[ -d src/icons/AppIcon.icon ]]; then
    if xcrun actool src/icons/AppIcon.icon \
      --compile "$work" \
      --platform macosx \
      --target-device mac \
      --minimum-deployment-target 26.0 \
      --app-icon AppIcon \
      --include-all-app-icons \
      --enable-on-demand-resources NO \
      --development-region en \
      --output-partial-info-plist "$work/partial.plist" >/dev/null 2>&1 &&
      [[ -f "$work/Assets.car" ]]; then
      compiled=1
      print_info 'Compiled native macOS Liquid Glass Light/Dark/Tinted Assets.car from AppIcon.icon.'
    fi
  fi

  if [[ $compiled -eq 0 && -d src/icons/Assets.xcassets ]]; then
    if xcrun actool src/icons/Assets.xcassets \
      --compile "$work" \
      --platform macosx \
      --target-device mac \
      --minimum-deployment-target "$MACOSX_DEPLOYMENT_TARGET" \
      --app-icon AppIcon \
      --include-all-app-icons \
      --enable-on-demand-resources NO \
      --development-region en \
      --output-partial-info-plist "$work/partial.plist" >/dev/null 2>&1 &&
      [[ -f "$work/Assets.car" ]]; then
      compiled=1
      print_info 'Compiled native macOS Light/Dark/Tinted Assets.car from Assets.xcassets.'
    fi
  fi

  if [[ $compiled -eq 1 ]]; then
    cp "$work/Assets.car" "$resources/Assets.car"
    /usr/libexec/PlistBuddy -c 'Delete :CFBundleIconName' "$plist" >/dev/null 2>&1 || true
    /usr/libexec/PlistBuddy -c 'Add :CFBundleIconName string AppIcon' "$plist"
  else
    print_warning 'actool did not produce Assets.car; keeping legacy icon.icns fallback.'
  fi
  rm -rf -- "$work"
  ACTOOL_TEMP=""
}

verify_and_sign_bundle() {
  local bundle plist version binary build_info
  bundle="$CARGO_TARGET_DIR/$TARGET/release/bundle/macos/suonelo.app"
  plist="$bundle/Contents/Info.plist"
  [[ -f "$plist" ]] || fail "Missing bundle Info.plist at $plist"

  compile_macos_adaptive_icon "$bundle"

  plist_value() { /usr/libexec/PlistBuddy -c "Print :$1" "$plist"; }
  [[ "$(plist_value CFBundleIdentifier)" == com.suonelo.desktop ]] || fail 'Unexpected bundle identifier.'
  version="$(read_app_version)"
  [[ "$(plist_value CFBundleShortVersionString)" == "$version" && "$(plist_value CFBundleVersion)" == "$version" ]] ||
    fail 'Bundle and source versions differ.'
  [[ "$(plist_value LSMinimumSystemVersion)" == "$MACOSX_DEPLOYMENT_TARGET" ]] ||
    fail 'Bundle deployment target differs from the configured floor.'
  [[ "$(plist_value CFBundleIconFile)" == icon.icns ]] &&
    cmp -s src/icons/icon.icns "$bundle/Contents/Resources/icon.icns" ||
    fail 'The bundled icon differs from the configured icon.'

  binary="$bundle/Contents/MacOS/$(plist_value CFBundleExecutable)"
  [[ -x "$binary" && "$(lipo -archs "$binary")" == "$ARCH" ]] ||
    fail "Expected a single $ARCH Mach-O executable."
  file "$binary"
  otool -L "$binary"
  build_info="$(xcrun vtool -show-build "$binary")"
  printf '%s\n' "$build_info"
  [[ "$(awk '$1 == "minos" {print $2}' <<< "$build_info")" == "$MACOSX_DEPLOYMENT_TARGET" ]] ||
    fail 'Mach-O deployment target differs from the configured floor.'

  codesign --force --sign - "$bundle"
  codesign --verify --deep --strict --verbose=2 "$bundle"
  shasum -a 256 "$binary"
  print_success "Verified ad-hoc signed bundle: $bundle"
}

copy_macos_licenses() {
  local dest="$1"
  mkdir -p -- "$dest"
  install -m 0644 LICENSE "$dest/REPOSITORY-MIT-LICENSE.txt"
  install -m 0644 docs/licenses/ASSET-NOTICES.md "$dest/ASSET-NOTICES.md"
  shopt -s nullglob
  local -a txt_files=(docs/licenses/*.txt)
  shopt -u nullglob
  [[ ${#txt_files[@]} -gt 0 ]] || fail 'Missing license text files under docs/licenses/.'
  local file
  for file in "${txt_files[@]}"; do
    install -m 0644 "$file" "$dest/${file##*/}"
  done
}

prepare_output_paths() {
  local found
  found="$(find_existing_release_outputs)"
  if [[ -n "$found" ]]; then
    if [[ $FORCE -eq 0 ]]; then
      fail "Release output already exists ($found). Pass --force to replace it."
    fi
    rm -rf -- "$RESOLVED_RELEASE_DIR" "$RESOLVED_DMG" "$RESOLVED_CHECKSUM"
  fi
  mkdir -p -- "$RESOLVED_RELEASE_DIR" "$RESOLVED_PACKAGES_DIR"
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
  test "$(lipo -archs "$binary")" = "$ARCH"
  [[ "$(file -b "$binary")" == "Mach-O 64-bit executable $ARCH"* ]]
  test "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$mounted_app/Contents/Info.plist")" = "$version"
  test "$(readlink "$MOUNT_DIR/Applications")" = /Applications
  cmp -s "$STAGING_TEMP/CHANGELOG.md" "$MOUNT_DIR/CHANGELOG.md"

  for notice in "$STAGING_TEMP/Licenses/"*; do
    cmp -s "$notice" "$MOUNT_DIR/Licenses/${notice##*/}"
  done

  if [[ $REMAP_PATHS -eq 1 ]]; then
    LOGNAME=ci python3 scripts/tests/scan-macos-release-privacy.py "$mounted_app"
    LOGNAME=ci python3 scripts/tests/scan-macos-release-privacy.py "$MOUNT_DIR/Licenses"
  else
    print_warning 'Skipping privacy scan because --no-remap was specified.'
  fi

  if [[ $SKIP_SMOKE -eq 0 ]]; then
    if [[ "$ARCH_TAG" == x64 && "$HOST_ARCH" == arm64 ]]; then
      if ! /usr/bin/arch -x86_64 /usr/bin/true 2>/dev/null; then
        if [[ "${GITHUB_ACTIONS:-}" == true ]]; then
          sudo /usr/sbin/softwareupdate --install-rosetta --agree-to-license
        else
          fail "Rosetta 2 is required to smoke-test an x64 app on Apple silicon. Install it with 'softwareupdate --install-rosetta --agree-to-license' or pass --skip-smoke."
        fi
      fi
    fi
    run_smoke_mounted "$mounted_app"
  else
    print_warning 'Skipping mounted app GUI smoke test (--skip-smoke).'
  fi

  detach_mounted_dmg
}

package_macos_release() {
  local version app temp_root signature
  version="$(read_app_version)"
  resolve_release_paths "$version"
  app="$CARGO_TARGET_DIR/$TARGET/release/bundle/macos/suonelo.app"
  [[ -d "$app" ]] || fail "Missing app bundle at $app"

  prepare_output_paths

  temp_root="${RUNNER_TEMP:-${TMPDIR:-/tmp}}"
  STAGING_TEMP="$(mktemp -d "$temp_root/dmg-source-$ARCH_TAG.XXXXXX")"
  MOUNT_DIR="$(mktemp -d "$temp_root/dmg-mount-$ARCH_TAG.XXXXXX")"

  print_info "Staging unpacked macOS release in $RESOLVED_RELEASE_DIR..."
  ditto --norsrc --noextattr --noqtn "$app" "$RESOLVED_RELEASE_DIR/suonelo.app"
  install -m 0644 docs/CHANGELOG.md "$RESOLVED_RELEASE_DIR/CHANGELOG.md"
  copy_macos_licenses "$RESOLVED_RELEASE_DIR/Licenses"

  ditto --norsrc --noextattr --noqtn "$RESOLVED_RELEASE_DIR/suonelo.app" "$STAGING_TEMP/suonelo.app"
  ln -s /Applications "$STAGING_TEMP/Applications"
  install -m 0644 docs/CHANGELOG.md "$STAGING_TEMP/CHANGELOG.md"
  copy_macos_licenses "$STAGING_TEMP/Licenses"
  sync

  print_info "Creating unsigned APFS DMG $RESOLVED_DMG..."
  hdiutil create -quiet -volname suonelo -fs APFS -srcfolder "$STAGING_TEMP" -format UDZO "$RESOLVED_DMG"
  hdiutil verify -quiet "$RESOLVED_DMG"

  if signature="$(LC_ALL=C codesign --display "$RESOLVED_DMG" 2>&1)" ||
     [[ "$signature" != *'code object is not signed at all'* ]]; then
    fail 'Expected an unsigned DMG.'
  fi

  verify_mounted_dmg "$app" "$version" "$RESOLVED_DMG"

  rm -rf -- "$STAGING_TEMP" "$MOUNT_DIR"
  STAGING_TEMP=""
  MOUNT_DIR=""

  (
    cd -- "$RESOLVED_PACKAGES_DIR"
    shasum -a 256 "$ARTIFACT_NAME.dmg" > "$ARTIFACT_NAME.txt"
    shasum -a 256 -c "$ARTIFACT_NAME.txt"
  )

  print_success "Release folder: $RESOLVED_RELEASE_DIR"
  print_success "Verified DMG: $RESOLVED_DMG"
  print_success "Checksum file: $RESOLVED_CHECKSUM"
}

run_macos_build() {
  CALLER_PWD="$(pwd -P)"
  if [[ -n "$RELEASE_ROOT" ]]; then
    RELEASE_ROOT="$(resolve_caller_path "$RELEASE_ROOT")"
  fi
  if [[ -n "$OUTPUT_DIR" ]]; then
    OUTPUT_DIR="$(resolve_caller_path "$OUTPUT_DIR")"
  fi
  if [[ -n "$SMOKE_BUNDLE" ]]; then
    SMOKE_BUNDLE="$(resolve_caller_path "$SMOKE_BUNDLE")"
  fi

  resolve_host_and_target
  if [[ "$MODE" == --smoke-mounted ]]; then
    run_smoke_mounted "$SMOKE_BUNDLE"
    return 0
  fi

  REPO_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
  cd -- "$REPO_ROOT"

  verify_toolchain_and_versions
  configure_build_environment
  check_existing_release_outputs_early

  if [[ "$MODE" == --package-only ]]; then
    package_macos_release
    return 0
  fi

  verify_macos_overlay
  build_frontend_and_bundle
  run_rust_tests
  if needs_app_bundle; then
    verify_and_sign_bundle
  fi
  if needs_package; then
    package_macos_release
  fi
}

parse_arguments "$@"
run_macos_build
