"""Builds the reference data that the Rust encoders are checked against.

It is deliberately independent of the Rust code: pictures go through Pillow and the
Hugging Face `transformers` processors, text goes through the Hugging Face
tokenizers, and the models run in Python onnxruntime on the SAME full-precision ONNX
files that Rust uses.

Run it from a throwaway environment outside the repo, for example:

    uv run --no-project --with-requirements eval/reference/requirements.txt \
        python -I eval/reference/make_reference.py \
        --clip-dir /path/to/clip --siglip-dir /path/to/siglip \
        --out crates/spotcast-models/tests/fixtures

Each model directory is a snapshot of the pinned Hugging Face repo: it holds
preprocessor_config.json, tokenizer.json, tokenizer_config.json and onnx/.
Fixture pictures are written first (they are synthetic, so no real photos are used),
then reference.json.
"""

import argparse
import json
import math
import os

import numpy as np
import onnxruntime as ort
from PIL import Image, ImageDraw, ImageOps
import PIL
import transformers
from transformers import AutoImageProcessor, AutoTokenizer

# Positions of the pixels kept from each preprocessed picture: 20 x 20 on a grid.
SAMPLE_STEP = 11
SAMPLE_START = 5
SAMPLE_COUNT = 20

LONG_TEXT = " ".join(f"word{i % 17} alpha beta" for i in range(60))

TEXTS = [
    "a photo of a dog",
    "blue t-shirt near slide",
    "Blue T-Shirt NEAR Slide!",
    "Hello, World! It's 3:45pm... (really?) #1 @home",
    "",
    "caf\u00e9 cr\u00e8me br\u00fbl\u00e9e, na\u00efve fa\u00e7ade",
    "\u65e5\u672c\u8a9e\u306e\u30c6\u30ad\u30b9\u30c8 \u732b\u306e\u5199\u771f \u043a\u043e\u0448\u043a\u0430",
    "\U0001F436\U0001F389 dog party \U0001F382",
    LONG_TEXT,
]


# ---------------------------------------------------------------------------
# Synthetic fixtures
# ---------------------------------------------------------------------------

