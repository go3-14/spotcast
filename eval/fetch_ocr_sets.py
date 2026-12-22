#!/usr/bin/env python3
"""Make the OCR benchmark sets: rendered screenshots, rendered scans and real photos.

    python3 eval/fetch_ocr_sets.py                 # download what is missing, then build all sets
    python3 eval/fetch_ocr_sets.py --sets photos   # build one set
    python3 eval/fetch_ocr_sets.py --verify        # check the pinned downloads and every picture's SHA-256

Writes into eval/data/ocr/ (git-ignored, never committed):
    screens/  100 rendered window, column, code and chat pictures (PNG), light, dark or low-contrast grey
    scans/     60 rendered A4 pages at 150 to 200 dpi, rotated, blurred, noisy, unevenly lit, JPEG 40 to 70
    photos/   200 photographs from TextOCR 0.1 val, each with at least 3 Latin words of text
    <set>/manifest.json: a list of {"id", "file", "sha256", "truth"}; "truth" is the text that was drawn
                         or annotated, and the scorer counts its words

Text for screens and scans comes from XQuAD-en (eval/data/text/xquad-en.json, made by
eval/fetch_text_sets.py; that script is run here if the file is missing).

Photos. The TextOCR JSON has no picture URLs, so the pictures come from the official
TextVQA image archive, train_val_images.zip (7 GB, read with HTTP range requests so that
only the chosen members are downloaded). Its member names are train_images/<id>.jpg, and
TextOCR's file names are train/<id>.jpg. Each picture is opened once to check it; a broken
one is replaced by the next in the seeded order and the replacement is recorded in the manifest.

Words for scoring: runs of letters or digits of at least 3 characters, case-folded
(see the scorer in eval/score_ocr.py).

Pillow is needed for rendering. It is installed into eval/data/ocr/venv on first use, never
into the system Python. The downloads use the standard library only.

Licences: see eval/README.md. Pinned sizes and SHA-256 are in the constants below.
"""

import argparse
import hashlib
import io
import json
import os
import random
import re
import subprocess
import sys
import time
import urllib.request
import zipfile
from collections import Counter
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
DATA_DIR = SCRIPT_DIR / "data" / "ocr"
VENV_DIR = DATA_DIR / "venv"
RAW_DIR = DATA_DIR / "raw"
TEXT_JSON = SCRIPT_DIR / "data" / "text" / "xquad-en.json"
FETCH_TEXT = SCRIPT_DIR / "fetch_text_sets.py"

SEED = 20261222
PILLOW_VERSION = "13.0.0"
USER_AGENT = "spotcast-eval"
TIMEOUT_SECONDS = 120
ATTEMPTS = 4

TEXTOCR_URL = "https://dl.fbaipublicfiles.com/textvqa/data/textocr/TextOCR_0.1_val.json"
TEXTOCR_SIZE = 40_028_022
TEXTOCR_SHA256 = "0d04c1c9f5ba99e90be5b0df9ab34f6237b3fbc55443f263133d5c49b6435918"
IMAGES_URL = "https://dl.fbaipublicfiles.com/textvqa/images/train_val_images.zip"
IMAGES_SIZE = 7_072_297_970

FONT_DIR = Path("/usr/share/fonts/liberation")
FONT_FILES = {
    "sans": "LiberationSans-Regular.ttf",
    "sans-bold": "LiberationSans-Bold.ttf",
    "serif": "LiberationSerif-Regular.ttf",
    "mono": "LiberationMono-Regular.ttf",
}

SCREEN_COUNT = 100
SCAN_COUNT = 60
PHOTO_COUNT = 200
SIZES = [(1024, 768), (1280, 800), (1440, 900), (1600, 1000)]
DPIS = [150, 175, 200]
MENUS = ["File", "Edit", "View", "Insert", "Format", "Tools", "Help", "Window"]
WORD = re.compile(r"[^\W_]{3,}")
LATIN_WORD = re.compile(r"[A-Za-z0-9]{3,}")


def die(message):
    print(f"error: {message}", file=sys.stderr)
    sys.exit(1)


def log(message):
    print(message, flush=True)


# ---------------------------------------------------------------- Pillow in a venv

