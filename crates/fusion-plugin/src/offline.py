"""Embedded by fusion-plugin. Text enters through stdin, never command arguments."""
import json
import os
from pathlib import Path
import re
import sys

base = Path(sys.executable).parent
dlls = os.add_dll_directory(str(base / "ctranslate2"))
from ctranslate2._ext import Translator
import sentencepiece as sp

request = json.load(sys.stdin)
english = request["to"] == "en"
folder = base / ("translate-zh_en-1_9" if english else "translate-en_zh-1_9")
codec = sp.SentencePieceProcessor(model_file=str(folder / "sentencepiece.model"))
model = Translator(str(folder / "model"), device="cpu", compute_type="int8",
                   inter_threads=1, intra_threads=min(4, os.cpu_count() or 1))
lines = request["text"].split("\n")
segments = []
owners = []
for i, line in enumerate(lines):
    for part in re.split(r"(?<=[。！？])|(?<=[.!?])\s+", line.strip()):
        tokens = codec.encode(part, out_type=str)
        while tokens:
            cut = len(tokens)
            if cut > 180:
                cut = next((p for p in range(180, 89, -1)
                            if tokens[p].startswith("▁") or tokens[p-1] in "，,;；"), 180)
            segments.append(tokens[:cut])
            owners.append(i)
            tokens = tokens[cut:]

results = model.translate_batch(segments, max_batch_size=8, beam_size=3,
                                max_input_length=0, max_decoding_length=512,
                                repetition_penalty=1.05)
output = [[] for _ in lines]
for owner, result in zip(owners, results, strict=True):
    text = "".join(result.hypotheses[0]).replace("▁", " ").strip()
    if not text:
        raise ValueError("Empty translation")
    output[owner].append(text)
joiner = " " if english else ""
print("\n".join(joiner.join(parts) for parts in output), end="")
