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
host_arch="$(uname -m)"
target="${WORDTTS_MACOS_TARGET:-}"
if [[ -z "$target" && "$host_arch" != "arm64" ]]; then
    target="aarch64-apple-darwin"
fi
target_root="${CARGO_TARGET_DIR:-target}"
mkdir -p "$target_root/release"
if [[ -n "$target" ]]; then
    cargo build --locked -p wordtts-desktop -p wordtts-server --release --target "$target"
    bin_dir="$(cd -- "$target_root/$target/release" && pwd)"
else
    cargo build --locked -p wordtts-desktop -p wordtts-server --release
    bin_dir="$(cd -- "$target_root/release" && pwd)"
fi
build_dir="$(cd -- "$target_root/release" && pwd)"
app_dir="$build_dir/Xiaozhu WordTTS.app"
releases_dir="$build_dir/Releases"
stage_dir="$(mktemp -d "$build_dir/.wordtts-bundle.XXXXXX")"
staged_app="$stage_dir/Xiaozhu WordTTS.app"
staged_releases="$stage_dir/Releases"
previous_app="$stage_dir/previous.app"
previous_releases="$stage_dir/previous-releases"
finish() {
    if [[ -e "$previous_app" && ! -e "$app_dir" ]]; then
        mv -- "$previous_app" "$app_dir" || return
    fi
    if [[ -e "$previous_releases" && ! -e "$releases_dir" ]]; then
        mv -- "$previous_releases" "$releases_dir" || return
    fi
    rm -rf -- "$stage_dir"
}
trap finish EXIT
mkdir -p "$staged_app/Contents/MacOS" "$staged_app/Contents/Resources"
cp "$bin_dir/wordtts-desktop" "$bin_dir/wordtts-server" "$staged_app/Contents/MacOS/"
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
pack_dir="$stage_dir/pack"
mkdir "$pack_dir" "$staged_releases"
mv -- "$staged_app" "$pack_dir/"
if [[ -d "$releases_dir" ]]; then
    ditto "$releases_dir" "$staged_releases"
fi
vpk_runtime="osx-arm64"
expected_arch="arm64"
if [[ "$target" == "x86_64-apple-darwin" ]]; then
    vpk_runtime="osx-x64"
    expected_arch="x86_64"
fi
vpk --yes pack -u XiaozhuWordTTS -v "$version" --packTitle "小猪 WordTTS" --packAuthors xiaozhu \
    -p "$pack_dir/Xiaozhu WordTTS.app" -e wordtts-desktop -o "$staged_releases" -c osx -r "$vpk_runtime" --noInst

# Keep the application name used by earlier pkg releases so Finder can replace it.
image_dir="$stage_dir/image"
mkdir "$image_dir"
ditto -x -k "$staged_releases/XiaozhuWordTTS-osx-Portable.zip" "$image_dir"
image_app="$image_dir/小猪 WordTTS.app"
for binary in \
    "$image_app/Contents/MacOS/wordtts-desktop" \
    "$image_app/Contents/MacOS/wordtts-server" \
    "$image_app/Contents/MacOS/UpdateMac"; do
    test -x "$binary"
    lipo -archs "$binary" | grep -qw "$expected_arch"
done
# Velopack adds UpdateMac and the version manifest after the initial signature.
codesign --force --sign - "$image_app/Contents/MacOS/UpdateMac"
codesign --force --sign - "$image_app"
codesign --verify --deep --strict "$image_app"
ln -s /Applications "$image_dir/Applications"
image="$staged_releases/XiaozhuWordTTS-osx-Setup.dmg"
hdiutil create -quiet -fs HFS+ -format UDZO -volname "小猪 WordTTS" \
    -ov -srcfolder "$image_dir" "$image"
hdiutil verify -quiet "$image"

if [[ -e "$app_dir" ]]; then
    mv -- "$app_dir" "$previous_app"
fi
mv -- "$image_app" "$app_dir"
if [[ -e "$releases_dir" ]]; then
    mv -- "$releases_dir" "$previous_releases"
fi
mv -- "$staged_releases" "$releases_dir"
printf '\n%s\n' "$releases_dir"
