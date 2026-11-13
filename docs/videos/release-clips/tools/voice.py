"""Narration uses a local stock voice. No captured or cloned speakers."""

import json
import os
import sys
from pathlib import Path

import mlx.core as mx
import numpy as np
import soundfile as sf
from mlx_audio.tts.utils import load_model

root = Path(os.environ["VIDEO_WORK"])
repo = Path(__file__).parent
model = load_model(
    os.environ.get("VOICE_MODEL", "mlx-community/Qwen3-TTS-12Hz-0.6B-CustomVoice-bf16")
)
for name, film in json.loads((repo / "films.json").read_text()).items():
    for i, (_, _, line, _) in enumerate(film["beats"], 1):
        key = f"{name}-{i}"
        if sys.argv[1:] and key not in sys.argv[1:]:
            continue
        mx.random.seed(210 + i + int(os.getenv("RETAKE", "0")))
        y = list(
            model.generate_custom_voice(
                text=line,
                speaker="Aiden",
                language="English",
                instruct="Warm, understated, clear American English. Speak with quiet confidence and natural pace.",
                temperature=0.55,
            )
        )
        a = np.concatenate([np.array(s.audio).flatten() for s in y])
        active = np.where(np.abs(a) > 0.012)[0]
        a = a[max(0, active[0] - 1800) : active[-1] + 4600]
        sf.write(root / "vo" / f"{key}.wav", a * 0.81 / np.max(np.abs(a)), 24000)
        print(key, len(a) / 24000, line, flush=True)
