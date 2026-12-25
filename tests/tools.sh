#!/usr/bin/env bash
set -euo pipefail

# The programs that the tests restore with, in fixed versions.
restic=0.20.0
sums="
linux-x86_64 0ccd9fa7885074a24603b051e01bf9bd8b5e45d6a1791e9d9887e9e9372107f7 restic_${restic}_linux_amd64.bz2
linux-aarch64 1188daded239bccb5952a01d2ad33e77a0d3dc34f9d9fc1e7fdda618d44938ef restic_${restic}_linux_arm64.bz2
darwin-x86_64 21f0070ef2bc6f3da2e33c070628e3e026e5237ba5fcddb1f9e0e8cabdd809d5 restic_${restic}_darwin_amd64.bz2
darwin-arm64 0962c515acd9fb6937a658e9d8505200f72a6a0c6a2d334c0290b8002377dfb7 restic_${restic}_darwin_arm64.bz2
"

cd "$(dirname "$0")/.."
tools=target/tools
system=$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)

fetch() {
  local sum file
  read -r sum file < <(awk -v host="$system" -v program="$1" '$1 == host && index($3, program) == 1 { print $2, $3 }' <<< "$sums")
  mkdir -p "$tools"
  if ! [ -f "$tools/$file" ]; then
    curl -fsSL --retry 3 -o "$tools/$file.part" "$2/$file"
    echo "$sum  $tools/$file.part" | shasum -a 256 --check --quiet
    mv "$tools/$file.part" "$tools/$file"
  fi
  echo "$tools/$file"
}

mkdir -p "$tools/bin"
archive=$(fetch restic "https://github.com/restic/restic/releases/download/v$restic")
bunzip2 --stdout "$archive" > "$tools/bin/restic"
chmod +x "$tools/bin/restic"
"$tools/bin/restic" version
