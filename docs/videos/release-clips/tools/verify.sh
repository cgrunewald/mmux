#!/bin/bash
set -eu
cd "$DEST/exports"
for film in mmux-{sonar,parcel,pinboard,skins}.mp4; do
 echo "$film"
 ffprobe -v error -show_entries stream=codec_name,width,height,avg_frame_rate,duration -of csv=p=0 "$film"
 ffmpeg -nostdin -v info -y -i "$film" -vf 'blackdetect=d=.2:pix_th=.035,fps=1/4,scale=410:-2,tile=4x2' -frames:v 1 "$VIDEO_WORK/ed/$film.jpg" -vn -af volumedetect -ac 1 -ar 16000 "$VIDEO_WORK/ed/$film.wav" 2>&1 |grep -E 'black_start|volume:'
 whisper-cli -m "$HOME/Library/Application Support/Splice/models/ggml-base.bin" -f "$VIDEO_WORK/ed/$film.wav" -nt -np -l en 2>/dev/null
 echo
done
