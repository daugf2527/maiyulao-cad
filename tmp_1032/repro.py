import json, os, subprocess, sys, tempfile, ezdxf
from ezdxf.tools.text import plain_mtext
BIN = os.environ["MAIYULAO_CAD_BIN"]
cases = [
  r"C:\\U+0041B", r"50\\U+00B0 C", r"X\\u+0042Y", r"{\\U+0043}Z", r"\U+00B0",
  r"a\U+005CPb", r"\\\U+00B0", r"\\\\U+0041", r"x\U+D83D\U+DE00y", r"{\C1;R\\M+5B0A1}", r"\M+5B0A1",
]
d = ezdxf.new(os.environ.get("VER","R2000")); msp = d.modelspace()
for i,c in enumerate(cases):
    msp.add_mtext(c, dxfattribs={"insert": (0, i*20), "char_height": 2.5})
p = os.path.join(tempfile.mkdtemp(), "t.dxf"); d.saveas(p)
r = subprocess.run([BIN, "query", p, "--type", "MTEXT", "--json", "--limit", "100"], capture_output=True, text=True)
try:
    j = json.loads(r.stdout)
except Exception:
    print(r.stdout[:2000], r.stderr[:2000]); sys.exit(2)
ents = j.get("entities") or j.get("results") or j
if os.environ.get("DUMP"): print(list(j.keys()), "entities" in j)
texts = {}
for e in ents:
    bb = e.get("bbox") or e.get("bounds")
    y = bb[1] if isinstance(bb, list) else (e.get("y") or 0)
    texts[int(round(y/20.0))] = e.get("text")
for i,c in enumerate(cases):
    print(repr(c), "-> cli", repr(texts.get(i)))
