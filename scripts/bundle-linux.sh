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
cp crates/server/assets/fonts/NotoSansCJK-OFL.txt "$bundle_dir/"
cp crates/desktop/assets/brand.png "$bundle_dir/wordtts.png"
version="$(cargo pkgid -p wordtts-desktop)"
version="${version##*@}"
if ! command -v vpk >/dev/null 2>&1; then
    printf '%s\n' "未找到 vpk，请先安装：dotnet tool install --global vpk" >&2
    exit 1
fi
releases="$build_dir/Releases"
vpk pack -u XiaozhuWordTTS -v "$version" --packTitle "小猪 WordTTS" --packAuthors xiaozhu \
    -p "$bundle_dir" -o "$releases" -c linux -e wordtts-desktop --icon "$bundle_dir/wordtts.png"
printf '\n%s\n' "$releases"
