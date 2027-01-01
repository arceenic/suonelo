#!/usr/bin/env bash
set -euo pipefail

TIMEOUT_SEC="${TIMEOUT_SEC:-15}"

if [ "$#" -eq 0 ]; then
  echo "Usage: $0 <app-name-or-command> [args...]" >&2
  echo "  macOS: $0 \"Visual Studio Code\"" >&2
  echo "  Linux: $0 firefox" >&2
  exit 1
fi

# Select the fastest available millisecond clock once before timing
if [[ -n "${EPOCHREALTIME:-}" ]]; then
  now_ms() { local t="${EPOCHREALTIME/[.,]/}"; NOW_MS="${t%???}"; }
elif date +%s%3N 2>/dev/null | grep -qE '^[0-9]+$'; then
  now_ms() { NOW_MS=$(date +%s%3N); }
elif command -v perl >/dev/null 2>&1; then
  now_ms() { NOW_MS=$(perl -MTime::HiRes=time -e 'printf "%.0f\n", time * 1000'); }
else
  now_ms() { NOW_MS=$(python3 -c 'import time; print(int(time.time() * 1000))'); }
fi

case "$(uname -s)" in
  Darwin)
    app="$1"
    shift

    # Resolve bundle ID so apps whose process name differs (e.g. Electron) still match
    bundle_id=$(osascript -e 'on run argv' -e 'id of app (item 1 of argv)' -e 'end run' "$app" 2>/dev/null || true)
    if [[ -z "$bundle_id" ]]; then
      echo "Error: Could not find macOS app \"$app\"." >&2
      exit 1
    fi

    # Prevent bogus timings if the app is already open
    is_running=$(osascript - "$bundle_id" <<'APPLESCRIPT'
on run argv
  tell application "System Events"
    return (count of (every application process whose bundle identifier is (item 1 of argv))) > 0
  end tell
end run
APPLESCRIPT
    )
    if [[ "$is_running" == "true" ]]; then
      echo "Error: \"$app\" is already running. Quit it first for an accurate launch time." >&2
      exit 1
    fi

    now_ms; start=$NOW_MS
    if [ "$#" -gt 0 ]; then
      open -a "$app" "$@"
    else
      open -a "$app"
    fi

    # Single osascript call avoids ~40ms spawn overhead per poll iteration
    status=$(osascript - "$bundle_id" "$TIMEOUT_SEC" <<'APPLESCRIPT'
on run argv
  set targetId to item 1 of argv
  set maxWait to (item 2 of argv) as number
  set startTime to (current date)
  repeat while ((current date) - startTime) < maxWait
    try
      tell application "System Events"
        set procs to (every application process whose bundle identifier is targetId)
        if (count of procs) > 0 then
          if (count of windows of item 1 of procs) > 0 then
            return "READY"
          end if
        end if
      end tell
    end try
    delay 0.01
  end repeat
  return "TIMEOUT"
end run
APPLESCRIPT
    )
    now_ms; end=$NOW_MS

    if [[ "$status" != "READY" ]]; then
      echo "Timed out after ${TIMEOUT_SEC}s waiting for \"$app\" window." >&2
      exit 1
    fi
    ;;

  Linux)
    if [[ -z "${DISPLAY:-}" ]] || ! command -v xprop >/dev/null 2>&1; then
      echo "Error: Requires an X11/XWayland session and xprop (package: x11-utils / xorg-xprop)." >&2
      exit 1
    fi

    # Event-driven watch on X11 window list (zero polling delay)
    tmp_fifo=$(mktemp -u)
    cleanup() {
      [[ -n "${spy_pid:-}" ]] && kill "$spy_pid" 2>/dev/null || true
      rm -f "$tmp_fifo"
    }
    trap cleanup EXIT

    mkfifo "$tmp_fifo"
    xprop -root -spy _NET_CLIENT_LIST >"$tmp_fifo" 2>/dev/null &
    spy_pid=$!
    exec 3<"$tmp_fifo"

    read -r -t 5 initial_line <&3
    initial_ids=" $(grep -oE '0x[0-9a-fA-F]+' <<< "$initial_line" | tr '\n' ' ' || true) "

    now_ms; start=$NOW_MS
    "$@" >/dev/null 2>&1 &

    end=""
    while read -r -t "$TIMEOUT_SEC" line <&3; do
      for id in $(grep -oE '0x[0-9a-fA-F]+' <<< "$line" || true); do
        if [[ "$initial_ids" != *" $id "* ]]; then
          now_ms; end=$NOW_MS
          break 2
        fi
      done
    done
    exec 3<&-

    if [[ -z "$end" ]]; then
      echo "Timed out after ${TIMEOUT_SEC}s waiting for a new window." >&2
      exit 1
    fi
    ;;

  *)
    echo "Unsupported OS: $(uname -s)" >&2
    exit 1
    ;;
esac

echo "Window appeared in $(( end - start )) ms" >&2
