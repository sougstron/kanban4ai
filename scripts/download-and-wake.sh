#!/bin/sh
# Run with kanban detach. Keep partial data separate from the final file.
set -u
url=${1:?URL required}
out=${2:?output path required}
seconds=${STALL_SECONDS:-60}
status=0
http=$(curl -fsSL --connect-timeout 15 --speed-limit 1 --speed-time "$seconds" \
    --write-out '%{http_code}' --output "$out.part" -- "$url") || status=$?
case $status in
    0) if mv -- "$out.part" "$out"; then
           reason='Download complete'
       else
           status=1
           reason='Download failed: cannot publish output'
       fi ;;
    5|6|7|52|55|56) reason="Network or connection failure (curl $status)" ;;
    28) if [ "$http" = 000 ]; then
            reason='Network or server timeout before response'
        else
            reason="Download stalled: below 1 byte/s for $seconds seconds"
        fi ;;
    *) reason="Download failed (curl $status, HTTP $http)" ;;
esac
"$KANBAN_CMD" wake "$KANBAN_TASK_ID" --session "$KANBAN_SESSION" --reason "$reason" || exit 1
exit "$status"
