#!/usr/bin/env bash
# Package, verify, privacy-scan, smoke-test, and checksum one macOS DMG (arm64 or amd64).
set -euo pipefail

fail() { printf 'suonelo-dmg: %s\n' "$*" >&2; exit 1; }
usage() {
  printf 'Usage: %s --cpu arm64|amd64 --output-dir DIR\n' "${0##*/}"
}

cpu=""
output_dir=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --help|-h)
      usage
      exit 0
      ;;
    --cpu)
      [[ -z "$cpu" && $# -ge 2 ]] || { usage >&2; exit 2; }
      cpu="$2"
      shift 2
      ;;
    --output-dir)
      [[ -z "$output_dir" && $# -ge 2 ]] || { usage >&2; exit 2; }
      output_dir="$2"
      shift 2
      ;;
    *)
      usage >&2
      exit 2
      ;;
  esac
done

[[ -n "$cpu" && -n "$output_dir" ]] || { usage >&2; exit 2; }

case "$cpu" in
  arm64)
    rust_target=aarch64-apple-darwin
    arch=arm64
    ;;
  amd64)
    rust_target=x86_64-apple-darwin
    arch=x86_64
    ;;
  *)
    usage >&2
    exit 2
    ;;
esac

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

version="$(node -p 'require("./package.json").version')"
artifact="suonelo-$version-macos-$arch"
app="target/$rust_target/release/bundle/macos/suonelo.app"
[[ -d "$app" ]] || fail "Missing app bundle at $app"

temp_root="${RUNNER_TEMP:-${TMPDIR:-/tmp}}"
staging="$(mktemp -d "$temp_root/dmg-source-$arch.XXXXXX")"
mount="$(mktemp -d "$temp_root/dmg-mount-$arch.XXXXXX")"
mkdir -p "$output_dir"
dmg="$output_dir/$artifact.dmg"

mounted=0
detach_mount() {
  if [[ $mounted -eq 1 ]]; then
    for _ in 1 2 3 4 5; do
      if hdiutil detach -quiet "$mount" 2>/dev/null; then
        break
      fi
      sleep 1
    done
    hdiutil detach -quiet -force "$mount" 2>/dev/null || true
  fi
  rm -rf "$staging" "$mount"
}
trap detach_mount EXIT

ditto --norsrc --noextattr --noqtn "$app" "$staging/suonelo.app"
ln -s /Applications "$staging/Applications"
mkdir "$staging/Notices"
cp docs/CHANGELOG.md licenses/ASSET-NOTICES.md LICENSE licenses/*.txt "$staging/Notices/"
sync

hdiutil create -quiet -volname suonelo -fs APFS -srcfolder "$staging" -format UDZO "$dmg"
hdiutil verify -quiet "$dmg"

if signature="$(LC_ALL=C codesign --display "$dmg" 2>&1)" ||
   [[ "$signature" != *'code object is not signed at all'* ]]; then
  fail 'Expected an unsigned DMG.'
fi

hdiutil attach -quiet -readonly -nobrowse -mountpoint "$mount" "$dmg"
mounted=1

mounted_app="$mount/suonelo.app"
codesign --verify --deep --strict "$mounted_app"
executable="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$mounted_app/Contents/Info.plist")"
binary="$mounted_app/Contents/MacOS/$executable"
test -x "$binary"
cmp -s "$app/Contents/MacOS/$executable" "$binary"
test "$(lipo -archs "$binary")" = "$arch"
[[ "$(file -b "$binary")" == "Mach-O 64-bit executable $arch"* ]]
test "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$mounted_app/Contents/Info.plist")" = "$version"
test "$(readlink "$mount/Applications")" = /Applications
for notice in "$staging/Notices/"*; do
  cmp -s "$notice" "$mount/Notices/${notice##*/}"
done

# Ignore the generic CI account name as a bare substring. The scanner still checks home and temp paths.
LOGNAME=ci python3 scripts/scan-macos-release-privacy.py "$mounted_app"
LOGNAME=ci python3 scripts/scan-macos-release-privacy.py "$mount/Notices"

if [[ "$cpu" == amd64 ]]; then
  if ! /usr/bin/arch -x86_64 /usr/bin/true 2>/dev/null; then
    sudo /usr/sbin/softwareupdate --install-rosetta --agree-to-license
  fi
fi

bash scripts/build-macos.sh --cpu "$cpu" --smoke-mounted "$mounted_app"

(
  cd "$output_dir"
  shasum -a 256 "$artifact.dmg" > "$artifact.dmg.sha256"
  shasum -a 256 -c "$artifact.dmg.sha256"
)

printf 'Verified DMG: %s\n' "$dmg"
