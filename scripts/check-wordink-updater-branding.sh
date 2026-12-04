#!/bin/sh
set -eu
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
file="$root/apps/desktop/src/updater/linux.rs"
if grep -nE 'version_dir\.join\("hex"\)|current\.join\("hex"\)|const EXEC: &str = "hex"|the prepared Hex update' "$file"; then
  echo 'Linux updates must activate the WordInk executable and use WordInk branding.' >&2
  exit 1
fi
grep -Fq 'const EXEC: &str = "wordink";' "$file"
