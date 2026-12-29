"""Draws installer/inotch.ico: a dark screen with the notch, as in Settings.

Run once after changing the design (needs Pillow): python installer/make_icon.py
"""
from pathlib import Path

from PIL import Image, ImageDraw

SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
BIG = 1024  # drawn large, then scaled down for smooth edges


def lerp(a, b, t):
    return tuple(round(x + (y - x) * t) for x, y in zip(a, b))


def draw() -> Image.Image:
    img = Image.new("RGBA", (BIG, BIG), (0, 0, 0, 0))
    # Diagonal gradient #5A5A5E -> #1C1C1E, clipped to a rounded square.
    grad = Image.new("RGBA", (BIG, BIG))
    px = grad.load()
    top, bottom = (0x5A, 0x5A, 0x5E), (0x1C, 0x1C, 0x1E)
    for y in range(BIG):
        for x in range(0, BIG, 4):
            c = lerp(top, bottom, min(1.0, (0.35 * x + y) / (1.35 * BIG))) + (255,)
            for dx in range(4):
                px[x + dx, y] = c
    margin = BIG * 0.06
    radius = BIG * 0.22
    mask = Image.new("L", (BIG, BIG), 0)
    ImageDraw.Draw(mask).rounded_rectangle((margin, margin, BIG - margin, BIG - margin), radius, fill=255)
    img.paste(grad, (0, 0), mask)
    d = ImageDraw.Draw(img)
    # Thin light border.
    d.rounded_rectangle((margin, margin, BIG - margin, BIG - margin), radius, outline=(255, 255, 255, 40), width=BIG // 96)
    # The notch: black, hanging from the top edge, rounded at the bottom.
    nw, nh, r = BIG * 0.40, BIG * 0.14, BIG * 0.07
    x0 = (BIG - nw) / 2
    d.rounded_rectangle((x0, margin, x0 + nw, margin + nh), r, fill=(0, 0, 0, 255))
    d.rectangle((x0, margin, x0 + nw, margin + r), fill=(0, 0, 0, 255))
    return img


def main() -> None:
    out = Path(__file__).with_name("inotch.ico")
    big = draw()
    big.save(out, format="ICO", sizes=[(s, s) for s in SIZES])
    print(f"wrote {out}")


if __name__ == "__main__":
    main()
