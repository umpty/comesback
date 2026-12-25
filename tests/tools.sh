#!/usr/bin/env bash
set -euo pipefail

# The programs that the tests restore with, in fixed versions.
restic=0.20.0
borg=1.4.5
kopia=0.23.1
sums="
linux-x86_64 0ccd9fa7885074a24603b051e01bf9bd8b5e45d6a1791e9d9887e9e9372107f7 restic_${restic}_linux_amd64.bz2
linux-aarch64 1188daded239bccb5952a01d2ad33e77a0d3dc34f9d9fc1e7fdda618d44938ef restic_${restic}_linux_arm64.bz2
darwin-x86_64 21f0070ef2bc6f3da2e33c070628e3e026e5237ba5fcddb1f9e0e8cabdd809d5 restic_${restic}_darwin_amd64.bz2
darwin-arm64 0962c515acd9fb6937a658e9d8505200f72a6a0c6a2d334c0290b8002377dfb7 restic_${restic}_darwin_arm64.bz2
linux-x86_64 6f8de476db2d6123e887c5ebf8b29e2f5d3f4d67d7ef64acbe5c700d9aef13de borg-linux-glibc235-x86_64-gh.tgz
linux-aarch64 579d977d4eafd5761aee51e4a5bd3c52a5533a4391393d465324f675d14d3bd9 borg-linux-glibc235-arm64-gh.tgz
darwin-x86_64 faf2f367dc712a7e007db1404e1147ccf60b2a2a3a7446da41e0a7619cc1c07d borg-macos-15-x86_64-gh.tgz
darwin-arm64 e2abb149e0c83c28dc43bd18ac3977c1f8b344c986eb67cb7d363893601964ba borg-macos-15-arm64-gh.tgz
linux-x86_64 416d0f84a3dbb321a8b2d8f0997b1a0a6e915babe79ee76fa6e4d2bd1e1c5178 kopia-${kopia}-linux-x64.tar.gz
linux-aarch64 a4ffbc019e0b0f932e2632054e73ec521dc1e80172a00095369c53ecf4e5a6cb kopia-${kopia}-linux-arm64.tar.gz
darwin-x86_64 89dd7160a1266413c73bd0aa92459c5e739fcaed2ba30a4cca30aef179f11042 kopia-${kopia}-macOS-x64.tar.gz
darwin-arm64 19e6ed637221f4dfd46a46e978ec4c509c386b522d746db2cd6762b217478111 kopia-${kopia}-macOS-arm64.tar.gz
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

archive=$(fetch borg "https://github.com/borgbackup/borg/releases/download/$borg")
rm -rf "$tools/borg-dir"
tar -xzf "$archive" -C "$tools"
ln -sf ../borg-dir/borg.exe "$tools/bin/borg"
"$tools/bin/borg" --version

archive=$(fetch kopia "https://github.com/kopia/kopia/releases/download/v$kopia")
tar -xzOf "$archive" "$(basename "$archive" .tar.gz)/kopia" > "$tools/bin/kopia"
chmod +x "$tools/bin/kopia"
"$tools/bin/kopia" --version
