"""Differential test of src/tokenizer.rs against Hugging Face's fast tokenizer (the reference the model was trained
and is served with): the same ids for every text, or the differences listed.

Texts: N generated (seeded; mixed scripts, combining marks, zero-width and RTL characters, emoji sequences, odd
whitespace, special tokens, runs long enough to hit the 512 cut, random code points from every plane) plus every
UTF-8 file in the given corpus directories (e.g. fuzz/corpus/tokenizer after `cargo fuzz run tokenizer`).

  cargo build --release --example tokenize
  uv run --no-project --with transformers==5.27.0 --with tokenizers==0.23.3 python -I build/tokenizer_diff.py \
      TARGET_DIR/release/examples/tokenize N [corpus dir ...] [--out mismatches.json]

EMBEDBLAZE_MODEL_DIR must be set for the example. Exit 1 when any ids differ.
"""
import json, os, random, subprocess, sys

REV = "614241f622f53c4eeff9890bdc4f31cfecc418b3"
args = [a for a in sys.argv[1:] if not a.startswith("--out")]
out_path = next((a.split("=", 1)[1] for a in sys.argv[1:] if a.startswith("--out=")), None)
binary, n, dirs = args[0], int(args[1]), args[2:]

R = lambda a, b: [chr(c) for c in range(a, b)]
POOLS = {
    "ascii": list("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.,;:!?'\"()[]{}<>/\\-_=+*&^%$#@~`|"),
    "latin": list("éèêëàâäôöûüçñßøåæœÉÀÇÑ") + R(0x300, 0x370),
    "deva": R(0x900, 0x980) + ["क्ष", "त्र", "ज्ञ", "श्र", "क़", "ड़", "र्", "्"],
    "arabic": R(0x600, 0x700) + ["‏", "‫", "‮", "‬"],
    "cjk": R(0x4E00, 0x4E80) + R(0x3040, 0x30FF) + R(0xAC00, 0xAC40) + ["　"],
    "indic": R(0x0B80, 0x0BFF) + R(0x0E00, 0x0E7F) + R(0x0980, 0x09FF),
    "emoji": ["😀", "👍🏽", "👨‍👩‍👧", "🇳🇵", "❤️", "🏳️‍🌈", "🧑🏿‍💻", "#️⃣", "🎉", "️", "‍"] + R(0x1F600, 0x1F650),
    "zero": ["​", "‌", "‍", "⁠", "﻿", "­", "͏", "᠎"],
    "space": [" ", "  ", "\t", "\n", "\r\n", " ", " ", " ", "　", " ", " ", "\u0085", "\x0b", "\x0c"],
    "special": ["<s>", "</s>", "<unk>", "<pad>", "<mask>", "<s", "</", "<<s>>", "▁", "▁▁"],
    "compat": list("ｆｕｌｌ－ｗｉｄｔｈＡＢＣ１２３ﬁﬂⅫ①㍿㎏") + R(0x1D400, 0x1D440),
    "control": R(0x00, 0x20) + R(0x7F, 0xA0) + ["�", "￹", "\U000e0001", "\U000f0000"],
}
WORDS = ("the leave salary attendance बिदा तलब हाजिरी कर्मचारी कसरी लिने talab pachi kaha garne exportar contraseña "
         "naïve café 給与明細 勤怠 مرحبا 中文 Ελληνικά русский").split()


def any_char(rnd):
    while True:
        c = rnd.randrange(0x110000)
        if not 0xD800 <= c < 0xE000:
            return chr(c)


def text(rnd):
    shape = rnd.random()
    if shape < 0.05:  # one character, repeated past the 512 cut
        return rnd.choice(rnd.choice(list(POOLS.values()))) * rnd.randint(300, 2000)
    if shape < 0.15:  # random code points
        return "".join(any_char(rnd) for _ in range(rnd.randint(1, 60)))
    parts = []
    for _ in range(rnd.randint(0, 40)):
        r = rnd.random()
        if r < 0.3:
            parts.append(rnd.choice(WORDS))
        else:
            pool = POOLS[rnd.choice(list(POOLS))]
            parts.append("".join(rnd.choice(pool) for _ in range(rnd.randint(1, 8))))
        if rnd.random() < 0.6:
            parts.append(rnd.choice(POOLS["space"]))
    return "".join(parts)


rnd = random.Random(20261210)
texts = [text(rnd) for _ in range(n)]
for d in dirs:
    for name in sorted(os.listdir(d)):
        try:
            texts.append(open(os.path.join(d, name), "rb").read().decode("utf-8"))
        except UnicodeDecodeError:
            pass
full = [("query: " if i % 2 else "passage: ") + t for i, t in enumerate(texts)]

from transformers import AutoTokenizer  # noqa: E402 (after the cheap part)

hf = AutoTokenizer.from_pretrained("intfloat/multilingual-e5-small", revision=REV)
assert hf.is_fast
want = hf(full, truncation=True, max_length=512)["input_ids"]
p = subprocess.run([binary], input="\n".join(json.dumps(t) for t in full) + "\n", capture_output=True, text=True,
                   check=True)
got = [json.loads(line) for line in p.stdout.splitlines()]
assert len(got) == len(full), (len(got), len(full))
bad = [{"text": t, "hf": w, "ours": g} for t, w, g in zip(full, want, got) if w != g]
print(json.dumps({"texts": len(full), "generated": n, "from_corpus": len(full) - n, "mismatches": len(bad),
                  "max_ids": max(map(len, want))}))
for b in bad[:10]:
    print("MISMATCH", json.dumps(b["text"][:80]), "\n  hf:  ", b["hf"][:40], "\n  ours:", b["ours"][:40])
if out_path:
    json.dump(bad, open(out_path, "w"), ensure_ascii=False)
sys.exit(1 if bad else 0)
