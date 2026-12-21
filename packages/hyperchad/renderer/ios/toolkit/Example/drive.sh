#!/usr/bin/env bash
# Drives the example app on the booted simulator, for scripts and CI:
#
#     drive.sh tap X Y      # taps (X, Y), in the app's points below the safe area
#     drive.sh back         # goes back a page
#     drive.sh type TEXT    # types TEXT into the focused field
#     drive.sh shot FILE    # saves a screenshot
set -euo pipefail
case "$1" in
    tap)
        xcrun simctl spawn booted notifyutil -s com.hyperchad.example.tap "$(( ($2 << 32) | $3 ))"
        xcrun simctl spawn booted notifyutil -p com.hyperchad.example.tap
        ;;
    back) xcrun simctl spawn booted notifyutil -p com.hyperchad.example.back ;;
    type)
        data="$(xcrun simctl get_app_container booted com.hyperchad.example data)"
        mkdir -p "$data/Documents"
        printf '%s' "$2" > "$data/Documents/type.txt"
        xcrun simctl spawn booted notifyutil -p com.hyperchad.example.type
        ;;
    shot) xcrun simctl io booted screenshot "$2" >/dev/null 2>&1 ;;
    *) echo "usage: drive.sh tap X Y | back | type TEXT | shot FILE" >&2; exit 2 ;;
esac
