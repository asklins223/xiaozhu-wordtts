#!/usr/bin/env bash
set -euo pipefail

tag=${1:?缺少发布 tag}
shift
(( $# > 0 ))

release=$(gh release view "$tag" --json isDraft,assets)
draft=$(jq -er '.isDraft | tostring' <<< "$release")
declare -a uploads=() names=() digests=()
for file in "$@"; do
    test -s "$file"
    name=${file##*/}
    digest=$(node --input-type=module -e '
        import { createHash } from "node:crypto";
        import { createReadStream } from "node:fs";
        const hash = createHash("sha256");
        for await (const chunk of createReadStream(process.argv[1])) hash.update(chunk);
        console.log("sha256:" + hash.digest("hex"));
    ' "$file")
    names+=("$name")
    digests+=("$digest")
    if jq -e --arg name "$name" --arg digest "$digest" '
        any(.assets[]; .name == $name and .state == "uploaded" and .digest == $digest)
    ' <<< "$release" >/dev/null; then
        continue
    fi
    if [[ "$draft" != true ]]; then
        echo "已发布版本的安装包与本次构建不一致：$name" >&2
        exit 1
    fi
    uploads+=("$file")
done

if (( ${#uploads[@]} > 0 )); then
    gh release upload "$tag" --clobber "${uploads[@]}"
    release=$(gh release view "$tag" --json isDraft,assets)
fi
for index in "${!names[@]}"; do
    jq -e --arg name "${names[index]}" --arg digest "${digests[index]}" '
        any(.assets[]; .name == $name and .state == "uploaded" and .digest == $digest)
    ' <<< "$release" >/dev/null
done
