#!/bin/bash
set -e
cd "$VIDEO_WORK/vo"
for f in *.wav; do
 ffmpeg -v error -y -i "$f" -ar 16000 -ac 1 ../ed/audio16.wav
 echo "$f"
 whisper-cli -m "$HOME/Library/Application Support/Splice/models/ggml-base.bin" -f ../ed/audio16.wav -nt -np -l en 2>/dev/null
 echo
done
