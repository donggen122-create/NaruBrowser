#!/usr/bin/env bash
# shot.sh <evidence-name> [tree-filter-regex]: UI tree (+ screenshot) of every naru-cef window.
# Output: cef-host/c0-evidence/<name>.tree.txt and <name>.png
root="$(cd "$(dirname "$0")/../.." && pwd)"
ev="$root/cef-host/c0-evidence"; mkdir -p "$ev"
ui() { powershell -NoProfile -ExecutionPolicy Bypass -File "$root/cef-host/tools/ui.ps1" "$@"; }
wins=$(ui windows); echo "$wins"
n=0
echo "$wins" | while IFS=$'\t' read -r id pid title size; do
  [ -z "$id" ] && continue
  suffix=""; [ $n -gt 0 ] && suffix="-w$n"; n=$((n+1))
  { echo "# $id $pid $title"; ui tree "$id"; } > "$ev/$1$suffix.tree.txt"
  ui shot "$id" "$(cygpath -w "$ev/$1$suffix.png")"
  grep -v $'button\t \[disabled\]' "$ev/$1$suffix.tree.txt" | grep -E "${2:-.}" | cut -c1-150
done