def ensure_pillow(argv):
    """Returns the Pillow module, or re-runs this script under the venv that has it."""
    try:
        import PIL  # noqa: F401
        return
    except ImportError:
        pass
    venv_python = VENV_DIR / "bin" / "python"
    if not venv_python.exists():
        log(f"making {VENV_DIR} with Pillow {PILLOW_VERSION}")
        subprocess.run([sys.executable, "-m", "venv", str(VENV_DIR)], check=True)
        subprocess.run(
            [str(venv_python), "-m", "pip", "install", "--quiet", f"pillow=={PILLOW_VERSION}"],
            check=True,
        )
    os.execv(str(venv_python), [str(venv_python), str(Path(__file__).resolve()), *argv])


# ---------------------------------------------------------------- downloads

def sha256_of(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def fetch_textocr_json():
    """TextOCR 0.1 val annotations: pinned by size and SHA-256."""
    dest = RAW_DIR / "TextOCR_0.1_val.json"
    RAW_DIR.mkdir(parents=True, exist_ok=True)
    if not (dest.exists() and dest.stat().st_size == TEXTOCR_SIZE):
        download(TEXTOCR_URL, dest)
    if dest.stat().st_size != TEXTOCR_SIZE or sha256_of(dest) != TEXTOCR_SHA256:
        dest.unlink(missing_ok=True)
        die("TextOCR JSON does not match its pinned size and SHA-256; it was deleted, run again")
    return dest


def download(url, dest):
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    part = dest.with_name(dest.name + ".part")
    for attempt in range(1, ATTEMPTS + 1):
        try:
            with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS) as r, open(part, "wb") as f:
                while True:
                    block = r.read(1 << 16)
                    if not block:
                        break
                    f.write(block)
            os.replace(part, dest)
            return
        except OSError as e:
            log(f"download attempt {attempt} of {url} failed: {e}")
            time.sleep(2 * attempt)
    part.unlink(missing_ok=True)
    die(f"could not download {url}")


class RangeFile(io.RawIOBase):
    """A read-only file on an HTTP server, for zipfile. Each read is one range request."""

    def __init__(self, url, size):
        self.url, self.size, self.pos = url, size, 0

    def readable(self):
        return True

    def seekable(self):
        return True

    def tell(self):
        return self.pos

    def seek(self, offset, whence=0):
        base = {0: 0, 1: self.pos, 2: self.size}[whence]
        self.pos = base + offset
        return self.pos

    def read(self, n=-1):
        if n is None or n < 0:
            n = self.size - self.pos
        n = min(n, self.size - self.pos)
        if n <= 0:
            return b""
        last = self.pos + n - 1
        request = urllib.request.Request(
            self.url,
            headers={"Range": f"bytes={self.pos}-{last}", "User-Agent": USER_AGENT},
        )
        with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS) as r:
            data = r.read()
        if len(data) != n:
            raise OSError(f"range {self.pos}-{last} returned {len(data)} bytes, not {n}")
        self.pos += n
        return data

    def readinto(self, buf):
        data = self.read(len(buf))
        buf[: len(data)] = data
        return len(data)


def read_member(archive, name):
    """One picture from the archive, with a few attempts (the server can drop a request)."""
    for attempt in range(1, ATTEMPTS + 1):
        try:
            return archive.read(name)
        except (OSError, zipfile.BadZipFile) as e:
            log(f"  retry {attempt} for {name}: {e}")
            time.sleep(2 * attempt)
    return None


def xquad_paragraphs():
    if not TEXT_JSON.exists():
        log("XQuAD-en is missing; running eval/fetch_text_sets.py")
        subprocess.run([sys.executable, str(FETCH_TEXT)], check=True)
    data = json.loads(TEXT_JSON.read_text(encoding="utf-8"))
    paragraphs = [c["text"] for c in sorted(data["corpus"], key=lambda c: str(c["id"])) if c["text"].strip()]
    if len(paragraphs) < 50:
        die("XQuAD-en has too few paragraphs")
    return paragraphs


# ---------------------------------------------------------------- rendering helpers

def words_of(text):
    return text.split()


def take_words(rng, paragraphs, low, high):
    words = words_of(rng.choice(paragraphs))
    k = min(len(words), rng.randint(low, high))
    return " ".join(words[:k])


