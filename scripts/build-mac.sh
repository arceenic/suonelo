#!/usr/bin/env bash
set -euo pipefail

MODE=""
CPU_OVERRIDE=""
SMOKE_BUNDLE=""
SKIP_FRONTEND_SETUP=0
CLEAN_NPM=0
RELEASE_TESTS=0
SKIP_TESTS=0
REMAP_PATHS=1
HOST_ARCH=""
HOST_TARGET=""
HOST_NODE_ARCH=""
ARCH=""
TARGET=""
REPO_ROOT=""
SMOKE_TEMP=""
ACTOOL_TEMP=""

cleanup_temp_dirs() {
  if [[ -n "$SMOKE_TEMP" ]]; then rm -rf -- "$SMOKE_TEMP"; fi
  if [[ -n "$ACTOOL_TEMP" ]]; then rm -rf -- "$ACTOOL_TEMP"; fi
}
trap cleanup_temp_dirs EXIT

print_info() { printf '[INFO] %s\n' "$*"; }
print_success() { printf '[OK] %s\n' "$*"; }
print_warning() { printf '[WARN] %s\n' "$*"; }
fail() { printf '[ERROR] suonelo: %s\n' "$*" >&2; exit 1; }

print_usage() {
  cat <<EOF
Build and verify a macOS Suonelo app bundle with native path remapping and adaptive icons.

Usage: ${0##*/} [--cpu x64|amd64|arm64] [--check | --app | --smoke-mounted APP] [options]

Options:
  --cpu ARCH             Target CPU architecture: arm64, x64, or amd64 (default: host CPU)
  --check                Run frontend/typecheck/tests without creating .app bundle (default)
  --app                  Build, compile adaptive Assets.car (when Xcode is installed), verify, and ad-hoc sign suonelo.app
  --smoke-mounted APP    Verify and offline smoke-test a mounted .app bundle
  --skip-frontend-setup  Reuse prebuilt src/frontend/out/index.html (used in CI)
  --clean-npm            Force a fresh npm ci even when node_modules matches package-lock.json
  --release-tests        Run Rust tests in release mode
  --skip-tests           Skip cargo test execution
  --no-remap             Disable compiler privacy path remapping
  -h, --help             Show this help

Example:
  bash scripts/build-mac.sh --app --cpu arm64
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
        [[ -z "$CPU_OVERRIDE" && $# -ge 2 ]] || { print_usage >&2; exit 2; }
        CPU_OVERRIDE="$2"
        shift 2
        ;;
      --cpu=*)
        [[ -z "$CPU_OVERRIDE" ]] || { print_usage >&2; exit 2; }
        CPU_OVERRIDE="${1#--cpu=}"
        shift
        ;;
      --check|--app)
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
  MODE="${MODE:---check}"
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
    arm64) TARGET=aarch64-apple-darwin ;;
    x86_64) TARGET=x86_64-apple-darwin ;;
  esac
}

run_smoke_mounted() {
  if [[ "$ARCH" == arm64 && "$HOST_ARCH" != arm64 ]]; then
    fail "Cannot run an arm64 app smoke check on an $HOST_ARCH host."
  fi

  local bundle plist binary libraries profile profile_dir smoke app_pid
  bundle="$SMOKE_BUNDLE"
  plist="$bundle/Contents/Info.plist"
  binary="$bundle/Contents/MacOS/$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$plist")"

  test -x "$binary"
  codesign --verify --deep --strict "$bundle"
  test "$(lipo -archs "$binary")" = "$ARCH"

  libraries="$(otool -L "$binary")"
  printf '%s\n' "$libraries"
  awk 'NR > 1 && $1 !~ /^\/(usr\/lib|System\/Library)\// { print > "/dev/stderr"; bad=1 } END { exit bad }' <<< "$libraries"

  profile="ci-${GITHUB_RUN_ID:-local}-${GITHUB_RUN_ATTEMPT:-1}-${ARCH//_/-}"
  profile_dir="$HOME/Library/Application Support/com.suonelo.desktop/qa/$profile"
  test ! -e "$profile_dir"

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
  print_success "Mounted app smoke verification passed for $ARCH."
}

verify_toolchain_and_versions() {
  local required_tools tool sdk
  required_tools=(rustc cargo rustup xcode-select xcrun file lipo otool codesign shasum)
  if [[ $SKIP_FRONTEND_SETUP -eq 0 || "$MODE" == --app ]]; then
    required_tools=(node npm "${required_tools[@]}")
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
    fail "Install $TARGET with rustup."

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

  if [[ $REMAP_PATHS -eq 0 ]]; then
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
  [[ "$MODE" == --app ]] || return 0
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
  print_info 'Installing frontend dependencies via npm ci --include=optional...'
  npm ci --include=optional --no-audit
}

build_frontend_and_bundle() {
  if [[ $SKIP_FRONTEND_SETUP -eq 1 ]]; then
    [[ -f src/frontend/out/index.html ]] || fail 'Prebuilt frontend export is missing at src/frontend/out/index.html.'
    if [[ "$MODE" == --app ]]; then
      npm run tauri -- build --target "$TARGET" --bundles app --no-sign --config '{"build":{"beforeBuildCommand":null}}' -- --locked
    fi
    return
  fi

  install_frontend_dependencies
  npm run typecheck
  if [[ "$MODE" == --app ]]; then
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
  version="$(node -p "require('./package.json').version")"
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

run_macos_build() {
  resolve_host_and_target
  if [[ "$MODE" == --smoke-mounted ]]; then
    run_smoke_mounted
    return 0
  fi

  REPO_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
  cd -- "$REPO_ROOT"

  verify_toolchain_and_versions
  configure_build_environment
  verify_macos_overlay
  build_frontend_and_bundle
  run_rust_tests
  if [[ "$MODE" == --app ]]; then
    verify_and_sign_bundle
  fi
}

parse_arguments "$@"
run_macos_build
