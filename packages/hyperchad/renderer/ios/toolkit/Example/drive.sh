#!/usr/bin/env bash
# Drives an app that calls `HyperChadView.listenForAutomation` on the booted
# simulator, for scripts and CI. APP is its bundle identifier (default: the
# example's, com.hyperchad.example).
#
#     drive.sh tap X Y      # taps (X, Y), in the app's points below the safe area
#     drive.sh back         # goes back a page
#     drive.sh type TEXT    # types TEXT into the focused field
#     drive.sh return       # presses return in the focused field
#     drive.sh shot FILE    # saves a screenshot
set -euo pipefail
app="${APP:-com.hyperchad.example}"
case "$1" in
    tap)
        xcrun simctl spawn booted notifyutil -s "$app.tap" "$(( ($2 << 32) | $3 ))"
        xcrun simctl spawn booted notifyutil -p "$app.tap"
        ;;
    back) xcrun simctl spawn booted notifyutil -p "$app.back" ;;
    type)
        data="$(xcrun simctl get_app_container booted "$app" data)"
        mkdir -p "$data/Documents"
        printf '%s' "$2" > "$data/Documents/type.txt"
        xcrun simctl spawn booted notifyutil -p "$app.type"
        ;;
    return) xcrun simctl spawn booted notifyutil -p "$app.return" ;;
    shot) xcrun simctl io booted screenshot "$2" >/dev/null 2>&1 ;;
    *) echo "usage: drive.sh tap X Y | back | type TEXT | return | shot FILE" >&2; exit 2 ;;
esac
