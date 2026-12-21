#!/bin/sh
# Exercise the actual process transport without an account or network.
set -eu
while [ "$#" -gt 2 ]; do shift; done
case "$1:$(cat)" in
  --session-id:first) text=one ;;
  --resume:second) text=two ;;
  *) exit 1 ;;
esac
printf '{"type":"system","subtype":"init","session_id":"%s","tools":[]}\n' "$2"
printf '{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"%s"}}}\n' "$text"
printf '{"type":"result","subtype":"success","is_error":false,"result":"%s"}\n' "$text"
