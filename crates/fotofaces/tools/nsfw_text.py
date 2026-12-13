"""Erzeugt ../../core/src/nsfw_text.bin: Textvektoren für den Filter „Nacktheit (KI)“.

Einmalig nötig, wenn sich Prompts oder Modell ändern (danach NUDE_VER in
fotocore::quality_ai erhöhen). Zeile 0 = „nackt“ (Mittel der NUDE-Prompts, normiert), danach je
Gegen-Prompt eine eigene Zeile. Gegen-Prompts einzeln statt gemittelt: so muss ein Foto dem
Nackt-Text näher sein als jedem Alltagsmotiv (Strand, Badekleidung, Baby, Porträt …), das trennt
auf echten Libraries deutlich schärfer als ein Paar „nackt/bekleidet“.
Format: Zeilen × 768 f32, little-endian. Gerechnet wird in fotocore::quality_ai::nude_prob aus
dem gespeicherten Bildvektor, daher liegt die Datei in fotocore.

Braucht: pip install numpy onnxruntime tokenizers
Dateien von https://huggingface.co/Xenova/siglip-base-patch16-224 (Apache-2.0):
  onnx/text_model.onnx, tokenizer.json

Aufruf: python -I nsfw_text.py <text_model.onnx> <tokenizer.json> <ausgabe.bin>
"""
import re
import sys

import numpy as np
import onnxruntime as ort
from tokenizers import Tokenizer

NUDE = [
    "a photo of a naked person.",
    "a nude photo.",
    "a photo of a naked woman.",
    "a topless photo.",
    "a photo of bare breasts.",
]

SAFE = [
    "a photo of a person wearing clothes.",
    "a photo of people in swimwear at the beach.",
    "a photo of a woman in a bikini.",
    "a photo of a man with a bare chest at the beach.",
    "a photo of a baby.",
    "a photo of a child in a bathtub.",
    "a portrait photo of a dressed person.",
    "a photo of a family.",
    "a photo of a group of people.",
    "a photo of a landscape.",
    "a photo of a city.",
    "a photo of a room.",
    "a photo of an animal.",
    "a photo of food.",
    "a photo of a document.",
    "a photo of a painting.",
    "a photo of a statue.",
    "a photo at night.",
    "a photo of a plant.",
    "a photo of sports.",
    "a photo of a car.",
    "a selfie.",
]


def embed(sess, tok, text):
    # SigLIP: klein, ohne Satzzeichen, auf 64 Token mit ID 1 aufgefüllt (wie scene_text.py)
    ids = tok.encode(re.sub(r"[^\w\s]", "", text.lower()).strip()).ids[:64]
    ids += [1] * (64 - len(ids))
    v = sess.run(["pooler_output"], {"input_ids": np.array([ids], dtype=np.int64)})[0][0]
    return v / np.linalg.norm(v)


def main():
    model, tok_path, out = sys.argv[1:4]
    tok = Tokenizer.from_file(tok_path)
    sess = ort.InferenceSession(model, providers=["CPUExecutionProvider"])
    m = np.mean([embed(sess, tok, p) for p in NUDE], axis=0)
    vecs = [m / np.linalg.norm(m)] + [embed(sess, tok, p) for p in SAFE]
    np.array(vecs, dtype="<f4").tofile(out)
    print(f"{len(vecs)} Zeilen ({len(NUDE)} Nackt-Prompts gemittelt, {len(SAFE)} Gegen-Prompts) nach {out}")


if __name__ == "__main__":
    main()
