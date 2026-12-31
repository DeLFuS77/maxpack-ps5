#!/usr/bin/env bash
# Writes ps5/icons.json, the icon catalog of ps5-payload-manager (schema: "Payload Icons" in
# https://github.com/itsPLK/ps5-payload-manager/blob/main/CUSTOM_REPOSITORIES.md): MaxPack's icon,
# ps5/icon.svg, as a base64 SVG data URI under the key "maxpack". The release's payloads.json points
# at the committed copy on main (icons_url) and names that key (icon_key).
#
#   ps5/make-icons-json.sh          writes ps5/icons.json
#   ps5/make-icons-json.sh --check  fails when ps5/icons.json is not what icon.svg makes
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
svg=$root/ps5/icon.svg
out=$root/ps5/icons.json
uri="data:image/svg+xml;base64,$(base64 -w0 < "$svg")"
# The manager takes at most 12,288 characters per icon.
(( ${#uri} <= 12288 )) || { echo "make-icons-json.sh: the icon is ${#uri} characters, over 12288" >&2; exit 1; }
json=$(printf '{\n  "icons": {\n    "maxpack": "%s"\n  }\n}' "$uri")

if [[ ${1:-} == --check ]]; then
  [[ -f $out && $(tr -d '\r' < "$out") == "$json" ]] ||
    { echo "make-icons-json.sh: ps5/icons.json is not what ps5/icon.svg makes; run ps5/make-icons-json.sh" >&2; exit 1; }
  echo "ps5/icons.json matches ps5/icon.svg"
else
  printf '%s\n' "$json" > "$out"
  echo "wrote $out (${#uri} characters)"
fi
