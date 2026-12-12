"""Erzeugt ../src/quality_text.bin: Textvektoren der Gegensatzpaare für die KI-Bewertung.

Einmalig nötig, wenn sich Prompts oder Modell ändern (danach MODEL_ID in quality.rs erhöhen).
Braucht: pip install numpy onnxruntime tokenizers
Dateien von https://huggingface.co/Xenova/siglip-base-patch16-224 (Apache-2.0):
  onnx/text_model.onnx, tokenizer.json

Aufruf: python -I quality_text.py <text_model.onnx> <tokenizer.json> <ausgabe.bin>
"""
import re
import sys

import numpy as np
import onnxruntime as ort
from tokenizers import Tokenizer

# Reihenfolge wie in quality.rs: Paare 0–1 Qualität, 2–3 Schärfe; je (positiv, negativ)
PAIRS = [
    ("a good photo.", "a bad photo."),
    ("a high quality photo.", "a low quality photo."),
    ("a sharp photo.", "a blurry photo."),
    ("a photo in sharp focus.", "an out of focus photo."),
]


def main():
    model, tok_path, out = sys.argv[1:4]
    tok = Tokenizer.from_file(tok_path)
    sess = ort.InferenceSession(model, providers=["CPUExecutionProvider"])
    vecs = []
    for pair in PAIRS:
        for text in pair:
            # SigLIP: klein, ohne Satzzeichen, auf 64 Token mit ID 1 aufgefüllt
            ids = tok.encode(re.sub(r"[^\w\s]", "", text.lower()).strip()).ids[:64]
            ids += [1] * (64 - len(ids))
            v = sess.run(["pooler_output"], {"input_ids": np.array([ids], dtype=np.int64)})[0][0]
            vecs.append(v / np.linalg.norm(v))
    np.array(vecs, dtype="<f4").tofile(out)
    print(f"{len(vecs)} Vektoren nach {out}")


if __name__ == "__main__":
    main()
