#!/usr/bin/env bash
# Writes the release's catalog for ps5-payload-manager (a custom repository; schema:
# https://github.com/itsPLK/ps5-payload-manager/blob/main/CUSTOM_REPOSITORIES.md): one payload,
# this release's maxpack.elf, with its SHA-256, so the manager can install and update it.
#
#   ps5/make-payloads-json.sh maxpack.elf [payloads.json]
#
# The release job uploads the result as `payloads.json`; GitHub serves the latest published
# release's copy at a fixed address, which is the one to add to the manager:
#
#   https://github.com/DeLFuS77/maxpack-ps5/releases/latest/download/payloads.json
#
# The version is Cargo.toml's (the release job checks the tag against it) and the ELF must be
# named maxpack.elf, the release asset. Env: GITHUB_REPOSITORY (default DeLFuS77/maxpack-ps5)
# names the repository the download URL points into; PAYLOADS_DATE (default: today, UTC) is
# `last_update`. Ported from the upstream project's 0.3.2.
#
# `filename` is the name the manager saves the payload under; the release asset has the same
# stable name, so an autoload entry keeps working across updates, and `url` names this release's.
# The values are all produced here (digits, hex, fixed text), so the JSON is written with printf
# and needs no jq; the check below parses it back. The icon is in ps5/icons.json on main
# (ps5/make-icons-json.sh), named by `icons_url` and `icon_key`.
set -euo pipefail

# Paths are the caller's: only Cargo.toml is read from the repository root.
root=$(cd "$(dirname "$0")/.." && pwd)

[[ $# -ge 1 && $# -le 2 ]] || { echo "usage: $0 <maxpack.elf> [output.json]" >&2; exit 2; }
elf=$1
out=${2:-payloads.json}

version=$(tr -d '\r' < "$root/Cargo.toml" | sed -n 's/^version = "\(.*\)"$/\1/p' | head -n1)
[[ -n $version ]] || { echo "make-payloads-json.sh: no version in Cargo.toml" >&2; exit 1; }
# X.Y.Z, or a pre-release (X.Y.Z-beta.1): latest/download never serves a pre-release's copy
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] ||
  { echo "make-payloads-json.sh: version '$version' is not X.Y.Z or X.Y.Z-pre" >&2; exit 1; }
[[ -f $elf ]] || { echo "make-payloads-json.sh: $elf is not a file" >&2; exit 1; }
asset=maxpack.elf
[[ $(basename "$elf") == "$asset" ]] ||
  { echo "make-payloads-json.sh: $elf is not named $asset" >&2; exit 1; }

repo=${GITHUB_REPOSITORY:-DeLFuS77/maxpack-ps5}
[[ $repo =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ ]] ||
  { echo "make-payloads-json.sh: odd repository '$repo'" >&2; exit 1; }
date=${PAYLOADS_DATE:-$(date -u +%F)}
[[ $date =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]] ||
  { echo "make-payloads-json.sh: PAYLOADS_DATE '$date' is not YYYY-MM-DD" >&2; exit 1; }
sha=$(sha256sum -- "$elf" | cut -d' ' -f1)
[[ $sha =~ ^[0-9a-f]{64}$ ]] || { echo "make-payloads-json.sh: no SHA-256 for $elf" >&2; exit 1; }

printf '%s\n' \
  '{' \
  '  "name": "MaxPack",' \
  '  "icons_url": "https://raw.githubusercontent.com/DeLFuS77/maxpack-ps5/main/ps5/icons.json",' \
  '  "payloads": [' \
  '    {' \
  '      "id": "maxpack",' \
  '      "name": "MaxPack",' \
  '      "filename": "maxpack.elf",' \
  "      \"url\": \"https://github.com/$repo/releases/download/v$version/$asset\"," \
  "      \"version\": \"v$version\"," \
  "      \"last_update\": \"$date\"," \
  '      "description": "Plays PS5 games from the internal SSD and USB drives without installing them (debug FPKG .pkg files, game folders and MaxPack .p5z files), and installs them. The web UI opens on port 8095.",' \
  '      "category": "Utilities & Tools",' \
  "      \"checksum\": \"$sha\"," \
  '      "author": "DeLFuS77",' \
  "      \"source\": \"https://github.com/$repo\"," \
  "      \"details_url\": \"https://github.com/$repo#readme\"," \
  '      "icon_key": "maxpack"' \
  '    }' \
  '  ]' \
  '}' > "$out"

# Check what was written: it parses, every field the schema requires is there, the checksum is 64
# hex characters and the URL names the asset this ELF is.
if command -v jq > /dev/null; then
  jq -e --arg sha "$sha" --arg asset "$asset" '
    (.payloads | length == 1) and (.icons_url | startswith("https://"))
    and .payloads[0].icon_key == "maxpack"
    and (.payloads[0] | .name != "" and (.filename | endswith(".elf"))
        and (.url | startswith("https://") and endswith("/" + $asset))
        and .checksum == $sha and (.checksum | test("^[0-9a-f]{64}$")))' "$out" > /dev/null ||
    { echo "make-payloads-json.sh: $out does not check out" >&2; exit 1; }
else
  python3 -I - "$out" "$sha" "$asset" << 'EOF'
import json, re, sys
path, sha, asset = sys.argv[1:]
doc = json.load(open(path, encoding="utf-8"))
(p,) = doc["payloads"]
assert doc["icons_url"].startswith("https://") and p["icon_key"] == "maxpack", doc
assert p["name"] and p["filename"].endswith(".elf"), p
assert p["url"].startswith("https://") and p["url"].endswith("/" + asset), p["url"]
assert p["checksum"] == sha and re.fullmatch("[0-9a-f]{64}", sha), p["checksum"]
EOF
fi
echo "wrote $out: $asset, sha256 $sha"
