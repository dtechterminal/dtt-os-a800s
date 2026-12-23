"""Transcribe OUT/<set>/<lang>/*.wav (or the repo's clips) with Whisper large-v3-turbo and compare with the catalogue.
usage: check_speech.py LANG REPORT.json CATALOG=WAVDIR [CATALOG=WAVDIR ..]   (the Whisper venv: voice/README.md)
The same words written another way (digits, Persian letters that sound alike, Hindi nukta) are not counted as wrong."""
import sys, json, pathlib, tomllib, unicodedata, re, subprocess
import numpy as np
from num2words import num2words
from faster_whisper import WhisperModel
lang, rep = sys.argv[1], pathlib.Path(sys.argv[2])
model = WhisperModel("large-v3-turbo", device="mps", compute_type="float16")
NL = {"pt": "pt_BR"}.get(lang, lang)
HI = {10:"दस",20:"बीस",25:"पच्चीस",30:"तीस",35:"पैंतीस",40:"चालीस",45:"पैंतालीस",50:"पचास",55:"पचपन",60:"साठ",65:"पैंसठ",70:"सत्तर",75:"पचहत्तर",80:"अस्सी",85:"पचासी",90:"नब्बे",95:"पचानवे",100:"सौ",105:"एक सौ पाँच",110:"एक सौ दस",115:"एक सौ पंद्रह",120:"एक सौ बीस",150:"डेढ़ सौ",200:"दो सौ",250:"ढाई सौ",300:"तीन सौ",350:"साढ़े तीन सौ",400:"चार सौ",450:"साढ़े चार सौ",500:"पाँच सौ",550:"साढ़े पाँच सौ",600:"छह सौ",650:"साढ़े छह सौ",700:"सात सौ",750:"साढ़े सात सौ",800:"आठ सौ",850:"साढ़े आठ सौ",900:"नौ सौ",950:"साढ़े नौ सौ",0:"शून्य",1:"एक",2:"दो",3:"तीन",4:"चार",5:"पाँच",6:"छह",7:"सात",8:"आठ",9:"नौ"}
UNIT = {"en":("metres","kilometres"),"es":("metros","kilómetros"),"pt":("metros","quilômetros"),"ru":("метров","километров"),"tr":("metre","kilometre"),"pl":("metrów","kilometrów"),"fa":("متر","کیلومتر"),"hi":("मीटर","किलोमीटर")}[lang]
def word(n):
    if lang == "hi": return HI.get(n, str(n))
    return num2words(n, lang=NL)
HALF = {"ru":"полтора","pl":"półtora","tr":"bir buçuk","es":"un kilómetro y medio","hi":"डेढ़","en":"one and a half"}
ORD = "birinci ikinci üçüncü dördüncü beşinci altıncı yedinci sekizinci".split()
PLG = {20:"dwudziestu",30:"trzydziestu",40:"czterdziestu",50:"pięćdziesięciu",60:"sześćdziesięciu",70:"siedemdziesięciu",80:"osiemdziesięciu",90:"dziewięćdziesięciu",100:"stu",105:"stu pięciu",110:"stu dziesięciu",115:"stu piętnastu",120:"stu dwudziestu"}
for _t in range(20, 100, 10): PLG[_t + 5] = PLG[_t] + " pięciu"
# Letters that sound the same in Persian: a different spelling is not a wrong sound.
FA = str.maketrans({"ض":"ز","ظ":"ز","ذ":"ز","ص":"س","ث":"س","ط":"ت","ق":"غ","ح":"ه","ع":None,"ئ":None,"ء":None,"أ":"ا","آ":"ا"})
def norm(t):
    if lang == "tr": t = t.replace("İ", "i").replace("I", "ı").replace("â", "a")
    t = unicodedata.normalize("NFC", t).lower().replace("i̇", "i")
    if lang in HALF: t = re.sub(r"\b1[.,]5\b", HALF[lang], t)
    if lang == "tr": t = re.sub(r"\b([1-8])\.(?=\s*çık)", lambda m: ORD[int(m.group(1)) - 1], t)
    if lang == "pl": t = re.sub(r"(?<=do )(\d+)", lambda m: PLG.get(int(m.group()), m.group()), t)
    t = "".join(str(unicodedata.digit(ch)) if ch.isdigit() else ch for ch in t)
    t = re.sub(r"(\d)[ .,](\d{3})\b", r"\1\2", t)
    t = re.sub(r"(?<=\d)\s*(km|км)\b", " " + UNIT[1], t); t = re.sub(r"(?<=\d)\s*(m|м|م)\b", " " + UNIT[0], t)
    t = re.sub(r"\d+", lambda m: " " + word(int(m.group())) + " ", t)
    t = t.replace("ё", "е").replace("़", "").replace("ँ", "ं").replace("ي", "ی").replace("ك", "ک").replace("‌", "").replace("ۀ", "ه").replace("هٔ", "ه").replace("meters", "metres")
    t = "".join(ch for ch in t if not (lang == "fa" and unicodedata.category(ch) == "Mn"))
    if lang == "fa": t = t.translate(FA)
    return re.sub(r"[\s\.,،؛;:!¡?¿؟।\-–—\"'«»…]", "", t)
def lev(a, b):
    d = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        p, d[0] = d[0], i
        for j, cb in enumerate(b, 1):
            p, d[j] = d[j], min(d[j] + 1, d[j - 1] + 1, p + (ca != cb))
    return d[-1]
out, E, N = [], 0, 0
for arg in sys.argv[3:]:
    cat, d = arg.split("=")
    for c in tomllib.loads(pathlib.Path(cat).read_text())["clip"]:
        f = pathlib.Path(d) / f"{c['id']}.wav"
        if not f.exists(): continue
        pcm = subprocess.run(["ffmpeg", "-v", "error", "-i", str(f), "-f", "f32le", "-ac", "1", "-ar", "16000", "-"], capture_output=True, check=True).stdout
        x = np.concatenate([np.zeros(4800, np.float32), np.frombuffer(pcm, np.float32), np.zeros(8000, np.float32)])
        segs, _ = model.transcribe(x, language=lang, beam_size=5, vad_filter=False, condition_on_previous_text=False, temperature=0.0)
        heard = "".join(s.text for s in segs).strip()
        a, b = norm(heard), norm(c[lang]); e = lev(a, b)
        E += e; N += len(b)
        out.append(dict(id=c["id"], text=c[lang], heard=heard, cer=round(e / len(b), 3), ms=round(len(pcm) / 64)))
exact = sum(o["cer"] == 0 for o in out)
rep.write_text(json.dumps(dict(lang=lang, cer=round(E / N, 4), exact=exact, clips=out), ensure_ascii=False, indent=1))
print(f"== {rep.stem}: CER {E/N:.4f}, exact {exact}/{len(out)}, {sum(o['ms'] for o in out)/1000:.0f} s")
for o in out:
    if o["cer"] > 0: print(f"  {o['id']:<20} {o['cer']:.2f}  {o['text']}  =>  {o['heard']}")
