#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
dir=runs/replay
mkdir -p "$dir"
cp example/{events.jsonl,request.aiff,reply-1.wav,reply-2.wav} "$dir/"
ffmpeg -loglevel error -y -i "$dir/request.aiff" -i "$dir/reply-1.wav" -i "$dir/reply-2.wav" -filter_complex '[0:a]aresample=24000,volume=-4dB,adelay=790[a];[1:a]adelay=10042[b];[2:a]adelay=15629[c];[a][b][c]amix=inputs=3:normalize=0,apad=whole_dur=21' -f s16le -ar 24000 -ac 1 "$dir/audio.pcm"
swiftc -O replay.swift -o "$dir/render"
if [[ "${1:-}" == preview ]]; then
  "$dir/render" "$dir" preview
  for f in "$dir"/frame-*.png; do ffmpeg -v error -y -i "$f" -vf scale=960:-2 "$f.jpg"; done
else
  "$dir/render" "$dir" | ffmpeg -loglevel error -y -f rawvideo -pix_fmt bgra -s 1600x900 -r 24 -i - -f s16le -ar 24000 -ac 1 -i "$dir/audio.pcm" -c:v libx264 -crf 16 -preset veryfast -pix_fmt yuv420p -c:a aac -b:a 128k -movflags +faststart "$dir/meissa.mp4"
fi
