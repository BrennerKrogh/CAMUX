#!/bin/bash
# Builds camux in release mode and wraps the binary in a macOS app bundle.
#
#   scripts/bundle.sh            build camux.app next to the Cargo target directory
#   scripts/bundle.sh --install  also copy it to ~/Applications/camux.app
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

cargo build --release

target_dir="$(cargo metadata --format-version 1 --no-deps |
	python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"
# Keep the bundle next to Cargo's target directory so local overrides apply.
app="$(dirname "$target_dir")/camux.app"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp "$target_dir/release/camux" "$app/Contents/MacOS/camux"
cp "$root/bundle/Info.plist" "$app/Contents/Info.plist"
codesign --force --sign - "$app"
echo "Built $app"

if [[ "${1:-}" == "--install" ]]; then
	installed="$HOME/Applications/camux.app"
	mkdir -p "$HOME/Applications"
	rm -rf "$installed"
	ditto "$app" "$installed"
	echo "Installed $installed"
fi
