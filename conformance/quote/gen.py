"""The reference implementation of chapter 05's quote match rule, and the generator of the shared
quote vectors (vectors.jsonl, next to this file).

It is written apart from Ratio's Rust implementation, from the rule alone (a naive search, no
failure function), so the vectors test the implementation rather than restate it. It uses the
standard library only, and the framing reference (../framing/gen.py) for the text a model is
shown.

    python gen.py           regenerate vectors.jsonl
    python gen.py --check   fail (exit 1) when vectors.jsonl differs from what it would write
"""
import importlib.util
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location(
    "framing_gen", os.path.join(HERE, "..", "framing", "gen.py"))
framing = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(framing)

# Chapter 05, framing rule 2: the default-ignorable code points.
IGNORABLE = [
    (0x00AD, 0x00AD), (0x034F, 0x034F), (0x061C, 0x061C), (0x115F, 0x1160), (0x17B4, 0x17B5),
    (0x180B, 0x180F), (0x200B, 0x200F), (0x202A, 0x202E), (0x2060, 0x206F), (0x3164, 0x3164),
    (0xFE00, 0xFE0F), (0xFEFF, 0xFEFF), (0xFFA0, 0xFFA0), (0xFFF0, 0xFFF8),
    (0x1BCA0, 0x1BCA3), (0x1D173, 0x1D17A), (0xE0000, 0xE0FFF),
]
# Those that render as nothing or as a blank count as white space instead.
BLANK = {0x200B, 0x2063, 0x3164, 0x115F, 0x1160, 0xFFA0}
SPACE = ({0x20, 0x85, 0xA0, 0x1680, 0x2028, 0x2029, 0x202F, 0x205F, 0x3000}
         | set(range(0x09, 0x0E)) | set(range(0x2000, 0x200B)))
QUOTES = {0x2018: "'", 0x2019: "'", 0x201A: "'", 0x201B: "'",
          0x201C: '"', 0x201D: '"', 0x201E: '"', 0x201F: '"', 0x2212: "-"}
for _u in range(0x2010, 0x2016):
    QUOTES[_u] = "-"


def is_space(c):
    return ord(c) in SPACE or ord(c) in BLANK


def is_deleted(c):
    u = ord(c)
    return u not in BLANK and any(lo <= u <= hi for lo, hi in IGNORABLE)


def normalise(pairs, exact):
    """pairs: (character, source offset or None). Returns the normalised pairs."""
    if exact:
        return list(pairs)
    out = []
    for c, at in pairs:
        if is_space(c):
            if not (out and out[-1][0] == " " and out[-1][2]):
                out.append((" ", at, True))
        elif not is_deleted(c):
            out.append((QUOTES.get(ord(c), c), at, False))
    return [(c, at) for c, at, _ in out]


def shown(text):
    """The text a model is shown, as pairs: inserted characters have no source offset."""
    out = []
    for i, c in enumerate(text):
        out.append((c, i))
        if (c in framing.TAG_OPENERS or c in framing.BRACKET_OPENERS) and framing.must_defuse(text, i):
            out.append(("\\", None))
    return out


def pattern(quote, exact):
    chars = "".join(c for c, _ in normalise([(c, None) for c in quote], exact))
    return chars if exact else chars.strip(" ")


def hits(text, pat, exact):
    """The source ranges of the occurrences of pat in text, both forms, by start."""
    found = {}
    for form in (normalise([(c, i) for i, c in enumerate(text)], exact),
                 normalise(shown(text), exact)):
        chars = "".join(c for c, _ in form)
        at = chars.find(pat)
        while at != -1:
            span = form[at:at + len(pat)]
            kept = [a for c, a in span if a is not None and (exact or c != " ")]
            if kept:
                found.setdefault(kept[0], kept[-1] + 1)
            at = chars.find(pat, at + 1)
    return found


def locate(sources, quote, exact=False, min_chars=4, max_chars=400):
    pat = pattern(quote, exact)
    if not pat or len(pat) < min_chars or len(pat) > max_chars:
        return None
    per = [hits(s, pat, exact) for s in sources]
    seen = [i for i, h in enumerate(per) if h]
    if not seen:
        return None
    first = seen[0]
    start = min(per[first])
    end = per[first][start]
    return {"found": seen, "matches": min(1000, sum(len(h) for h in per)), "source": first,
            "start": start, "end": end, "text": sources[first][start:end]}


V = []
RULE = ("a quote is found when its normalised form (white space and blank-rendering ignorables "
        "as one space, other default-ignorable code points deleted, curly quotes and dashes "
        "folded, trimmed; case kept, no Unicode normalisation) occurs in the normalised text of "
        "a source, as the source has it or as a model was shown it")


