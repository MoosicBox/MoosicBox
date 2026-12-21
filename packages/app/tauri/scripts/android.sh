#!/usr/bin/env bash
# Build, run and see the MoosicBox Android app on a local headless emulator.
# Runs inside `nix develop .#android-emulator`, re-entering it when needed.
#
#   android.sh start [--window] [--cold]   boot the moosicbox-dev emulator
#   android.sh stop | status
#   android.sh install [BUILD_ARGS...]     debug APK for the emulator's ABI, installed
#                                          (default features: android,bundled)
#   android.sh launch                      (re)start the app, wait for it
#   android.sh screenshot [FILE.png]       save the screen, print its path
#   android.sh ui                          list visible elements and their centers
#   android.sh tap --text T | --id ID | X Y
#   android.sh type TEXT | key KEYCODE     e.g. key BACK, key ENTER
#   android.sh wait --text T [--timeout SECONDS] [--gone]
#   android.sh logcat [--all] [--clear]    the app's log lines and crashes
#   android.sh devtools                    forward the app's WebView devtools to
#                                          localhost:9222 and list its pages
#
# The virtual device lives in target/android/avd, apart from ~/.android and Android
# Studio's. ANDROID_EMULATOR_PORT picks the console port (default 5590), so the device
# serial is emulator-<port>. The host machine is 10.0.2.2 from inside the emulator.
set -euo pipefail

SCRIPT_PATH="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")"
APP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROOT_DIR="$(cd "$APP_DIR/../../.." && pwd)"

# Only the flake's Android shells set MOOSICBOX_ANDROID_SDK (a global ANDROID_HOME may
# name another SDK), and only android-emulator's has the emulator; re-enter it otherwise.
if [[ -z "${MOOSICBOX_ANDROID_SDK:-}" || "${MOOSICBOX_ANDROID_SDK}" != "${ANDROID_HOME:-}" ||
  ! -x "${ANDROID_HOME:-}/emulator/emulator" ]]; then
  MOOSICBOX_SHELL_QUIET=1 exec nix develop --option warn-dirty false \
    "$ROOT_DIR#android-emulator" --command "$SCRIPT_PATH" "$@"
fi

ANDROID_DIR="$APP_DIR/src-tauri/gen/android"
STATE_DIR="$ROOT_DIR/target/android"
export ANDROID_AVD_HOME="$STATE_DIR/avd"
AVD_NAME="moosicbox-dev"
# The flake's emulator image matches the host: arm64-v8a on Apple Silicon, x86_64 elsewhere.
EMULATOR_ABI="${MOOSICBOX_EMULATOR_ABI:-x86_64}"
SYSTEM_IMAGE="system-images;android-36;default;$EMULATOR_ABI"
PORT="${ANDROID_EMULATOR_PORT:-5590}"
export ANDROID_SERIAL="emulator-$PORT"
PACKAGE="com.moosicbox"
ACTIVITY="$PACKAGE/.MainActivity"

usage() {
  sed -n '2,21p' "$SCRIPT_PATH" | sed 's/^# \{0,1\}//'
  exit 2
}

die() {
  echo "error: $*" >&2
  exit 1
}

booted() {
  [[ "$(adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" == "1" ]]
}

require_device() {
  booted || die "emulator $ANDROID_SERIAL is not running; run '$0 start' first"
}

start() {
  local window=0 cold=0
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --window) window=1; shift ;;
      --cold) cold=1; shift ;;
      *) usage ;;
    esac
  done
  if booted; then
    echo "emulator $ANDROID_SERIAL already running"
    return
  fi
  mkdir -p "$ANDROID_AVD_HOME"
  if [[ ! -d "$ANDROID_AVD_HOME/$AVD_NAME.avd" ]]; then
    # avdmanager warns about the Nix SDK's layout every time; show its output only
    # when creation fails.
    local created
    if ! created="$(echo no | avdmanager create avd --name "$AVD_NAME" --package "$SYSTEM_IMAGE" \
      --device pixel_6 2>&1)"; then
      echo "$created" >&2
      die "could not create the $AVD_NAME virtual device"
    fi
    # Keyboard input from adb, and room for debug APKs (about 2 GB with symbols).
    {
      echo "hw.keyboard=yes"
      echo "disk.dataPartition.size=12G"
    } >>"$ANDROID_AVD_HOME/$AVD_NAME.avd/config.ini"
  fi
  local args=(-avd "$AVD_NAME" -port "$PORT" -no-audio -no-boot-anim)
  if [[ "$window" == 0 ]]; then
    args+=(-no-window -gpu swiftshader_indirect)
  fi
  if [[ "$cold" == 1 ]]; then
    args+=(-no-snapshot-load)
  fi
  if [[ "$(uname -s)" == Linux ]] && ! [[ -r /dev/kvm && -w /dev/kvm ]]; then
    echo "warning: /dev/kvm is not usable; the emulator will be very slow" >&2
  fi
  nohup emulator "${args[@]}" >"$STATE_DIR/emulator.log" 2>&1 &
  echo $! >"$STATE_DIR/emulator.pid"
  echo "starting $ANDROID_SERIAL (log: $STATE_DIR/emulator.log)"
  local deadline=$((SECONDS + 300))
  adb start-server >/dev/null 2>&1
  until booted; do
    if ! kill -0 "$(cat "$STATE_DIR/emulator.pid")" 2>/dev/null; then
      tail -20 "$STATE_DIR/emulator.log" >&2
      die "emulator exited during boot"
    fi
    ((SECONDS < deadline)) || die "emulator did not finish booting within 300s"
    sleep 2
  done
  # Settle the device for driving: awake, unlocked, no animations.
  adb shell input keyevent KEYCODE_WAKEUP
  adb shell wm dismiss-keyguard >/dev/null 2>&1 || true
  adb shell svc power stayon true
  for scale in window_animation_scale transition_animation_scale animator_duration_scale; do
    adb shell settings put global "$scale" 0
  done
  echo "emulator $ANDROID_SERIAL booted"
}

