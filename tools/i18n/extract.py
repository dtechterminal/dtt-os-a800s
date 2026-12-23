#!/usr/bin/env python3
"""The app's texts to translate: collects them from the Kotlin code, and checks the translations.

  tools/i18n/extract.py                write app/i18n/keys/AREA.json, then check
  tools/i18n/extract.py --check        write nothing (part of `gradlew testDebugUnitTest`)
  tools/i18n/extract.py --missing hi   the texts Hindi lacks, one JSON table per area
  tools/i18n/extract.py --self-test    this script's own tests

A key is the English literal in tr("…"), trn(n, "one", "other") (kept as "one||other") or
trKey("…"); a line of app/i18n/camera.txt is one too (the camera's own English). What follows "##"
is a note, never shown: "Drive##drivetrain" is another key than "Drive". Areas are source folders; a
text used in two areas is in shared.json, so it is translated once. The value beside a key is where
it is used, for the translator.

Fails when a key is not a literal, when its {0}, {1} … don't fit the arguments, and when a
translation (app/phone/src/main/assets/i18n/LANG/*.json) has a key the app doesn't use, other
placeholders than the English, or the wrong number of plural forms. Missing translations and old
key files are only reported: those texts show in English, and the key files are for translators. Docs: app/README.md "Languages". Python 3, no dependencies.
"""

import argparse
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
APP = ROOT / "app"
KEYS = APP / "i18n" / "keys"
CAMERA = APP / "i18n" / "camera.txt"
TRANSLATIONS = APP / "phone" / "src" / "main" / "assets" / "i18n"
FORMS = "||"
NOTE = "##"
# Plural forms per language, as I18n.pluralForm picks them.
PLURALS = {"hi": 2, "es": 2, "pt": 2, "ru": 3, "tr": 2, "pl": 3, "fa": 2}
SHARED = "shared"
CALL = re.compile(r"\b(tr|trn|trKey)\(")
ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "b": "\b", '"': '"', "'": "'", "\\": "\\", "$": "$"}


class BadKey(Exception):
    pass


def skip(s, i):
    """The index after the comment, character or string starting at i; None when none starts there."""
    if s.startswith("//", i):
        j = s.find("\n", i)
        return len(s) if j < 0 else j
    if s.startswith("/*", i):
        depth, i = 1, i + 2
        while depth and i < len(s):
            if s.startswith("/*", i):
                depth, i = depth + 1, i + 2
            elif s.startswith("*/", i):
                depth, i = depth - 1, i + 2
            else:
                i += 1
        return i
    if s[i] == "'":
        return s.index("'", i + (3 if s[i + 1] == "\\" else 1)) + 1
    if s[i] == '"':
        return string(s, i)[0]
    return None


def string(s, i):
    """(index after the string literal at i, its text or None when it has a ${template}, its templates)."""
    quote = '"""' if s.startswith('"""', i) else '"'
    i += len(quote)
    out, templates = [], []
    while not s.startswith(quote, i):
        if quote == '"' and s[i] == "\\":
            if s[i + 1] == "u":
                out.append(chr(int(s[i + 2 : i + 6], 16)))
                i += 6
            else:
                out.append(ESCAPES[s[i + 1]])
                i += 2
        elif s.startswith("${", i):
            start = i = i + 2
            depth = 1
            while depth:
                j = skip(s, i)
                if j is None:
                    depth += {"{": 1, "}": -1}.get(s[i], 0)
                    j = i + 1
                i = j
            templates.append((start, i - 1))
        elif s[i] == "$" and re.match(r"[A-Za-z_`]", s[i + 1]):
            templates.append((i, i))
            i += 1
        else:
            out.append(s[i])
            i += 1
    i += len(quote)
    if quote != '"':
        while s.startswith('"', i):  # """…"""" ends with a quote of its own
            out.append('"')
            i += 1
    return i, None if templates else "".join(out), templates


