"""Erzeugt ../src/scene_text.bin: ein Textvektor je Szenen-Klasse für die KI-Szenenerkennung.

Einmalig nötig, wenn sich Klassen, Prompts oder Modell ändern (danach MODEL_ID in quality.rs
erhöhen). Reihenfolge und Schlüssel der Klassen müssen zu fotocore::quality_ai::SCENES passen.
Je Klasse werden mehrere Prompts gemittelt (Prompt-Ensemble wie bei CLIP), danach normiert.
Format: Klassen × 768 f32, little-endian.

Braucht: pip install numpy onnxruntime tokenizers
Dateien von https://huggingface.co/Xenova/siglip-base-patch16-224 (Apache-2.0):
  onnx/text_model.onnx, tokenizer.json

Aufruf: python -I scene_text.py <text_model.onnx> <tokenizer.json> <ausgabe.bin>
"""
import re
import sys

import numpy as np
import onnxruntime as ort
from tokenizers import Tokenizer

# (Schlüssel wie in fotocore::quality_ai::SCENES, Prompts)
CLASSES = [
    ("landscape", [
        "a photo of a landscape.",
        "a scenic nature photo.",
        "a photo of mountains.",
        "a photo of a forest.",
        "a photo of a lake and hills.",
        "a photo of the sea and the beach.",
    ]),
    ("city", [
        "a photo of a city.",
        "a photo of a street in a town.",
        "a photo of buildings.",
        "a photo of architecture.",
        "a photo of a church.",
    ]),
    ("portrait", [
        "a portrait photo of a person.",
        "a close-up photo of a face.",
        "a photo of a smiling woman.",
        "a photo of a man.",
        "a photo of a child.",
    ]),
    ("group", [
        "a photo of a group of people.",
        "a photo of a family together.",
        "a photo of friends together.",
        "a photo of a crowd of people.",
    ]),
    ("food", [
        "a photo of food.",
        "a photo of a meal on a plate.",
        "a photo of a dish in a restaurant.",
        "a photo of a cake.",
    ]),
    ("animal", [
        "a photo of an animal.",
        "a photo of a dog.",
        "a photo of a cat.",
        "a photo of a bird.",
        "a photo of a horse.",
        "a photo of wild animals.",
    ]),
    ("macro", [
        "a macro photo.",
        "a close-up photo of a flower.",
        "a photo of a plant.",
        "a close-up photo of an insect.",
        "a detail photo of a small object.",
    ]),
    ("indoor", [
        "a photo of a room.",
        "a photo of an interior.",
        "a photo taken indoors.",
        "a photo of a living room.",
        "a photo of a kitchen.",
    ]),
    ("document", [
        "a photo of a document.",
        "a screenshot of a computer screen.",
        "a screenshot of a software user interface.",
        "a photo of text on paper.",
        "a photo of a receipt.",
        "a scanned page.",
    ]),
    ("sport", [
        "a photo of sports.",
        "a photo of an athlete.",
        "an action photo.",
        "a photo of people playing football.",
        "a photo of skiing.",
    ]),
    ("night", [
        "a photo at night.",
        "a photo of fireworks.",
        "a photo of the night sky with stars.",
        "a photo of city lights at night.",
    ]),
]


def embed(sess, tok, text):
    # SigLIP: klein, ohne Satzzeichen, auf 64 Token mit ID 1 aufgefüllt (wie quality_text.py)
    ids = tok.encode(re.sub(r"[^\w\s]", "", text.lower()).strip()).ids[:64]
    ids += [1] * (64 - len(ids))
    v = sess.run(["pooler_output"], {"input_ids": np.array([ids], dtype=np.int64)})[0][0]
    return v / np.linalg.norm(v)


def main():
    model, tok_path, out = sys.argv[1:4]
    tok = Tokenizer.from_file(tok_path)
    sess = ort.InferenceSession(model, providers=["CPUExecutionProvider"])
    vecs = []
    for key, prompts in CLASSES:
        m = np.mean([embed(sess, tok, p) for p in prompts], axis=0)
        vecs.append(m / np.linalg.norm(m))
        print(f"{key}: {len(prompts)} Prompts")
    np.array(vecs, dtype="<f4").tofile(out)
    print(f"{len(vecs)} Klassen nach {out}")


if __name__ == "__main__":
    main()
