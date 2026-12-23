"""Single words from Kokoro or Ava, said as short sentences in a row and cut out at the pauses. A word alone gets a
poor style vector (they are picked by length), so it is said inside
a longer text; every take goes to its own directory, for check_speech.py to choose from.
usage: kokoro_words.py CATALOG OUTPREFIX VOICE LANG ID[=PHONEMES],ID,..   -> OUTPREFIX-lN/LANG/ID.wav"""
import sys, tomllib, pathlib
import numpy as np, soundfile as sf
cat, out, voice, lang, ids = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5].split(",")
T = {c["id"]: c[lang] for c in tomllib.loads(pathlib.Path(cat).read_text())["clip"]}
if voice == "ava":
    from huggingface_hub import snapshot_download
    from ava_tts import Ava
    a = Ava(local_dir=snapshot_download("xmanii/Ava-82M", revision="24160e40cf970dc1b3dc245184e45d48e0fe89a9", allow_patterns=["model.pth", "voice.pt", "config.json", "pronunciations.json"]))
    model, pack, g2p = a._model, a._voice, lambda t: a.phonemize(t)[1][0].strip(" .,!")
else:
    from kokoro import KPipeline
    p = KPipeline(lang_code=voice[0], repo_id="hexgrad/Kokoro-82M")
    model, pack, g2p = p.model, p.load_voice(voice), lambda t: p.g2p(t)[0].strip(" .,!")
given = dict(i.split("=") for i in ids if "=" in i)  # where the phonemiser is wrong
ids = [i.split("=")[0] for i in ids]
words = {i: given.get(i) or g2p(T[i]) for i in ids}
def cut(ps, speed, style):
    o = model(ps, pack[style], speed=speed, return_output=True)
    x, d = o.audio.numpy(), o.pred_dur.numpy()
    kept = [c for c in ps if c in model.vocab]; assert len(d) == len(kept) + 2
    hop = len(x) / d.sum(); t = np.concatenate([[0], np.cumsum(d)]) * hop
    n = 960; e = np.convolve(x ** 2, np.ones(n) / n, "same"); r = []
    for j, c in enumerate(kept):
        if c in ".,!": 
            lo, hi = int(t[j + 1]) - 2400, int(t[min(j + 3, len(t) - 1)]) + 1200
            lo = max(lo, 0); r.append((lo + int(np.argmin(e[lo:hi]))))
    return x, r
n = 0
for mark in (". ", ", ", "! "):
    for speed in (0.8, 0.95):
        for kind in ("same", "next", "alone"):
            n += 1; d = pathlib.Path(f"{out}-l{n}") / lang; d.mkdir(parents=True, exist_ok=True)
            for k, i in enumerate(ids):
                w = words[i]; o = words[ids[(k + len(ids) // 2) % len(ids)]]
                if kind == "alone":  # alone, but with the style of a longer text
                    x = model(w + mark.strip(), pack[(20, 40, 60)[(n // 3) % 3]], speed=speed, return_output=True).audio.numpy()
                else:
                    seq = [w] * 4 if kind == "same" else [o, o, w, o]
                    x, c = cut(mark.join(seq) + ".", speed, len(mark.join(seq)))
                    x = x[c[1]:c[2]]
                sf.write(d / f"{i}.wav", (np.clip(x, -1, 1) * 32767).astype(np.int16), 24000, subtype="PCM_16")
print("takes", n)