def arguments(s, i):
    """The arguments of the call whose "(" is just before i, as (start, end) in s."""
    args, start, depth = [], i, 0
    while True:
        j = skip(s, i)
        if j is not None:
            i = j
            continue
        c = s[i]
        if depth == 0 and c in ",)":
            if s[start:i].strip():
                args.append((start, i))
            if c == ")":
                return args
            start = i + 1
        elif c in "([{":
            depth += 1
        elif c in ")]}":
            depth -= 1
        i += 1


def literal(s, span):
    """The text of an argument that is a string literal, or several joined with +."""
    i, end = span
    out = []
    while True:
        while i < end and (s[i].isspace() or s.startswith(("//", "/*"), i)):
            i = i + 1 if s[i].isspace() else skip(s, i)
        if i >= end or s[i] != '"':
            raise BadKey("not a string literal: " + " ".join(s[span[0] : end].split())[:80])
        i, text, _ = string(s, i)
        if text is None:
            raise BadKey("has a $template; use {0}: " + " ".join(s[span[0] : end].split())[:80])
        out.append(text)
        rest = s[i:end].lstrip()
        if not rest:
            return "".join(out)
        if not rest.startswith("+"):
            raise BadKey("not a string literal: " + " ".join(s[span[0] : end].split())[:80])
        i = s.index("+", i) + 1


def holes(text):
    return set(re.findall(r"\{(\d)\}", text))


def calls(s, base=0, end=None):
    """Every tr(, trn( and trKey( call in the code of s, also inside string templates: (offset, name)."""
    i, end = base, len(s) if end is None else end
    while i < end:
        if s[i] == '"':
            i, _, templates = string(s, i)
            for a, b in templates:
                yield from calls(s, a, b)
            continue
        j = skip(s, i)
        if j is not None:
            i = j
            continue
        m = CALL.match(s, i) if i == 0 or not (s[i - 1].isalnum() or s[i - 1] in "_`") else None
        if m and not s[max(0, i - 8) : i].rstrip().endswith("fun"):
            yield i, m.group(1), m.end()
            i = m.end()
        else:
            i += 1


def keys_of(s):
    """(keys, problems) of one Kotlin file; each with its offset."""
    keys, problems = [], []
    for at, name, after in calls(s):
        try:
            args = arguments(s, after)
            if name == "trn":
                if len(args) < 3:
                    raise BadKey("trn needs the number and two texts")
                one, other = literal(s, args[1]), literal(s, args[2])
                key, given = one + FORMS + other, len(args) - 2
                if NOTE in one + other:
                    raise BadKey(f'"{NOTE}" does not work in trn: {one + other}')
                if FORMS in one + other:
                    raise BadKey(f'"{FORMS}" separates plural forms: {key}')
                used = holes(other) | {"0"}  # a form may leave the number out
                if not holes(one) <= used:
                    raise BadKey(f"the two forms have different placeholders: {key}")
            else:
                if not args:
                    raise BadKey(f"{name}() has no text")
                key, given = literal(s, args[0]), len(args) - 1
                if FORMS in key:
                    raise BadKey(f'"{FORMS}" separates plural forms: {key}')
                used = holes(key)
            spread = any(s[a:b].lstrip().startswith("*") for a, b in args[1:])
            if name != "trKey" and not spread and used != {str(n) for n in range(given)}:
                raise BadKey(f"placeholders don't fit the {given} arguments: {key}")
            if not key.split(NOTE)[0].strip():
                raise BadKey("empty text")
            keys.append((at, key))
        except BadKey as e:
            problems.append((at, str(e)))
    return keys, problems


def area_of(rel):
    """ui/home/HomeScreen.kt -> ui-home; the camera module's folders get camera- in front."""
    module, folder = rel
    parts = list(folder.parts[:-1])
    if module == "camera":
        parts = ["camera"] + [p for p in parts if p != "camera"]
    return "-".join(parts[:2]) or "app"


