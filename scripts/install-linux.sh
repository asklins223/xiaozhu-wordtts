#!/bin/sh
set -eu

bundle_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
data_home=${XDG_DATA_HOME:-"$HOME/.local/share"}
install_dir="$data_home/xiaozhu-wordtts"
applications="$data_home/applications"
mkdir -p "$install_dir" "$applications"
install -m 755 "$bundle_dir/wordtts-desktop" "$bundle_dir/wordtts-server" "$install_dir/"
install -m 644 "$bundle_dir/LICENSE.txt" "$bundle_dir/wordtts.png" "$install_dir/"

cat > "$applications/wordtts.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=WordTTS
Comment=Native Rust + GPUI reading and speech workspace
Exec="$install_dir/wordtts-desktop"
TryExec="$install_dir/wordtts-desktop"
Icon="$install_dir/wordtts.png"
Terminal=false
Categories=Education;Utility;
StartupWMClass=wordtts-desktop
EOF
chmod 644 "$applications/wordtts.desktop"
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$applications"
fi
printf '已安装到 %s\n' "$install_dir"

runtime_gaps() {
    gaps=
    if command -v ldconfig >/dev/null 2>&1; then
        for library in \
            libasound.so.2 \
            libxkbcommon.so.0 \
            libxkbcommon-x11.so.0 \
            libwayland-client.so.0 \
            libvulkan.so.1 \
            libfontconfig.so.1 \
            libstdc++.so.6; do
            if ! ldconfig -p 2>/dev/null | grep -Fq -- "$library"; then
                gaps="$gaps $library"
            fi
        done
    fi
    printf '%s' "$gaps"
}

gaps=$(runtime_gaps)
if [ -n "$gaps" ]; then
    printf '警告：缺少运行库%s\n' "$gaps" >&2
    printf 'Debian/Ubuntu 可安装：libasound2（或 libasound2t64）、libxkbcommon0、libxkbcommon-x11-0、libwayland-client0、libvulkan1、libfontconfig1、libstdc++6\n' >&2
fi