def wrap(font, text, width):
    lines, current = [], ""
    for word in text.split():
        candidate = word if not current else current + " " + word
        if font.getlength(candidate) <= width:
            current = candidate
        else:
            if current:
                lines.append(current)
            current = word
    if current:
        lines.append(current)
    return lines


THEMES = {
    "light": dict(bg=(255, 255, 255), bar=(236, 236, 236), side=(246, 246, 246), fg=(34, 34, 34),
                  accent=(0, 103, 192), bubble_l=(229, 229, 229), bubble_r=(201, 226, 255)),
    "dark": dict(bg=(30, 30, 30), bar=(45, 45, 48), side=(37, 37, 38), fg=(212, 212, 212),
                 accent=(14, 99, 156), bubble_l=(55, 55, 60), bubble_r=(14, 99, 156)),
    # Low contrast: mid grey text on a light grey background.
    "grey": dict(bg=(226, 226, 226), bar=(214, 214, 214), side=(220, 220, 220), fg=(150, 150, 150),
                 accent=(170, 170, 170), bubble_l=(210, 210, 210), bubble_r=(200, 200, 200)),
}


class Fonts:
    def __init__(self, ImageFont, size):
        self.body = ImageFont.truetype(str(FONT_DIR / FONT_FILES["sans"]), size)
        self.title = ImageFont.truetype(str(FONT_DIR / FONT_FILES["sans-bold"]), size + 2)
        self.mono = ImageFont.truetype(str(FONT_DIR / FONT_FILES["mono"]), size)
        self.serif = ImageFont.truetype(str(FONT_DIR / FONT_FILES["serif"]), size)
        self.size = size


# ---------------------------------------------------------------- screens

def draw_window(d, W, H, rng, fonts, theme, paragraphs, drawn):
    lh = int(fonts.size * 1.45)
    d.rectangle([0, 0, W, 30], fill=theme["bar"])
    title = "Notes - " + take_words(rng, paragraphs, 2, 3)
    d.text((12, 7), title, font=fonts.title, fill=theme["fg"])
    drawn.append(title)
    d.rectangle([0, 30, W, 56], fill=theme["bar"])
    x = 12
    for menu in MENUS[: rng.randint(4, len(MENUS))]:
        d.text((x, 34), menu, font=fonts.body, fill=theme["fg"])
        drawn.append(menu)
        x += int(fonts.body.getlength(menu)) + 22
    d.rectangle([0, 56, 230, H], fill=theme["side"])
    y = 70
    for _ in range(rng.randint(6, 10)):
        item = take_words(rng, paragraphs, 2, 3)
        d.text((14, y), item, font=fonts.body, fill=theme["accent"])
        drawn.append(item)
        y += lh + 8
        if y > H - 40:
            break
    y = 70
    width = W - 260 - 24
    while y < H - 40:
        para = take_words(rng, paragraphs, 25, 70)
        for line in wrap(fonts.body, para, width):
            if y > H - 40:
                break
            d.text((260, y), line, font=fonts.body, fill=theme["fg"])
            drawn.append(line)
            y += lh
        y += lh // 2


def draw_columns(d, W, H, rng, fonts, theme, paragraphs, drawn):
    lh = int(fonts.size * 1.45)
    columns = rng.choice([2, 3])
    gap = 30
    width = (W - 40 - gap * (columns - 1)) // columns
    for c in range(columns):
        x = 20 + c * (width + gap)
        heading = take_words(rng, paragraphs, 2, 4)
        d.text((x, 20), heading, font=fonts.title, fill=theme["accent"])
        drawn.append(heading)
        y = 60
        while y < H - 30:
            para = take_words(rng, paragraphs, 30, 80)
            for line in wrap(fonts.body, para, width):
                if y > H - 30:
                    break
                d.text((x, y), line, font=fonts.body, fill=theme["fg"])
                drawn.append(line)
                y += lh
            y += lh


