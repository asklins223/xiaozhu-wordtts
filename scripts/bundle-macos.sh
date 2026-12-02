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
arch="$(uname -m)"
if [[ "$arch" == "arm64" ]]; then
    arch="aarch64"
fi
archive_name="xiaozhu-wordtts-$version-macos-$arch.zip"
ditto -c -k --sequesterRsrc --keepParent "$staged_app" "$stage_dir/$archive_name"
unzip -tq "$stage_dir/$archive_name"
(
    cd "$stage_dir"
    shasum -a 256 "$archive_name" > "$archive_name.sha256"
)
if [[ -e "$app_dir" ]]; then
    mv -- "$app_dir" "$previous_app"
fi
mv -- "$staged_app" "$app_dir"
mv -f -- "$stage_dir/$archive_name" "$stage_dir/$archive_name.sha256" "$build_dir/"
printf '\n%s\n' "$build_dir/$archive_name"