def sources():
    """(area, path) of every Kotlin file with texts."""
    for module in ("camera", "core-bridge", "phone"):
        for f in sorted((APP / module / "src").glob("*/kotlin/dtt/a800s/**/*.kt")):
            source_set = f.relative_to(APP / module / "src").parts[0]
            rel = f.relative_to(APP / module / "src" / source_set / "kotlin" / "dtt" / "a800s")
            if source_set.startswith("test") or rel.parts[0] == "i18n" and rel.name == "Tr.kt":
                continue
            yield area_of((module, rel)), f


def camera_texts():
    for line in CAMERA.read_text("utf-8").splitlines():
        if line.strip() and not line.startswith("#"):
            yield line.strip()


def extract():
    """({area: {key: where}}, problems)"""
    used, problems = {}, []
    for area, f in sources():
        s = f.read_text("utf-8")
        found, bad = keys_of(s)
        for at, why in bad:
            problems.append(f"{f.relative_to(ROOT)}:{s.count(chr(10), 0, at) + 1}: {why}")
        for _, key in found:
            used.setdefault(key, []).append((area, f.name))
    for key in camera_texts():
        used.setdefault(key, []).append(("camera-texts", "the camera"))
    areas = {}
    for key, uses in used.items():
        names = {a for a, _ in uses}
        area = names.pop() if len(names) == 1 else SHARED
        areas.setdefault(area, {})[key] = ", ".join(sorted({f for _, f in uses}))
    return {a: dict(sorted(t.items())) for a, t in sorted(areas.items())}, problems


def dump(table):
    return json.dumps(table, ensure_ascii=False, indent=1) + "\n"


def check_text(lang, key, text):
    """What is wrong with a translation, or None."""
    if not isinstance(text, str) or not text.strip():
        return "empty"
    if NOTE in text:
        return f'has "{NOTE}", which is only for the English'
    if FORMS not in key:
        if FORMS in text:
            return "has plural forms, the English has none"
        return None if holes(text) == holes(key) else f"placeholders {sorted(holes(text))}, the English has {sorted(holes(key))}"
    forms, need = text.split(FORMS), PLURALS[lang]
    if len(forms) != need:
        return f"{len(forms)} plural forms, {lang} has {need}"
    want = holes(key)
    for f in forms:
        if not f.strip():
            return "empty plural form"
        # Only the number may be left out of a form ("a clip"), but not of the last one.
        if holes(f) - want or want - {"0"} - holes(f):
            return f"placeholders {sorted(holes(f))}, the English has {sorted(want)}"
    if "0" in want and "0" not in holes(forms[-1]):
        return "the last plural form needs {0}"
    return None


def pairs_once(pairs):
    out = {}
    for k, v in pairs:
        if k in out:
            raise ValueError(f"the key {k!r} is there twice")
        out[k] = v
    return out


def check_translations(all_keys, folder=TRANSLATIONS):
    """({lang: translated keys}, problems)"""
    done, problems = {}, []
    for d in sorted(p for p in folder.glob("*") if p.is_dir()):
        if d.name not in PLURALS:
            problems.append(f"{d}: unknown language (I18n.LANGUAGES, PLURALS here)")
            continue
        seen = done.setdefault(d.name, {})
        for f in sorted(d.glob("*.json")):
            where = f"{d.name}/{f.name}"
            try:
                table = json.loads(f.read_text("utf-8"), object_pairs_hook=pairs_once)
            except ValueError as e:
                problems.append(f"{where}: {e}")
                continue
            for key, text in table.items():
                if key not in all_keys:
                    why = "the app has no such text"
                elif key in seen and seen[key] != text:
                    why = "translated differently in another file"
                else:
                    why = check_text(d.name, key, text)
                if why:
                    problems.append(f"{where}: {key!r}: {why}")
                seen[key] = text
    return done, problems


def check_languages():
    """The places that list the languages say the same."""
    ours = set(PLURALS) | {"en"}
    kotlin = (APP / "camera/src/main/kotlin/dtt/a800s/i18n/Tr.kt").read_text("utf-8").split("LANGUAGES")[1].split("/**")[0]
    android = (APP / "phone/src/main/res/xml/locales_config.xml").read_text("utf-8")
    listed = {
        "I18n.LANGUAGES": set(re.findall(r'"([a-z]{2})" to', kotlin)),
        "locales_config.xml": {t.split("-")[0] for t in re.findall(r'android:name="([^"]+)"', android)},
    }
    return [f"{name} has {sorted(langs)}, PLURALS in extract.py {sorted(ours)}" for name, langs in listed.items() if langs != ours]


