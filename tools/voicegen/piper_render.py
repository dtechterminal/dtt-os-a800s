"""Render a voice catalogue's lines in one language with a Piper voice into OUT/<lang>/<id>.wav (PCM16).
usage: piper_render.py CATALOG OUT MODEL.onnx LANG SPEED NOISE NOISE_W [BEFORE AFTER [ID,ID..]]
The piper venv: voice/README.md. With BEFORE ("Lütfen dikkat edin") and AFTER ("sağa dönün") each sentence is said
inside a longer one and cut out at the commas, by the model's own timing: some voices say short lines unclearly.
AFTER follows a line without a full stop. "" "" renders the lines as they are."""
import sys, tomllib, pathlib, re
import numpy as np, soundfile as sf
from piper_tts import PiperVoice, SynthesisConfig
cat, out, model, lang, speed, ns, nw = sys.argv[1], pathlib.Path(sys.argv[2]), *sys.argv[3:8]
before, after = sys.argv[8:10] if len(sys.argv) > 9 else ("", "")
only = set(sys.argv[10].split(",")) if len(sys.argv) > 10 else None
v = PiperVoice.load(model, include_alignments=True)
rate = v.config.sample_rate
cfg = SynthesisConfig(length_scale=1 / float(speed), noise_scale=float(ns), noise_w_scale=float(nw))
(out / lang).mkdir(parents=True, exist_ok=True)
def lower(s):
    if lang == "tr": s = s.replace("I", "ı", 1) if s[0] == "I" else s.replace("İ", "i", 1) if s[0] == "İ" else s
    return s if s[:2] == "U " else s[0].lower() + s[1:]
def quiet(a, lo, hi):
    """The middle of the quietest 20 ms in a[lo:hi]."""
    w = rate // 50
    if hi - lo <= w: return (lo + hi) // 2
    e = np.convolve(a[lo:hi] ** 2, np.ones(w), "valid")
    return lo + int(np.argmin(e)) + w // 2
def say(line):
    if not before: return np.concatenate([x.audio_float_array for x in v.synthesize(line, cfg)])
    end = line[-1] in ".!?"
    text = f"{before}, {lower(line)}" + ("" if end else f", {after}.")
    ch = list(v.synthesize(text, cfg, include_alignments=True))
    assert len(ch) == 1, text
    a, al = ch[0].audio_float_array, ch[0].phoneme_alignments
    pos, commas = 0, []
    for i, p in enumerate(al):
        if p.phoneme == ",":
            nxt = al[i + 1].num_samples if i + 1 < len(al) and al[i + 1].phoneme == " " else 0
            commas.append((pos, pos + p.num_samples + nxt))
        pos += p.num_samples
    a = np.asarray(a)
    start = quiet(a, *commas[before.count(",")])
    stop = len(a) if end else quiet(a, *commas[-1])
    return a[start:stop]
for c in tomllib.loads(pathlib.Path(cat).read_text())["clip"]:
    if only and c["id"] not in only: continue
    parts = []
    for s in re.findall(r"[^.!?]+[.!?]?", c[lang]) if before else [c[lang]]:
        if parts: parts.append(np.zeros(rate // 5, np.float32))
        parts.append(say(s.strip()))
    a = np.concatenate(parts)
    sf.write(out / lang / f"{c['id']}.wav", (np.clip(a, -1, 1) * 32767).astype(np.int16), rate, subtype="PCM_16")
print("done", model, lang)