def v(name, sources, quote, want="auto", rule=RULE, **opts):
    got = locate(sources, quote, **opts)
    if want != "auto":
        assert got == want, (name, got, want)
    d = {"name": name, "rule": rule, "sources": sources, "quote": quote, "expect": got}
    d.update({k: val for k, val in opts.items()})
    V.append(d)


def hit(text, source=0, start=0, _end=None, found=None, matches=1):
    """The expected hit: its text is the source's own slice, so the end follows from the start."""
    return {"found": [source] if found is None else found, "matches": matches, "source": source,
            "start": start, "end": start + len(text), "text": text}


# ---- white space ----
v("space-runs", ["the  cat\tsat\non\r\nthe mat"], "cat sat on the",
  hit("cat\tsat\non\r\nthe", 0, 5, 20))
v("space-in-quote", ["the cat sat on the mat"], "cat\n\tsat   on",
  hit("cat sat on", 0, 4, 14))
v("no-break-and-ideographic-space", ["a\u00a0b\u3000c d"], "a b c d", hit("a\u00a0b\u3000c d", 0, 0, 7))
v("deleted-ignorable-in-source", ["foo\u00adbar baz"], "foobar baz", hit("foo\u00adbar baz", 0, 0, 11))
v("deleted-ignorable-in-quote", ["foobar baz"], "foo\u200dbar baz", hit("foobar baz", 0, 0, 10))
v("joiner-between-white-space-keeps-one-run", ["a \u200d b cd"], "a b cd", hit("a \u200d b cd", 0, 0, 8))
for cp in (0x200B, 0x2063, 0x3164, 0x115F, 0x1160, 0xFFA0):
    c = chr(cp)
    v("blank-rendering-%04x-is-white-space" % cp, ["foo" + c + "bar"], "foo bar",
      hit("foo" + c + "bar", 0, 0, 7))
    v("blank-rendering-%04x-is-not-deleted" % cp, ["foo" + c + "bar"], "foobar", None)
v("white-space-and-ignorables-around-the-span", ["\u200d \n  the cat \u00ad\n sat"], "the cat",
  hit("the cat", 0, 5, 12))
v("collapsed-run-inside-the-span", ["x the \n\n cat y"], "the cat", hit("the \n\n cat", 0, 2, 12))
v("start-and-end-are-kept-characters", ["  \u00ad ab \u00ad cd \u00ad "], "ab cd",
  hit("ab \u00ad cd", 0, 4, 11))
# ---- folds ----
v("curly-quotes", ["He said \u201chello\u201d and it\u2019s fine"], "He said \"hello\" and it's fine",
  hit("He said \u201chello\u201d and it\u2019s fine", 0, 0, 31))
v("straight-quotes-in-source", ["it's \"fine\" here"], "it\u2019s \u201cfine\u201d here",
  hit("it's \"fine\" here", 0, 0, 16))
v("single-low-and-reversed-quotes", ["a\u201abc\u201bd"], "a'bc'd", hit("a\u201abc\u201bd", 0, 0, 6))
v("double-low-and-reversed-quotes", ["a\u201ebc\u201fd"], "a\"bc\"d", hit("a\u201ebc\u201fd", 0, 0, 6))
v("dashes", ["pages 10\u201314 and a\u2212b"], "pages 10-14 and a-b",
  hit("pages 10\u201314 and a\u2212b", 0, 0, 20))
v("all-dash-code-points", ["a\u2010b\u2011c\u2012d\u2013e\u2014f\u2015g"], "a-b-c-d-e-f-g",
  hit("a\u2010b\u2011c\u2012d\u2013e\u2014f\u2015g", 0, 0, 13))
# ---- what does not fold ----
v("case-differs", ["The Cat Sat"], "the cat sat", None)
v("case-same", ["The Cat Sat"], "The Cat Sat", hit("The Cat Sat", 0, 0, 11))
v("nfc-against-nfd", ["caf\u00e9 au lait"], "cafe\u0301 au lait", None)
v("nfd-against-nfc", ["cafe\u0301 au lait"], "caf\u00e9 au lait", None)
v("ellipsis-is-not-dots", ["wait\u2026 what"], "wait... what", None)
v("quote-ends-inside-a-word", ["the category"], "the cate", hit("the cate", 0, 0, 8))
v("quote-starts-inside-a-word", ["the category"], "ategory", hit("ategory", 0, 5, 12))
# ---- exact ----
v("exact-white-space-differs", ["the  cat"], "the cat", None, exact=True)
v("exact-same-white-space", ["the  cat"], "the  cat", hit("the  cat", 0, 0, 8), exact=True)
v("exact-curly-quote-differs", ["it\u2019s"], "it's", None, exact=True)
v("exact-dash-differs", ["a\u2013b c"], "a-b c", None, exact=True)
v("exact-ignorable-differs", ["foo\u00adbar"], "foobar", None, exact=True)
v("exact-keeps-leading-white-space", ["a  b"], " b", hit(" b", 0, 2, 4), exact=True,
  min_chars=1)
