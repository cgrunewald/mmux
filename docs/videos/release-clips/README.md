# mmux field series

Four short films from the v0.5.1 Mac build and the example bundles at `d650df8`. Each has five beats, an opening, an end card, English captions, a local synthetic voice and a five-part score. Each saved Splice project embeds the takes it uses, generated scenes, score and narration. The website serves fast-start copies of the exports with selectable caption tracks.

| Film | How it was made | Watch | Run notes |
| --- | --- | --- | --- |
| [Pinboard](mmux-pinboard/scenario.md) | An MCP write on devbox-7, a human edit on the Mac and a confirming read from atlas | [34 s](../../../site/public/media/pinboard.mp4) | [Checks](mmux-pinboard/runs/2026-12-12-local.md) |
| [Sonar](mmux-sonar/scenario.md) | Five probes, live round trips, a sweep | [34 s](../../../site/public/media/sonar.mp4) | [Checks](mmux-sonar/runs/2026-12-12-local.md) |
| [Parcel](mmux-parcel/scenario.md) | A remote image moves into a shared inbox | [34 s](../../../site/public/media/parcel.mp4) | [Checks](mmux-parcel/runs/2026-12-12-local.md) |
| [Three skins](mmux-skins/scenario.md) | Atlas, Proof and Orbit in the native Mac renderer | [34 s](../../../site/public/media/skins.mp4) | [Checks](mmux-skins/runs/2026-12-12-local.md) |

## Signal edition · 13 December 2026

The current website uses new Splice projects under `~/Movies/Splice/videos/release-clips/signal/`. They reuse the original takes, narration and score arrangements. The earlier projects and run logs remain available. The new title and end cards, frame lighting and gallery posters use the color placement of `app/Resources/brand/icon.svg`. The four web files are fast-start versions of the new exports.

## Production plan

Audience: developers who work across machines. Each film shows the result, a deliberate action and its observable payoff. The [edit list](tools/films.json) is the common source of timing, narration and acceptance checks. Scripts and transcripts in each folder describe the finished cut. The Signal edition uses the actual mmux icon with Manrope, Geist Mono, the three pane lights in blue, amber and green, a graphite background and one slow push. Original product colors are preserved inside the captured window. The edit follows the Bufo Bot v4 approach. No third-party footage is used.

## Rebuild in a fresh workspace

Use Node 22.18+, the repository's Rust toolchain, Chrome, agent-browser 0.43.0, Python, librsvg, FFmpeg, Whisper CLI and Splice 0.5.1. The voice generation step additionally needs mlx-audio, NumPy, SoundFile and the stock Qwen3 TTS 0.6B CustomVoice model. Playback and editing of the embedded projects require only Splice.

1. Set `DEST` to a new local working folder, `VIDEO_WORK` to its `mmux-studio` subdirectory and `TOOLS` to this folder’s absolute `tools` path. Create `$DEST/exports` and `$VIDEO_WORK/{raw,vo,assets,ed}`. Use a new take number for new recordings. Keep all raw takes outside the repository.
2. In Splice create four empty projects named `mmux-<name>-signal.splice`, where name is pinboard, sonar, parcel or skins. For a new edition update the matching project suffix in `plan.py` and `edit.py` first. Run `python3 "$TOOLS/plan.py"` once. The helper verifies a blank project before setting canvas and beats. Every editor command uses the named project.
3. From the repo root build `cargo build -p mmux-fakefleet --example showcase`. Run `python3 "$TOOLS/proofs.py"` to generate four original art prints. Then run `node "$TOOLS/take.mjs" <name> <take>` separately for the three apps. Select the final take number in `frame.py`. The temporary local adapter serves the app's HTML and JavaScript, forwards Mac requests and reads actual blob bytes. It relies on the panels’ polling fallback. The recordings show the web panel surface alone. Separate native tests validate the WebKit bridge.
4. For skins, use the repository's macOS test VM with an isolated copy of the built app, a herdr home containing the three installed bundles in `home/`, the sample workspace in `scene.json` and `tools/skins.sh` in `scripts/`. Run `scripts/vm-run.sh 'bash scripts/skins.sh'`. Copy the three subfolders under `docs/img/raw/` to `$VIDEO_WORK/raw/`. The timestamp log determines the duration of each captured frame.
5. Run `python3 "$TOOLS/voice.py"` and `bash "$TOOLS/check-audio.sh"`. Rerender individual lines with a new `RETAKE` seed and the line names as arguments. For this edition the second readings of skins-1, skins-4, parcel-2 and parcel-4 used 22. Whisper checked all 20 lines. The subtitles spell technical names and homophones from the script.
6. Run `python3 "$TOOLS/frame.py" skins pinboard sonar parcel`. FFmpeg lays the recorded material on the matte at its original speed. Run `python3 "$TOOLS/edit.py" <name>` for each blank timeline. That step uses Splice for assembling the timeline, animated titles, a keyframed camera move, captions, narration placement and the original score. Inspect the frames in `ed`, then run `python3 "$TOOLS/publish-cut.py" <name>` to save and export locally. No project database is edited directly.
7. Run `bash "$TOOLS/verify.sh"` and review the exported frames, levels, duration and transcripts. Raw takes and edit intermediates for this edition are in `~/Movies/Splice/videos/release-clips/mmux-studio`. The web encodes use `ffmpeg -i <export> -c copy -movflags +faststart <name>.mp4`.
