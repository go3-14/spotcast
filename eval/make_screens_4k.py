#!/usr/bin/env python3
"""Make the large-screenshot set for the OCR benchmark: 20 screens of 3840 x 2160 pixels with
14 to 20 px text, drawn by the screen generator of eval/fetch_ocr_sets.py.

    eval/data/ocr/screens4k/  (PNG and manifest.json)

It is a separate set, not part of the choice of engine. It measures what the runner does with
pictures larger than its 1920 px detector limit (see the OCR report, the section on large screens).

    python3 eval/make_screens_4k.py [DATA_DIR]        # needs Pillow and eval/data/text/xquad-en.json
"""

import json
import random
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fetch_ocr_sets as fo  # noqa: E402

COUNT = 20
SIZE = (3840, 2160)
FONT_PX = (14, 20)
SEED = fo.SEED + 4


def main():
    from PIL import Image, ImageDraw, ImageFont

    data = Path(sys.argv[1]) if len(sys.argv) > 1 else fo.DATA_DIR
    set_dir = data / "screens4k"
    set_dir.mkdir(parents=True, exist_ok=True)
    paragraphs = fo.xquad_paragraphs()
    rng = random.Random(SEED)
    entries = []
    for i in range(COUNT):
        W, H = SIZE
        theme_name = rng.choice(["light", "dark", "grey"])
        theme = fo.THEMES[theme_name]
        layout = rng.choice(["window", "columns", "code", "chat"])
        size = rng.randint(*FONT_PX)
        fonts = fo.Fonts(ImageFont, size)
        img = Image.new("RGB", (W, H), theme["bg"])
        d = ImageDraw.Draw(img)
        drawn = []
        draw = {"window": fo.draw_window, "columns": fo.draw_columns,
                "code": fo.draw_code, "chat": fo.draw_chat}[layout]
        draw(d, W, H, rng, fonts, theme, paragraphs, drawn)
        name = f"screen4k-{i:03d}.png"
        img.save(set_dir / name, optimize=True)
        entries.append(fo.picture_entry(set_dir, name, "\n".join(drawn),
                                        {"layout": layout, "theme": theme_name, "font_px": size, "size": [W, H]}))
    doc = {"set": "screens4k", "seed": SEED, "count": len(entries),
           "source": "XQuAD-en paragraphs, Liberation fonts, 3840 x 2160", "pictures": entries}
    (set_dir / "manifest.json").write_text(json.dumps(doc, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    print(f"screens4k: {len(entries)} pictures in {set_dir}")


if __name__ == "__main__":
    main()
