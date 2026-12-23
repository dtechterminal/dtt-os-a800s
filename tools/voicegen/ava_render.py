"""Render a voice catalogue's Persian lines with Ava-82M into OUT/fa/<id>.wav (24 kHz PCM16).
usage: ava_render.py CATALOG OUT SPEED [ID,ID..]   (the Ava venv: voice/README.md)
Each sentence is said on its own (Ava's phonemiser drops full stops, so sentences would run together)."""
import re, sys, tomllib, pathlib
import numpy as np, soundfile as sf
from huggingface_hub import snapshot_download
from ava_tts import Ava
from ava_tts.audio import clean_boundaries

# What the phonemiser gets wrong in our lines: Persian does not write short vowels, so it reads نُه (nine) as
# نوه (grandchild) and puts an ezafe (-e, "of") between a subject and what follows it.
FIXES = {
    "digit_9": [("næve", "noh")],
    "more_than_nine": [("næve", "noh")],
    "card_missing": [("zæbteʔ", "zæbt ʔ")],
    "card_error": [("zæbteʔ", "zæbt ʔ")],
    "card_full_locked": [("viduhɒjeɣofl", "vidijohɒje ɣofl ")],
    "heat_live_off": [("duɾbineɡ", "duɾbin ɡ")],
    "heat_shutdown": [("duɾbineb", "duɾbin b")],
    "power_low": [("duɾbinex", "duɾbin x")],
    "pair_request": [("kodejeki", "kod jeki")],
    "update_done": [("duɾbined", "duɾbin d")],
    "parked_one": [("ɾujdɒdes", "ɾujdɒd s")],
    "sc_limit_40": [("moʤɒzeʧ", "moʤɒz ʧ")],
    "sc_limit_90": [("soɾʔæt moʤɒz", "soɾʔætemoʤɒz")],
    "sc_limit_95": [("moʤɒzen", "moʤɒz n")],
    "nav_rerouted": [("mæsiɾed", "mæsiɾ d")],
}
cat, out, speed = sys.argv[1], pathlib.Path(sys.argv[2]), float(sys.argv[3])
only = set(sys.argv[4].split(",")) if len(sys.argv) > 4 else None
ava = Ava(local_dir=snapshot_download("xmanii/Ava-82M", revision="24160e40cf970dc1b3dc245184e45d48e0fe89a9",
    allow_patterns=["model.pth", "voice.pt", "config.json", "pronunciations.json"]))
(out / "fa").mkdir(parents=True, exist_ok=True)
for c in tomllib.loads(pathlib.Path(cat).read_text())["clip"]:
    if only and c["id"] not in only: continue
    parts, said = [], []
    for s in re.findall(r"[^.]+", c["fa"]):
        if not s.strip(): continue
        ps = ava.phonemize(s.strip() + ("." if "." in c["fa"] else ""))[1][0].strip()
        for a, b in FIXES.get(c["id"], []): ps = ps.replace(a, b)
        if parts: parts.append(np.zeros(24000 // 5, np.float32))
        a = ava._model(ps, ava._voice[len(ps) - 1], speed=speed).numpy()
        parts.append(clean_boundaries(a, 24000, keep_ms=40).audio)
        said.append(ps)
    a = np.concatenate(parts)
    sf.write(out / "fa" / f"{c['id']}.wav", (np.clip(a, -1, 1) * 32767).astype(np.int16), 24000, subtype="PCM_16")
    print(c["id"], len(a) // 24, " | ".join(said), flush=True)