stop() {
  if adb devices | grep -q "^$ANDROID_SERIAL"; then
    adb emu kill >/dev/null 2>&1 || true
  fi
  local pid_file="$STATE_DIR/emulator.pid"
  if [[ -f "$pid_file" ]]; then
    local pid
    pid="$(cat "$pid_file")"
    for _ in $(seq 30); do
      kill -0 "$pid" 2>/dev/null || break
      sleep 1
    done
    kill "$pid" 2>/dev/null || true
    rm -f "$pid_file"
  fi
  echo "emulator $ANDROID_SERIAL stopped"
}

status() {
  if booted; then
    echo "emulator $ANDROID_SERIAL: booted (Android $(adb shell getprop ro.build.version.release | tr -d '\r'))"
    if adb shell pm path "$PACKAGE" >/dev/null 2>&1; then
      echo "app $PACKAGE: installed"
    else
      echo "app $PACKAGE: not installed"
    fi
  else
    echo "emulator $ANDROID_SERIAL: not running"
    return 1
  fi
}

install() {
  require_device
  local build_args=("$@")
  if [[ ${#build_args[@]} -eq 0 ]]; then
    build_args=(--features android,bundled)
  fi
  (
    cd "$APP_DIR"
    [[ -d node_modules ]] || pnpm install --frozen-lockfile
    pnpm tauri android build --debug --apk --target "$([[ "$EMULATOR_ABI" == arm64-v8a ]] && echo aarch64 || echo x86_64)" "${build_args[@]}"
  )
  local apk
  apk="$(find "$ANDROID_DIR/app/build/outputs/apk" -path '*/debug/*.apk' -printf '%T@ %p\n' 2>/dev/null |
    sort -rn | head -1 | cut -d' ' -f2-)"
  [[ -n "$apk" ]] || die "no debug APK under $ANDROID_DIR/app/build/outputs/apk"
  # A debug APK is about 2 GB; drop the previous one first so both never coexist.
  adb uninstall "$PACKAGE" >/dev/null 2>&1 || true
  adb install "$apk"
  echo "installed $apk"
}

launch() {
  require_device
  adb shell am force-stop "$PACKAGE"
  adb shell am start -W -n "$ACTIVITY" | grep -E "Status|TotalTime|Error" || true
}

screenshot() {
  require_device
  local file="${1:-$STATE_DIR/screens/$(date +%Y%m%d-%H%M%S).png}"
  mkdir -p "$(dirname "$file")"
  adb exec-out screencap -p >"$file"
  echo "$file"
}

# Dump the UI tree to a local XML file and print its path.
dump_ui() {
  local file="$STATE_DIR/ui.xml"
  mkdir -p "$STATE_DIR"
  adb shell uiautomator dump /sdcard/moosicbox-ui.xml >/dev/null
  adb exec-out cat /sdcard/moosicbox-ui.xml >"$file"
  echo "$file"
}

# ui_query FILE MODE [ARG]: MODE list prints every meaningful node; MODE text prints
# "X Y" for the first node whose text or content description is ARG (else the first
# that contains it); MODE id for the first whose resource id is or ends with ARG.
ui_query() {
  python3 -I - "$@" <<'PY'
import re
import sys
import xml.etree.ElementTree as ET

path, mode = sys.argv[1], sys.argv[2]
needle = sys.argv[3] if len(sys.argv) > 3 else ""
root = ET.parse(path).getroot()
exact, partial = [], []


def center(node):
    nums = [int(n) for n in re.findall(r"-?\d+", node.get("bounds", ""))]
    if len(nums) != 4:
        return None
    x1, y1, x2, y2 = nums
    return (x1 + x2) // 2, (y1 + y2) // 2


for node in root.iter("node"):
    text = node.get("text", "")
    desc = node.get("content-desc", "")
    rid = node.get("resource-id", "")
    point = center(node)
    if point is None:
        continue
    if mode == "list":
        flags = [
            name
            for name in ("clickable", "focused", "checked", "selected", "password")
            if node.get(name) == "true"
        ]
        if node.get("enabled") == "false":
            flags.append("disabled")
        if not (text or desc or rid or "clickable" in flags):
            continue
        cls = node.get("class", "").rsplit(".", 1)[-1]
        parts = [f"({point[0]},{point[1]})", cls]
        if text:
            parts.append(repr(text))
        if desc:
            parts.append(f"desc={desc!r}")
        if rid:
            parts.append(f"id={rid.split('/', 1)[-1]}")
        if flags:
            parts.append(" ".join(flags))
        print("  ".join(parts))
    elif mode == "text":
        # An exact label wins over one that merely contains the text.
        if needle in (text, desc):
            exact.append(point)
        elif needle in text or needle in desc:
            partial.append(point)
    elif mode == "id" and rid and (rid == needle or rid.endswith("/" + needle)):
        exact.append(point)

matches = exact or partial
if matches:
    print(*matches[0])
PY
}

ui() {
  require_device
  ui_query "$(dump_ui)" list
}

tap() {
  require_device
  local x y point
  case "${1:-}" in
    --text | --id)
      [[ $# -eq 2 ]] || usage
      point="$(ui_query "$(dump_ui)" "${1#--}" "$2")"
      [[ -n "$point" ]] || die "no element matching $1 '$2' (see '$0 ui')"
      read -r x y <<<"$point"
      ;;
    *)
      [[ $# -eq 2 ]] || usage
      x="$1"
      y="$2"
      ;;
  esac
  adb shell input tap "$x" "$y"
  echo "tapped ($x,$y)"
}

type_text() {
  require_device
  [[ $# -ge 1 ]] || usage
  # `input text` takes %s for a space and needs shell metacharacters escaped.
  local text="$*"
  text="${text// /%s}"
  text="$(printf '%q' "$text")"
  adb shell input text "$text"
}

key() {
  require_device
  [[ $# -eq 1 ]] || usage
  local code="$1"
  [[ "$code" == KEYCODE_* || "$code" =~ ^[0-9]+$ ]] || code="KEYCODE_$code"
  adb shell input keyevent "$code"
}

wait_for() {
  require_device
  local text="" timeout=30 gone=0
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --text) text="$2"; shift 2 ;;
      --timeout) timeout="$2"; shift 2 ;;
      --gone) gone=1; shift ;;
      *) usage ;;
    esac
  done
  [[ -n "$text" ]] || usage
  local deadline=$((SECONDS + timeout)) point
  while ((SECONDS < deadline)); do
    point="$(ui_query "$(dump_ui)" text "$text")"
    if [[ "$gone" == 0 && -n "$point" ]]; then
      echo "found '$text' at ($point)"
      return
    fi
    if [[ "$gone" == 1 && -z "$point" ]]; then
      echo "'$text' is gone"
      return
    fi
    sleep 1
  done
  die "timed out after ${timeout}s waiting for '$text'$([[ "$gone" == 1 ]] && echo ' to disappear')"
}

logcat() {
  require_device
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --all) adb logcat -d; return ;;
      --clear) adb logcat -c; echo "logcat cleared"; return ;;
      *) usage ;;
    esac
  done
  local pid
  pid="$(adb shell pidof "$PACKAGE" 2>/dev/null | tr -d '\r' || true)"
  if [[ -n "$pid" ]]; then
    adb logcat -d --pid="$pid"
  else
    echo "($PACKAGE is not running; showing crashes only)" >&2
  fi
  # Crashes (any process) live in their own buffer.
  local crashes
  crashes="$(adb logcat -d -b crash)"
  if [[ -n "$crashes" ]]; then
    echo "--- crash buffer ---"
    echo "$crashes"
  fi
}

devtools() {
  require_device
  local pid
  pid="$(adb shell pidof "$PACKAGE" 2>/dev/null | tr -d '\r' || true)"
  [[ -n "$pid" ]] || die "$PACKAGE is not running; run '$0 launch' first"
  # Debug builds expose the WebView's devtools socket; Chrome DevTools Protocol
  # clients (or chrome://inspect) can then attach on localhost:9222.
  adb forward tcp:9222 "localabstract:webview_devtools_remote_$pid" >/dev/null
  echo "WebView devtools: http://localhost:9222 (pages: http://localhost:9222/json)"
  curl -s --max-time 5 http://localhost:9222/json ||
    echo "(no pages yet; is this a debug build with WebView debugging enabled?)"
}

case "${1:-}" in
  start) shift; start "$@" ;;
  stop) stop ;;
  status) status ;;
  install) shift; install "$@" ;;
  launch) launch ;;
  screenshot) shift; screenshot "$@" ;;
  ui) ui ;;
  tap) shift; tap "$@" ;;
  type) shift; type_text "$@" ;;
  key) shift; key "$@" ;;
  wait) shift; wait_for "$@" ;;
  logcat) shift; logcat "$@" ;;
  devtools) devtools ;;
  *) usage ;;
esac
