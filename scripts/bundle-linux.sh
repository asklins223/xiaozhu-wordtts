#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
if [[ "${WORDTTS_SKIP_BUNDLE_CHECKS:-0}" != "1" ]]; then
    cargo test --locked -p wordtts-protocol --test architecture
fi
cargo build --locked --workspace --release
build_dir="${CARGO_TARGET_DIR:-target}/release"
bundle_dir="$build_dir/xiaozhu-wordtts-linux"
rm -rf "$bundle_dir"
mkdir -p "$bundle_dir"
cp "$build_dir/wordtts-desktop" "$build_dir/wordtts-server" "$bundle_dir/"
cp LICENSE "$bundle_dir/LICENSE.txt"
cp crates/desktop/assets/brand.png "$bundle_dir/wordtts.png"
cp scripts/install-linux.sh "$bundle_dir/install-linux.sh"
chmod +x "$bundle_dir/install-linux.sh"
cat > "$bundle_dir/wordtts.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=WordTTS
Comment=Native Rust + GPUI reading and speech workspace
Exec=wordtts-desktop
Icon=wordtts.png
Terminal=false
Categories=Education;Utility;
EOF
chmod +x "$bundle_dir/wordtts-desktop" "$bundle_dir/wordtts-server" "$bundle_dir/wordtts.desktop"
version="$(cargo pkgid -p wordtts-desktop)"
version="${version##*@}"
archive="$build_dir/xiaozhu-wordtts-$version-linux-$(uname -m).tar.gz"
tar -C "$build_dir" -czf "$archive" "$(basename "$bundle_dir")"
printf '%s\n' "$archive"
