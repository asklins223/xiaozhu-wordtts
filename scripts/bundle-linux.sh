#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
if [[ "${WORDTTS_SKIP_BUNDLE_CHECKS:-0}" != "1" ]]; then
    cargo test --locked -p wordtts-protocol --test architecture
fi
cargo build --locked --workspace --release
build_dir="$(cd -- "${CARGO_TARGET_DIR:-target}/release" && pwd)"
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
scratch="$(mktemp -d)"
trap 'rm -rf -- "$scratch"' EXIT
if ! squashfs="$(command -v mksquashfs)"; then
    printf '%s\n' "未找到 mksquashfs，请安装 squashfs-tools" >&2
    exit 1
fi
# Velopack 1.2 accepts gzip/xz in its CLI, while its AppImage runtime reads gzip/zstd.
ln -s "$PWD/scripts/appimage/mksquashfs.sh" "$scratch/mksquashfs"
WORDTTS_MKSQUASHFS="$squashfs" PATH="$scratch:$PATH" \
    vpk pack -u XiaozhuWordTTS -v "$version" --packTitle "小猪 WordTTS" --packAuthors xiaozhu \
    -p "$bundle_dir" -o "$releases" -c linux -e wordtts-desktop --icon "$bundle_dir/wordtts.png" \
    --compression gzip
(
    cd "$scratch"
    "$releases/XiaozhuWordTTS.AppImage" --appimage-extract >/dev/null
    cmp "$bundle_dir/wordtts-desktop" squashfs-root/usr/bin/wordtts-desktop
    cmp "$bundle_dir/wordtts-server" squashfs-root/usr/bin/wordtts-server
)
printf '\n%s\n' "$releases"
