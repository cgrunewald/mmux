# mmux field series

Five short films. The current cuts are the live edition below. The first edition used the v0.5.1 Mac build and the example bundles at `d650df8`. Each had five beats, an opening, an end card, English captions, a local synthetic voice and a five-part score. Each saved Splice project embeds the takes it uses, generated scenes, score and narration. The website serves fast-start copies of the exports with selectable caption tracks.

| Film | How it was made | Watch | Run notes |
| --- | --- | --- | --- |
| [Pinboard](mmux-pinboard/scenario.md) | A write from a devbox-7 shell, a human edit on the Mac and a read back on devbox-7 | [35 s](../../../site/public/media/pinboard.mp4) | [Checks](mmux-pinboard/runs/2026-12-12-local.md) |
| [Sonar](mmux-sonar/scenario.md) | devbox-7 joins, its probe reports, a sweep | [40 s](../../../site/public/media/sonar.mp4) | [Checks](mmux-sonar/runs/2026-12-12-local.md) |
| [Parcel](mmux-parcel/scenario.md) | A render from devbox-7 lands in the inbox with a matching digest | [30 s](../../../site/public/media/parcel.mp4) | [Checks](mmux-parcel/runs/2026-12-12-local.md) |
| [Three skins](mmux-skins/scenario.md) | Atlas, Proof and Orbit in the native Mac renderer | [34 s](../../../site/public/media/skins.mp4) | [Checks](mmux-skins/runs/2026-12-12-local.md) |
| Projects | devbox-7 is turned on for a project; an agent started there journals into it; the overview | [51 s](../../../site/public/media/projects.mp4) | Live edition, below |

## Live edition · 15 December 2026

The website's films have no narration. Pinboard, Sonar and Parcel were reshot as live screen recordings of the real mmux app: each mini app is installed for real and opened in a web pane next to a terminal. The earlier cuts showed the web panel alone behind a temporary adapter, so nothing on screen proved the app was running.

- **The fleet:** one `mmux daemon serve` per machine, each with its own HOME, in the macOS test VM. The machines are mac (the app's own daemon), atlas, omarchy, beads-hub and devbox-7. The others sit behind command connectors, as ssh hosts would.
- **The input:** every click and keystroke is real macOS input sent through `mmux-ctl --os`. The status bar's "film is driving" and the cursor's "film" tag are mmux's own indicator for an automation client.
- **The captions:** each step is labelled under the window, naming the machine it happens on. The caption tracks carry the same text.

| Film | What it shows |
| --- | --- |
| Pinboard | A devbox-7 shell adds a task for @maya with `pin.mjs`. On the Mac it is filtered, completed and moved. devbox-7 reads the new state back. |
| Sonar | Four probes report to the station on beads-hub. The Mac enrolls devbox-7 and installs again. devbox-7's probe appears on the map, then sweeps. |
| Parcel | devbox-7 copies a PNG into Parcel's outbox. The Mac opens the new proof and its content ID. `shasum` on devbox-7 prints the same digest. |
| Skins | The Signal edition's framed recording without its voice and captions. |
| Projects (17 December) | The project page beside a devbox-7 shell turns devbox-7 on for projects and points it at Checkout v2. An agent started from the page (fake-claude, a scripted stand-in for Claude Code, named so in the captions) reads the brief and calls the project tools: an update, a todo done and one added, a follow-up, a status. Back on the project's tab they are all on the page; the overview shows atlas and devbox-7 each on a project. |

Projects has no Splice project: `live-cut.py` draws its opening and end cards (`CARDS`, Field series 05) and borrows Sonar's background and score. Its take needs `tools/bin/fake-claude` (copy `target/debug/fake-claude` there) and seeds the hub with `tools/live-assets/projects-seed.mjs`. A fresh VM also needs SIP off (for the TCC grants), Node 22.18+ in `~/node`, and the one-time Screen Recording and Finder automation prompts allowed (see the run's `never-saw.png` / `zz-exit.png` when a beat stalls).

Rebuild:

1. On the host, run `swiftc -O tools/find.swift -o tools/bin/find`. This builds the Vision OCR helper that locates text on screen.
2. Build the app with `scripts/build-app.sh`, then set the VM display to 3200x1800 (`lume set mmux-vm --display 3200x1800`).
3. For each mini app, run `scripts/vm-run.sh 'WIN=1560x860 bash docs/videos/release-clips/tools/live.sh <app> take'`. This writes `take.mov` (the whole screen), `beats.tsv` and stills to `docs/img/raw/live-<app>/`.
4. Assemble each film with `python3 tools/live-cut.py <app> <that dir> <out.mp4>`, or `python3 tools/live-cut.py skins - <out.mp4>` for skins. This reads the opening and end scenes, background and score from the Signal Splice project. It does not modify the project. The script crops the window out of the recording at its original speed. It encodes with `+faststart` and the score at -20 LUFS.
5. Set the VM display back to 1024x768.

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
