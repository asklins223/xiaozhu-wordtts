#!/usr/bin/env bash
set -euo pipefail

artifacts=${1:?缺少待发布的更新目录}
scripts=$(cd -- "$(dirname -- "$0")" && pwd)
product=xiaozhu-wordtts
origin="https://103.106.191.159/asklins223/$product"
host=root@103.106.191.159
tag=${GITHUB_REF_NAME:?缺少发布 tag}
version=$(jq -er '.version | strings' "$artifacts/release.json")
base=$(jq -er 'if .baseVersion == null then "" else .baseVersion | strings end' "$artifacts/release.json")
[[ "$tag" == "v$version" ]]

fetch() {
    curl -fsS --retry 3 --max-time 20 -H 'Cache-Control: no-cache' "$origin/$1"
}

current_version() {
    fetch release.json | jq -er 'select(has("version")) | if .version == null then "" else .version | strings end'
}

verify_activation() {
    fetch release.json | jq -e --arg version "$version" '
        .version == $version
        and .downloads.macos.name == "XiaozhuWordTTS-osx-Setup.dmg"
        and .downloads.windows.name == "XiaozhuWordTTS-win-Setup.exe"
        and .downloads.linux.name == "XiaozhuWordTTS.AppImage"
    ' >/dev/null
    fetch releases.win.json | jq -e --arg version "$version" '
        any(.Assets[]; .Type == "Full" and .Version == $version)
    ' >/dev/null
    echo "线上版本及三个安装包已核验：$tag"
}

check_release_candidate() {
    local active order
    active=$(current_version)
    order=$(node "$scripts/compare-release-versions.mjs" "$version" "$active")
    case "$order" in
        -1) echo "线上已有较新版本 v${active}，跳过 $tag 的激活。"; exit 0 ;;
        0) verify_activation; exit 0 ;;
    esac
    if [[ -n "$base" && "$base" != "$active" ]]; then
        echo "Windows 增量包基线为 v${base}，当前线上版本为 v${active}，请按当前版本重新构建。" >&2
        exit 1
    fi
}

check_release_candidate

: "${UPDATE_SERVER_SSH_KEY:?缺少更新服务器 SSH 密钥}"
: "${UPDATE_SERVER_KNOWN_HOSTS:?缺少更新服务器主机密钥}"
stage="$tag-${GITHUB_RUN_ID:?}-${GITHUB_RUN_ATTEMPT:?}"
[[ "$stage" =~ ^v[0-9A-Za-z.-]+-[0-9]+-[0-9]+$ ]]
directory="/var/lib/wordtts-updates/$product/incoming/$stage"
credentials=$(mktemp -d)
trap 'rm -rf "$credentials"' EXIT
printf '%s\n' "$UPDATE_SERVER_SSH_KEY" > "$credentials/key"
printf '%s\n' "$UPDATE_SERVER_KNOWN_HOSTS" > "$credentials/known_hosts"
chmod 600 "$credentials/key"
options=(-o Port=11587 -i "$credentials/key" -o BatchMode=yes -o IdentitiesOnly=yes
    -o StrictHostKeyChecking=yes -o "UserKnownHostsFile=$credentials/known_hosts" -o ConnectTimeout=15)
# shellcheck disable=SC2029
ssh "${options[@]}" "$host" "install -d -m 0755 '$directory'"
scp "${options[@]}" "$artifacts"/* "$host:$directory/"

check_release_candidate
# shellcheck disable=SC2029
ssh "${options[@]}" "$host" \
    "docker exec wordtts-update-server node /app/cli.js publish '$product' '$tag' '$stage' && docker exec wordtts-update-server node /app/cli.js activate '$product' '$tag'"
verify_activation