v("exact-no-trim", ["a b"], "a ", hit("a ", 0, 0, 2), exact=True, min_chars=1)
v("exact-case-differs", ["Ab cd"], "ab cd", None, exact=True)
# ---- empty, short, long ----
v("empty-quote", ["anything"], "", None)
v("white-space-only-quote", ["a b"], " \n\t ", None)
v("ignorable-only-quote", ["a b"], "\u200d\u00ad", None)
v("three-characters-is-under-the-default", ["the cat"], "cat", None)
v("three-characters-with-min-chars-3", ["the cat"], "cat", hit("cat", 0, 4, 7), min_chars=3)
v("four-characters-pass-the-default", ["the cats"], "cats", hit("cats", 0, 4, 8))
v("trimmed-before-counting", ["the cat"], "  cat  ", None)
v("at-max-chars", ["x" * 50], "x" * 50, hit("x" * 50, 0, 0, 50), max_chars=50)
v("over-max-chars", ["x" * 51], "x" * 51, None, max_chars=50)
v("the-default-max-is-400", ["y" * 401], "y" * 401, None)
v("400-characters-pass-the-default", ["y" * 400], "y" * 400, hit("y" * 400, 0, 0, 400))
# ---- several hits ----
v("two-hits-in-one-source", ["a cat and a cat"], "a cat", hit("a cat", 0, 0, 5, matches=2))
v("overlapping-hits-count", ["aaa"], "aa", hit("aa", 0, 0, 2, matches=2), min_chars=2)
v("overlapping-hits-in-a-longer-run", ["aaaaa"], "aaa", hit("aaa", 0, 0, 3, matches=3), min_chars=3)
v("hits-in-two-sources", ["no match", "the cat sat", "nothing", "a cat sat down"], "cat sat",
  hit("cat sat", 1, 4, 11, found=[1, 3], matches=2))
v("the-first-source-with-a-hit-describes-it", ["zzzz", "xx cat sat", "cat sat"], "cat sat",
  hit("cat sat", 1, 3, 10, found=[1, 2], matches=2))
v("a-quote-spanning-two-sources-misses", ["the cat", "sat on the mat"], "cat sat on", None)
v("a-source-is-searched-alone", ["end of one cat", "sat start of two"], "cat sat", None)
# ---- offsets are characters ----
v("offsets-in-characters", ["\u00e9\u00e8 \u65e5\u672c\u8a9e is here \U0001f600 ok"], "is here \U0001f600 ok",
  hit("is here \U0001f600 ok", 0, 7, 19))
v("offsets-after-an-astral-character", ["\U0001f600\U0001f600 cat sat"], "cat sat",
  hit("cat sat", 0, 3, 10))
# ---- the text a model was shown ----
v("defused-source-quoted-plain", ["use Vec<T> here"], "use Vec<T> here",
  hit("use Vec<T> here", 0, 0, 15))
v("defused-source-quoted-defused", ["use Vec<T> here"], "use Vec<\\T> here",
  hit("use Vec<T> here", 0, 0, 15))
v("both-forms-are-one-hit", ["Vec<T> and Vec<T>"], "Vec<T>", hit("Vec<T>", 0, 0, 6, matches=2))
v("defused-quote-of-a-closing-tag", ["x </data> y"], "</data>", hit("</data>", 0, 2, 9))
v("defused-quote-of-a-closing-tag-as-shown", ["x </data> y"], "<\\/data>",
  hit("</data>", 0, 2, 9))
v("the-inserted-character-is-not-the-start", ["<tag> x"], "\\tag> x", hit("tag> x", 0, 1, 7),
  min_chars=3)
v("a-live-opener-is-not-defused", ["a < 1 and b"], "a < 1 and b", hit("a < 1 and b", 0, 0, 11))
v("a-source-backslash-is-kept", ["path a\\b here"], "a\\b here", hit("a\\b here", 0, 5, 13))
v("framing-lines-are-not-evidence", ["only the body"], "<data label=\"x\">", None, min_chars=4)


def text():
    return "".join(json.dumps(d, ensure_ascii=False, sort_keys=True) + "\n" for d in V)


def main():
    path = os.path.join(HERE, "vectors.jsonl")
    want = text()
    if "--check" in sys.argv[1:]:
        with open(path, encoding="utf-8", newline="") as f:
            got = f.read()
        if got != want:
            print("conformance/quote/vectors.jsonl differs from gen.py's output; run gen.py")
            return 1
        print(len(V), "vectors match")
        return 0
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(want)
    print(len(V), "vectors")
    return 0


if __name__ == "__main__":
    sys.exit(main())