def draw_code(d, W, H, rng, fonts, theme, paragraphs, drawn):
    lh = int(fonts.size * 1.4)
    d.rectangle([0, 0, W, 26], fill=theme["bar"])
    header = "module " + take_words(rng, paragraphs, 1, 2).replace(" ", "_")
    d.text((10, 5), header, font=fonts.body, fill=theme["fg"])
    drawn.append(header)
    y = 40
    width = W - 60
    while y < H - 20:
        a, b, c = (take_words(rng, paragraphs, 1, 2).replace(" ", "_") for _ in range(3))
        note = take_words(rng, paragraphs, 4, 12)
        style = rng.randrange(4)
        if style == 0:
            lines = [f"def {a}_{b}({c}):"]
        elif style == 1:
            lines = [f"    # {note}"]
        elif style == 2:
            lines = [f'    return "{note}"']
        else:
            lines = [f"    {a} = compute({b}, {c})"]
        for line in lines:
            for piece in wrap(fonts.mono, line, width):
                if y > H - 20:
                    return
                d.text((30, y), piece, font=fonts.mono, fill=theme["fg"])
                drawn.append(piece)
                y += lh
        if rng.random() < 0.3:
            y += lh // 2


def draw_chat(d, W, H, rng, fonts, theme, paragraphs, drawn):
    lh = int(fonts.size * 1.45)
    d.rectangle([0, 0, W, 34], fill=theme["bar"])
    name = take_words(rng, paragraphs, 2, 2)
    d.text((14, 8), name, font=fonts.title, fill=theme["fg"])
    drawn.append(name)
    y = 50
    side = 0
    while y < H - 60:
        sender = take_words(rng, paragraphs, 1, 2)
        stamp = f"{rng.randint(9, 21)}:{rng.randint(10, 59)}"
        msg_width = int(W * 0.55)
        lines = wrap(fonts.body, take_words(rng, paragraphs, 6, 30), msg_width - 24)
        box_h = lh * (len(lines) + 1) + 12
        x0 = 20 if side == 0 else W - msg_width - 20
        fill = theme["bubble_l"] if side == 0 else theme["bubble_r"]
        d.rounded_rectangle([x0, y, x0 + msg_width, y + box_h], radius=10, fill=fill)
        d.text((x0 + 12, y + 6), sender + "  " + stamp, font=fonts.body, fill=theme["accent"])
        drawn.append(sender)
        drawn.append(stamp)
        yy = y + 6 + lh
        for line in lines:
            d.text((x0 + 12, yy), line, font=fonts.body, fill=theme["fg"])
            drawn.append(line)
            yy += lh
        y += box_h + 14
        side ^= 1


def render_screen(Image, ImageDraw, ImageFont, rng, paragraphs):
    W, H = rng.choice(SIZES)
    theme_name = rng.choice(["light", "dark", "grey"])
    theme = THEMES[theme_name]
    layout = rng.choice(["window", "columns", "code", "chat"])
    size = rng.randint(11, 20)
    fonts = Fonts(ImageFont, size)
    img = Image.new("RGB", (W, H), theme["bg"])
    d = ImageDraw.Draw(img)
    drawn = []
    draw = {"window": draw_window, "columns": draw_columns, "code": draw_code, "chat": draw_chat}[layout]
    draw(d, W, H, rng, fonts, theme, paragraphs, drawn)
    meta = {"layout": layout, "theme": theme_name, "font_px": size, "size": [W, H]}
    return img, drawn, meta


# ---------------------------------------------------------------- scans

def degrade(Image, ImageChops, ImageFilter, rng, page):
    angle = rng.uniform(-1.5, 1.5)
    page = page.rotate(angle, resample=Image.BICUBIC, expand=True, fillcolor=(255, 255, 255))
    page = page.filter(ImageFilter.GaussianBlur(rng.uniform(0.3, 0.8)))
    w, h = page.size
    # Gaussian-like noise from seeded bytes, centred on 128 and scaled down.
    noise = Image.frombytes("L", (w, h), rng.randbytes(w * h))
    noise = noise.point(lambda v: int(128 + (v - 128) * 0.12))
    page = ImageChops.add(page, noise.convert("RGB"), scale=1.0, offset=-128)
    # Uneven light: brightness falls from 100 % at one edge to about 72 % at the other.
    ramp = Image.linear_gradient("L").resize((w, h))
    direction = rng.choice([0, 1])
    if direction:
        ramp = ramp.rotate(90, expand=False)
        ramp = ramp.transpose(Image.FLIP_LEFT_RIGHT)
    light = ramp.point(lambda v: int(184 + v * 71 / 255))
    page = ImageChops.multiply(page, light.convert("RGB"))
    return page