def detailed_canvas(w, h, seed, mode="RGB", noise=0.0):
    """Gradients, fine stripes, thin lines, circles and a lettered corner, so that a
    different resize filter, a flip or a shifted crop all change the pixels."""
    rng = np.random.default_rng(seed)
    x = np.linspace(0, 1, w)[None, :]
    y = np.linspace(0, 1, h)[:, None]
    r = 255 * (0.5 + 0.5 * np.sin(2 * math.pi * (3 * x + y)))
    g = 255 * (x * 0.8 + 0.2 * y) * np.ones_like(y)
    b = 255 * (1 - y) * np.ones_like(x)
    stripes = ((np.arange(w)[None, :] // 3) % 2) * np.ones((h, 1)) * 40
    arr = np.stack([r, g, b], axis=-1) * 0.8 + stripes[..., None]
    if noise:
        arr += rng.normal(0, noise, arr.shape)  # only for JPEG, where it stays small
    img = Image.fromarray(np.clip(arr, 0, 255).astype(np.uint8), "RGB")
    d = ImageDraw.Draw(img)
    for i in range(0, max(w, h), 17):
        d.line([(i, 0), (0, i)], fill=(255, 255, 255), width=1)
        d.line([(w - i, h), (w, h - i)], fill=(0, 0, 0), width=1)
    for k in range(6):
        cx, cy = (k * 97 + 40) % w, (k * 61 + 30) % h
        rad = 8 + 5 * k
        d.ellipse([cx - rad, cy - rad, cx + rad, cy + rad], outline=(255, 0, 0), width=2)
    d.polygon([(0, 0), (w // 5, 0), (0, h // 4)], fill=(255, 220, 0))  # top-left marker
    d.rectangle([w - w // 6, h - h // 8, w - 1, h - 1], fill=(0, 90, 255))  # bottom-right marker
    d.text((w // 3, h // 3), "Spotcast", fill=(10, 10, 10))
    if mode == "L":
        return ImageOps.grayscale(img)
    return img


def make_fixtures(out):
    os.makedirs(out, exist_ok=True)
    detailed_canvas(640, 400, 1, noise=3).save(os.path.join(out, "landscape.jpg"), quality=85)
    detailed_canvas(300, 460, 2).save(os.path.join(out, "portrait.png"), optimize=True)
    detailed_canvas(1000, 48, 3).save(os.path.join(out, "extreme.png"), optimize=True)
    detailed_canvas(120, 90, 4).save(os.path.join(out, "small.png"), optimize=True)
    detailed_canvas(300, 300, 5, mode="L").save(os.path.join(out, "grey.png"), optimize=True)

    # Transparent: opaque stripes on the left, a soft alpha ramp, and a fully clear area
    # whose hidden colour is NOT white, so a wrong background shows up.
    base = detailed_canvas(256, 256, 6).convert("RGBA")
    alpha = np.zeros((256, 256), dtype=np.uint8)
    alpha[:, :64] = 255
    alpha[:, 64:192] = np.linspace(255, 0, 128).astype(np.uint8)[None, :]
    alpha[:, 192:] = 0
    base.putalpha(Image.fromarray(alpha, "L"))
    base.save(os.path.join(out, "transparent.png"), optimize=True)

    # EXIF-rotated: stored as 400x240 with orientation 6, so it displays as 240x400.
    rotated = detailed_canvas(400, 240, 7, noise=3)
    exif = Image.Exif()
    exif[0x0112] = 6
    rotated.save(os.path.join(out, "exif_rotated.jpg"), quality=85, exif=exif)


FIXTURE_NAMES = [
    "landscape.jpg",
    "portrait.png",
    "extreme.png",
    "small.png",
    "grey.png",
    "transparent.png",
    "exif_rotated.jpg",
]


def load_like_a_viewer(path):
    """The rules Spotcast follows: rotate by EXIF, then put transparency on white."""
    img = Image.open(path)
    img.load()
    img = ImageOps.exif_transpose(img)
    if img.mode in ("RGBA", "LA", "PA") or "transparency" in img.info:
        rgba = img.convert("RGBA")
        white = Image.new("RGBA", rgba.size, (255, 255, 255, 255))
        return Image.alpha_composite(white, rgba).convert("RGB")
    return img.convert("RGB")


# ---------------------------------------------------------------------------
# Reference computation
# ---------------------------------------------------------------------------

def session(path):
    so = ort.SessionOptions()
    so.intra_op_num_threads = 4
    return ort.InferenceSession(path, so, providers=["CPUExecutionProvider"])


def unit(v):
    v = np.asarray(v, dtype=np.float64).reshape(-1)
    return (v / np.linalg.norm(v)).astype(np.float32)


def pick(sess, names):
    have = [o.name for o in sess.get_outputs()]
    for n in names:
        if n in have:
            return n
    raise SystemExit(f"none of {names} in outputs {have}")


def round_list(a, digits):
    return [round(float(x), digits) for x in np.asarray(a).reshape(-1)]


def image_reference(model_dir, images, kind):
    processor = AutoImageProcessor.from_pretrained(model_dir, use_fast=False)
    sess = session(os.path.join(model_dir, "onnx", "vision_model.onnx"))
    out_name = pick(sess, ["image_embeds", "pooler_output"])
    result = {}
    ys = [SAMPLE_START + SAMPLE_STEP * i for i in range(SAMPLE_COUNT)]
    for name, img in images.items():
        pv = processor(images=img, return_tensors="np")["pixel_values"].astype(np.float32)
        assert pv.shape == (1, 3, 224, 224), pv.shape
        emb = sess.run([out_name], {"pixel_values": pv})[0]
        sample = pv[0][:, ys][:, :, ys]
        result[name] = {
            "size": list(img.size),
            "channel_mean": round_list(pv[0].mean(axis=(1, 2)), 6),
            "sample": round_list(sample, 5),
            "embedding": round_list(unit(emb), 6),
        }
    return {
        "processor": type(processor).__name__,
        "output": out_name,
        "sample_ys": ys,
        "images": result,
    }


def text_reference(model_dir, kind):
    tok = AutoTokenizer.from_pretrained(model_dir)
    sess = session(os.path.join(model_dir, "onnx", "text_model.onnx"))
    out_name = pick(sess, ["text_embeds", "pooler_output"])
    input_names = [i.name for i in sess.get_inputs()]
    result = []
    for text in TEXTS:
        if kind == "clip":
            enc = tok(text, truncation=True, max_length=77)
        else:
            enc = tok(text.lower(), padding="max_length", truncation=True, max_length=64)
        ids = enc["input_ids"]
        feed = {"input_ids": np.array([ids], dtype=np.int64)}
        if "attention_mask" in input_names:
            feed["attention_mask"] = np.array([enc["attention_mask"]], dtype=np.int64)
        emb = sess.run([out_name], feed)[0]
        result.append({"text": text, "ids": ids, "embedding": round_list(unit(emb), 6)})
    return {"tokenizer": type(tok).__name__, "inputs": input_names, "output": out_name, "texts": result}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--clip-dir")
    ap.add_argument("--siglip-dir")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    make_fixtures(args.out)
    images = {n: load_like_a_viewer(os.path.join(args.out, n)) for n in FIXTURE_NAMES}

    ref = {
        "versions": {
            "transformers": transformers.__version__,
            "pillow": PIL.__version__,
            "onnxruntime": ort.__version__,
            "numpy": np.__version__,
        },
        "sample_step": SAMPLE_STEP,
        "images": FIXTURE_NAMES,
        "texts": TEXTS,
        "models": {},
    }
    for kind, d in (("clip", args.clip_dir), ("siglip2", args.siglip_dir)):
        if d is None:
            continue  # lets one model be checked while the other is still downloading
        ref["models"][kind] = {
            "image": image_reference(d, images, kind),
            "text": text_reference(d, "clip" if kind == "clip" else "siglip2"),
        }

    path = os.path.join(args.out, "reference.json")
    with open(path, "w") as f:
        json.dump(ref, f, separators=(",", ":"), ensure_ascii=True)
    print("wrote", path, os.path.getsize(path), "bytes")


if __name__ == "__main__":
    main()
