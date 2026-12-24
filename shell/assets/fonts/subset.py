"""Makes the variable-font subsets of this directory (README "Assets and licences", "Languages").

    uv run --no-project --with fonttools==4.69.1 python -I subset.py SOURCES REPO

SOURCES holds RobotoFlex.ttf, NotoSansDevanagari.ttf and Vazirmatn.ttf: the variable fonts of
ofl/robotoflex, ofl/notosansdevanagari and ofl/vazirmatn in github.com/google/fonts at commit
ba5b6e57f9ba58c967fbe54dafb5eaa12fcc77c9, renamed. Google Sans Flex comes from the phone app.
"""

import os
import sys
import tempfile

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

SOURCES, REPO = sys.argv[1:3]
OUT = os.path.join(REPO, "shell/assets/fonts")


def sub(source, chars, features, out):
    o = subset.Options()
    o.layout_features = features
    o.hinting = False
    o.desubroutinize = True
    o.notdef_outline = True
    o.name_IDs = ["*"]
    s = subset.Subsetter(o)
    font = TTFont(source)
    s.populate(unicodes=chars)
    s.subset(font)
    font.save(out)


latin = [*range(0x20, 0x7F), *range(0xA0, 0x100)]
latin += map(ord, "–—‘’“”•…‹›−" "ĄąĆćĘęŁłŃńŚśŹźŻżĞğİıŞş")
sub(
    os.path.join(REPO, "app/phone/src/main/res/font/google_sans_flex.ttf"),
    latin,
    ["kern", "tnum"],
    os.path.join(OUT, "GoogleSansFlex-dtt.ttf"),
)

# Roboto Flex: only the axes Google Sans Flex has too.
with tempfile.TemporaryDirectory() as tmp:
    cut = os.path.join(tmp, "cyrillic.ttf")
    russian = [0x20, 0x401, 0x451, *range(0x410, 0x450)]
    sub(os.path.join(SOURCES, "RobotoFlex.ttf"), russian, ["kern", "rvrn"], cut)
    pins = {"GRAD": 0, "slnt": 0}
    pins |= dict.fromkeys("XOPQ YOPQ XTRA YTUC YTLC YTAS YTDE YTFI".split())
    font = instancer.instantiateVariableFont(TTFont(cut), pins)
    font.save(os.path.join(OUT, "RobotoFlex-cyrillic.ttf"))

sub(
    os.path.join(SOURCES, "NotoSansDevanagari.ttf"),
    [0x20, 0x200C, 0x200D, 0x25CC, *range(0x900, 0x980)],
    ["*"],
    os.path.join(OUT, "NotoSansDevanagari-dtt.ttf"),
)
persian = "ءآأؤئابپتثجچحخدذرزژسشصضطظعغفقکگلمنوهی،؛؟"
persian += "\u064b\u064c\u064d\u064e\u064f\u0650\u0651\u0652\u0653\u0654\u200c"
sub(
    os.path.join(SOURCES, "Vazirmatn.ttf"),
    [0x20, *map(ord, persian)],
    "ccmp init medi fina rlig liga calt mark mkmk kern".split(),
    os.path.join(OUT, "Vazirmatn-dtt.ttf"),
)