def render_scan(Image, ImageDraw, ImageFont, ImageChops, ImageFilter, rng, paragraphs):
    dpi = rng.choice(DPIS)
    W, H = round(8.27 * dpi), round(11.69 * dpi)
    pt = rng.choice([10, 11, 12])
    px = round(pt * dpi / 72)
    fonts = Fonts(ImageFont, px)
    page = Image.new("RGB", (W, H), (255, 255, 255))
    d = ImageDraw.Draw(page)
    margin = round(0.8 * dpi)
    width = W - 2 * margin
    lh = int(px * 1.35)
    drawn = []
    y = margin
    heading = take_words(rng, paragraphs, 3, 6)
    d.text((margin, y), heading, font=fonts.serif, fill=(20, 20, 20))
    drawn.append(heading)
    y += lh * 2
    while y < H - margin:
        para = take_words(rng, paragraphs, 40, 120)
        for line in wrap(fonts.serif, para, width):
            if y > H - margin:
                break
            d.text((margin, y), line, font=fonts.serif, fill=(20, 20, 20))
            drawn.append(line)
            y += lh
        y += lh // 2
    page = degrade(Image, ImageChops, ImageFilter, rng, page)
    quality = rng.randint(40, 70)
    meta = {"dpi": dpi, "point": pt, "jpeg_quality": quality, "page": [W, H]}
    return page, quality, drawn, meta


# ---------------------------------------------------------------- photos

def photo_candidates(textocr):
    """Ids of pictures with at least three Latin words, in sorted order."""
    per_image = {}
    for ann in textocr["anns"].values():
        if LATIN_WORD.fullmatch(ann["utf8_string"] or ""):
            per_image[ann["image_id"]] = per_image.get(ann["image_id"], 0) + 1
    return sorted(i for i, n in per_image.items() if n >= 3 and i in textocr["imgs"])


def strings_by_image(textocr):
    """Every annotated string of each picture, in annotation order."""
    out = {}
    for ann in textocr["anns"].values():
        out.setdefault(ann["image_id"], []).append(ann["utf8_string"])
    return out


# ---------------------------------------------------------------- manifests

def tokens(text):
    """The scoring words: runs of letters or digits of 3+ characters, case-folded."""
    return WORD.findall(text.casefold())


