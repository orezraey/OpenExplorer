"""Makes the installer wizard's images from the app icon (crates/app/assets/icon.png).

    python installer/wizard-images.py

Needs Pillow. Run it again when the icon changes, and commit the PNGs it writes next to this
file:

- wizard-small-N.png: the icon alone on transparency, for the top right corner of the wizard's
  pages (WizardSmallImageFile).
- wizard-image-WxH.png: the icon on a light teal panel, for the left side of the last page
  (WizardImageFile).

One file per display scale, at the sizes Inno Setup 6.6 and newer give those areas (100 % to
250 %): Setup takes the one nearest the area's size on the person's screen.
"""

from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
ICON = HERE.parent / "crates" / "app" / "assets" / "icon.png"

SMALL = [58, 77, 97, 116, 124, 143, 159]
LARGE = [(202, 386), (269, 515), (336, 643), (403, 772), (430, 824), (498, 953), (534, 1022)]

# The panel's gradient, top to bottom: the icon's teal, faint.
TOP = (236, 248, 247)
BOTTOM = (205, 236, 233)


def drawing(icon: Image.Image) -> Image.Image:
    """The icon cropped to a square around its drawing, so it fills the corner's small area."""
    left, top, right, bottom = icon.getbbox()
    cx, cy = (left + right) / 2, (top + bottom) / 2
    side = max(right - left, bottom - top) * 1.04
    return icon.crop((round(cx - side / 2), round(cy - side / 2), round(cx + side / 2), round(cy + side / 2)))


def panel(w: int, h: int, art: Image.Image) -> Image.Image:
    image = Image.new("RGBA", (w, h))
    draw = ImageDraw.Draw(image)
    for y in range(h):
        f = y / (h - 1)
        draw.line([(0, y), (w, y)], fill=tuple(round(a + (b - a) * f) for a, b in zip(TOP, BOTTOM)) + (255,))
    side = round(w * 0.62)
    image.alpha_composite(art.resize((side, side), Image.LANCZOS), ((w - side) // 2, round(h * 0.4 - side / 2)))
    # Opaque: what Setup would draw behind a transparent panel isn't ours to pick.
    return image.convert("RGB")


def main() -> None:
    art = drawing(Image.open(ICON).convert("RGBA"))
    for old in [*HERE.glob("wizard-small-*.png"), *HERE.glob("wizard-image-*.png")]:
        old.unlink()
    for n in SMALL:
        art.resize((n, n), Image.LANCZOS).save(HERE / f"wizard-small-{n}.png", optimize=True)
    for w, h in LARGE:
        panel(w, h, art).save(HERE / f"wizard-image-{w}x{h}.png", optimize=True)


if __name__ == "__main__":
    main()
