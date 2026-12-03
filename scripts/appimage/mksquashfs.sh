#!/usr/bin/env bash
set -euo pipefail

args=("$@")
for ((index = 0; index < ${#args[@]} - 1; index++)); do
    if [[ "${args[index]}" == -comp && "${args[index + 1]}" == gzip ]]; then
        args[index + 1]=zstd
        exec "$WORDTTS_MKSQUASHFS" "${args[@]}" -Xcompression-level 19
    fi
done
exec "$WORDTTS_MKSQUASHFS" "$@"