def write_manifest(set_dir, entries, extra):
    set_dir.mkdir(parents=True, exist_ok=True)
    doc = {"set": set_dir.name, "seed": SEED, "count": len(entries), **extra, "pictures": entries}
    (set_dir / "manifest.json").write_text(json.dumps(doc, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")


def picture_entry(set_dir, name, truth, extra=None):
    entry = {"id": Path(name).stem, "file": name, "sha256": sha256_of(set_dir / name), "truth": truth}
    entry.update(extra or {})
    return entry


# ---------------------------------------------------------------- builders

def build_screens(Image, ImageDraw, ImageFont, paragraphs):
    set_dir = DATA_DIR / "screens"
    rng = random.Random(SEED + 1)
    entries = []
    for i in range(SCREEN_COUNT):
        img, drawn, meta = render_screen(Image, ImageDraw, ImageFont, rng, paragraphs)
        name = f"screen-{i:03d}.png"
        set_dir.mkdir(parents=True, exist_ok=True)
        img.save(set_dir / name, optimize=True)
        entries.append(picture_entry(set_dir, name, "\n".join(drawn), meta))
    write_manifest(set_dir, entries, {"source": "XQuAD-en paragraphs, Liberation fonts"})
    log(f"screens: {len(entries)} pictures")


def build_scans(Image, ImageDraw, ImageFont, ImageChops, ImageFilter, paragraphs):
    set_dir = DATA_DIR / "scans"
    rng = random.Random(SEED + 2)
    entries = []
    for i in range(SCAN_COUNT):
        page, quality, drawn, meta = render_scan(Image, ImageDraw, ImageFont, ImageChops, ImageFilter, rng, paragraphs)
        name = f"scan-{i:03d}.jpg"
        set_dir.mkdir(parents=True, exist_ok=True)
        page.save(set_dir / name, "JPEG", quality=quality)
        entries.append(picture_entry(set_dir, name, "\n".join(drawn), meta))
    write_manifest(set_dir, entries, {"source": "XQuAD-en paragraphs, Liberation Serif"})
    log(f"scans: {len(entries)} pictures")


def build_photos(Image):
    set_dir = DATA_DIR / "photos"
    textocr = json.loads(fetch_textocr_json().read_text(encoding="utf-8"))
    candidates = photo_candidates(textocr)
    strings = strings_by_image(textocr)
    order = list(candidates)
    random.Random(SEED).shuffle(order)
    log(f"photos: {len(candidates)} candidates with 3 or more Latin words")
    archive = zipfile.ZipFile(RangeFile(IMAGES_URL, IMAGES_SIZE))
    set_dir.mkdir(parents=True, exist_ok=True)
    entries, replaced = [], []
    for image_id in order:
        if len(entries) == PHOTO_COUNT:
            break
        member = f"train_images/{image_id}.jpg"
        data = read_member(archive, member)
        try:
            if data is None:
                raise OSError("no data")
            img = Image.open(io.BytesIO(data))
            img.verify()
            img = Image.open(io.BytesIO(data)).convert("RGB")
        except Exception as e:  # any broken picture is replaced, and the replacement recorded
            log(f"  {image_id}: not a usable picture ({e}); replacing it")
            replaced.append(image_id)
            continue
        name = f"{image_id}.jpg"
        img.save(set_dir / name, "JPEG", quality=95)
        entries.append(picture_entry(
            set_dir, name, " ".join(strings.get(image_id, [])),
            {"source": member, "size": list(img.size)},
        ))
        if len(entries) % 25 == 0:
            log(f"  photos: {len(entries)} of {PHOTO_COUNT}")
    if len(entries) < PHOTO_COUNT:
        die(f"only {len(entries)} usable photos; the candidate list is too short")
    write_manifest(set_dir, entries, {
        "source": "TextOCR 0.1 val (CC BY 4.0) with pictures from train_val_images.zip",
        "textocr_sha256": TEXTOCR_SHA256,
        "images_zip_size": IMAGES_SIZE,
        "candidates": len(candidates),
        "replaced": replaced,
    })
    log(f"photos: {len(entries)} pictures, {len(replaced)} replaced")


# ---------------------------------------------------------------- verify

def verify():
    problems = 0
    for name in ["screens", "scans", "photos"]:
        manifest = DATA_DIR / name / "manifest.json"
        if not manifest.exists():
            log(f"{name}: not built yet")
            continue
        doc = json.loads(manifest.read_text(encoding="utf-8"))
        for entry in doc["pictures"]:
            path = DATA_DIR / name / entry["file"]
            if not path.exists() or sha256_of(path) != entry["sha256"]:
                problems += 1
                log(f"{name}: {entry['file']} does not match its SHA-256")
        log(f"{name}: {len(doc['pictures'])} pictures checked")
    raw = RAW_DIR / "TextOCR_0.1_val.json"
    if raw.exists():
        ok = raw.stat().st_size == TEXTOCR_SIZE and sha256_of(raw) == TEXTOCR_SHA256
        log(f"TextOCR JSON: {'ok' if ok else 'DOES NOT MATCH'}")
        problems += 0 if ok else 1
    if problems:
        die(f"{problems} problems")
    log("all checks passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--sets", default="screens,scans,photos")
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    if args.verify:
        verify()
        return
    sets = set(args.sets.split(","))
    ensure_pillow(sys.argv[1:])
    from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

    DATA_DIR.mkdir(parents=True, exist_ok=True)
    paragraphs = xquad_paragraphs()
    if "screens" in sets:
        build_screens(Image, ImageDraw, ImageFont, paragraphs)
    if "scans" in sets:
        build_scans(Image, ImageDraw, ImageFont, ImageChops, ImageFilter, paragraphs)
    if "photos" in sets:
        build_photos(Image)


if __name__ == "__main__":
    main()
