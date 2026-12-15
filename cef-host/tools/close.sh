#!/usr/bin/env bash
# close.sh: closes every naru-cef window through its caption Close button
# (accessibility invoke, the same path as a user click) and waits for exit.
root="$(cd "$(dirname "$0")/../.." && pwd)"
ui() { powershell -NoProfile -ExecutionPolicy Bypass -File "$root/cef-host/tools/ui.ps1" "$@"; }
for id in $(ui windows | cut -f1); do
  ref=$(ui tree "$id" -Filter "button	(Close|닫기)$" | grep -o '^@[^[:space:]]*' | head -1)
  [ -n "$ref" ] && ui click "$ref"
done
for i in $(seq 1 30); do tasklist 2>/dev/null | grep -qi naru-cef.exe || { echo "all naru-cef processes exited"; exit 0; }; sleep 1; done
echo "STILL RUNNING:"; tasklist | grep -i naru-cef; exit 1