def self_test():
    src = r'''
        // tr("in a comment")
        val a = tr("Plain")
        val b = tr("{0} of {1}\n\"x\" \u00b7", f(1, "a,)"), n)
        val c = "x ${if (y) tr("Nested") else "z"} tr("
        val d = trn(list.size, "{0} clip", "{0} clips")
        val e = tr("Long " +
            "text")
        enum class E(val k: String) { A(trKey("Marked")) }
        val n = tr("Drive##drivetrain")
        fun tr(text: String) = text
        val f = str("other"); val g = '"'
    '''
    keys, bad = keys_of(src)
    assert not bad, bad
    assert [k for _, k in keys] == [
        "Plain", '{0} of {1}\n"x" ·', "Nested", "{0} clip||{0} clips", "Long text", "Marked", "Drive##drivetrain",
    ], keys
    for wrong in ("tr(x)", 'tr("a $x")', 'tr("a ${x}")', 'tr("{0}")', 'tr("a", x)', 'tr("{1}", x)', 'trn(n, "a")', 'trn(n, "{1}", "{0}", x)', 'tr(if (a) "b" else "c")', 'tr("a||b")', 'tr("##note")', 'trn(n, "a##b", "{0} c")'):
        assert keys_of(wrong)[1], wrong
    plural = "{0} clip on {1}||{0} clips on {1}"
    assert check_text("ru", plural, "{0} a {1}||{0} b {1}||{0} c {1}") is None
    assert check_text("es", plural, "un a {1}||{0} b {1}") is None
    for lang, key, text in (("ru", plural, "{0} a {1}||{0} b {1}"), ("es", plural, "{0} a||{0} b {1}"), ("es", plural, "{0} {1}||b {1}"), ("es", "a {0}", "b"), ("es", "a", ""), ("es", "a##b", "c##b")):
        assert check_text(lang, key, text), (lang, key, text)
    print("self-test ok")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--check", action="store_true", help="write nothing")
    p.add_argument("--missing", metavar="LANG", help="print the texts LANG lacks, by area")
    p.add_argument("--self-test", action="store_true")
    a = p.parse_args()
    if a.self_test:
        return self_test()

    areas, problems = extract()
    all_keys = {k for t in areas.values() for k in t}
    done, bad = check_translations(all_keys)
    if a.missing:
        have = done.get(a.missing, {})
        lacks = {area: {k: w for k, w in t.items() if k not in have} for area, t in areas.items()}
        print(dump({area: t for area, t in lacks.items() if t}), end="")
        return
    problems += bad + check_languages()

    files = {f"{area}.json": dump(t) for area, t in areas.items()}
    old = {f.name: f.read_text("utf-8") for f in KEYS.glob("*.json")}
    if a.check:
        stale = sorted(n for n in files.keys() | old.keys() if files.get(n) != old.get(n))
        if stale:
            print(f"app/i18n/keys is out of date ({', '.join(stale)}): run tools/i18n/extract.py")
    else:
        KEYS.mkdir(parents=True, exist_ok=True)
        for n in old.keys() - files.keys():
            (KEYS / n).unlink()
        for n, text in files.items():
            if old.get(n) != text:
                (KEYS / n).write_text(text, "utf-8")
        for area, t in areas.items():
            print(f"{len(t):5} {area}")
    print(f"{len(all_keys)} texts in {len(areas)} areas")
    for lang in PLURALS:
        missing = len(all_keys - done.get(lang, {}).keys())
        if missing:
            print(f"{lang}: {missing} not translated (shown in English)")
    for x in problems:
        print("error: " + x, file=sys.stderr)
    if problems:
        sys.exit(1)


if __name__ == "__main__":
    main()
