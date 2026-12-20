"""Render a voice catalogue's lines in one language with Kokoro-82M into OUT/<lang>/<id>.wav
(24 kHz PCM16), plus OUT/report-<voice>.json (length, level, phonemes per clip).
usage: kokoro_render.py CATALOG OUTDIR VOICE SPEED LANG [ID,ID..]   (the Kokoro venv: voice/README.md)
The pipeline's language is the voice's first letter (a: American English, h: Hindi, ...)."""
import sys, tomllib, pathlib, json
import numpy as np, soundfile as sf
from kokoro import KPipeline

cat_path, out, voice, speed, lang = sys.argv[1], pathlib.Path(sys.argv[2]), sys.argv[3], float(sys.argv[4]), sys.argv[5]
only = set(sys.argv[6].split(",")) if len(sys.argv) > 6 else None
cat = tomllib.loads(pathlib.Path(cat_path).read_text())
pipe = KPipeline(lang_code=voice[0], repo_id="hexgrad/Kokoro-82M")
(out / lang).mkdir(parents=True, exist_ok=True)
report = []
for c in cat["clip"]:
    if only and c["id"] not in only:
        continue
    chunks, phon = [], []
    for r in pipe(c[lang], voice=voice, speed=speed, split_pattern=None):
        chunks.append(r.audio.numpy())
        phon.append(r.phonemes)
    a = np.clip(np.concatenate(chunks), -1, 1)
    sf.write(out / lang / f"{c['id']}.wav", (a * 32767).astype(np.int16), 24000, subtype="PCM_16")
    rms = float(np.sqrt(np.mean(a ** 2)))
    report.append(dict(id=c["id"], text=c[lang], ms=int(len(a) / 24), rms=round(rms, 4),
                       peak=round(float(np.abs(a).max()), 3), phonemes=" | ".join(phon)))
    print(f"{c['id']:<18} {len(a)/24:>6.0f} ms rms {rms:.3f}  {c[lang]}  /{' | '.join(phon)}/", flush=True)
(out / f"report-{voice}.json").write_text(json.dumps(report, indent=1, ensure_ascii=False))
