#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
if [[ "$(uname -s)" != "Darwin" ]]; then
    printf '%s\n' "此打包脚本需在 macOS 运行" >&2
    exit 1
fi

if [[ "${WORDTTS_SKIP_BUNDLE_CHECKS:-0}" != "1" ]]; then
    cargo test --locked -p wordtts-protocol --test architecture
fi
cargo build --locked --workspace --release
build_dir="$(cd -- "${CARGO_TARGET_DIR:-target}/release" && pwd)"
app_dir="$build_dir/Xiaozhu WordTTS.app"
stage_dir="$(mktemp -d "$build_dir/.wordtts-bundle.XXXXXX")"
staged_app="$stage_dir/Xiaozhu WordTTS.app"
previous_app="$stage_dir/previous.app"
finish() {
    if [[ -e "$previous_app" && ! -e "$app_dir" ]]; then
        mv -- "$previous_app" "$app_dir" || return
    fi
    rm -rf -- "$stage_dir"
}
trap finish EXIT
mkdir -p "$staged_app/Contents/MacOS" "$staged_app/Contents/Resources"
cp "$build_dir/wordtts-desktop" "$build_dir/wordtts-server" "$staged_app/Contents/MacOS/"
cp crates/desktop/assets/Info.plist "$staged_app/Contents/"
cp LICENSE "$staged_app/Contents/Resources/LICENSE.txt"
cp crates/server/assets/fonts/NotoSansCJK-OFL.txt "$staged_app/Contents/Resources/"
version="$(cargo pkgid -p wordtts-desktop)"
version="${version##*@}"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $version" "$staged_app/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $version" "$staged_app/Contents/Info.plist"

iconset="$stage_dir/WordTTS.iconset"
mkdir "$iconset"
for point_size in 16 32 128 256 512; do
    sips -z "$point_size" "$point_size" crates/desktop/assets/brand.png \
        --out "$iconset/icon_${point_size}x${point_size}.png" >/dev/null
    pixels=$((point_size * 2))
    sips -z "$pixels" "$pixels" crates/desktop/assets/brand.png \
        --out "$iconset/icon_${point_size}x${point_size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$staged_app/Contents/Resources/WordTTS.icns"
codesign --force --sign - "$staged_app/Contents/MacOS/wordtts-server"
codesign --force --sign - "$staged_app"
codesign --verify --deep --strict "$staged_app"

if ! command -v vpk >/dev/null 2>&1; then
    printf '%s\n' "未找到 vpk，请先安装：dotnet tool install --global vpk" >&2
    exit 1
fi
releases_dir="$build_dir/Releases"
pack_dir="$stage_dir/pack"
mkdir -p "$pack_dir"
mv -- "$staged_app" "$pack_dir/"
vpk pack -u XiaozhuWordTTS -v "$version" --packTitle "小猪 WordTTS" --packAuthors xiaozhu \
    -p "$pack_dir/Xiaozhu WordTTS.app" -e wordtts-desktop -o "$releases_dir" -c osx
if [[ -e "$app_dir" ]]; then
    mv -- "$app_dir" "$previous_app"
fi
mv -- "$pack_dir/Xiaozhu WordTTS.app" "$app_dir"
printf '\n%s\n' "$releases_dir"
