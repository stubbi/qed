#!/usr/bin/env python3
"""Export the selected QED mark from the same typeface as the site."""
from pathlib import Path
from subprocess import run
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo
import math

from fontTools.pens.boundsPen import BoundsPen
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont

ROOT = Path(__file__).resolve().parents[1]
STATIC = ROOT / "web/static"
OUT = STATIC / "press"


def export_wordmarks():
    font = TTFont(ROOT / "crates/qed-web/og-fonts/stix-600.ttf")
    glyphs = font.getGlyphSet()
    cmap = font.getBestCmap()
    scale = 28 / font["head"].unitsPerEm
    path = SVGPathPen(glyphs)
    bounds = BoundsPen(glyphs)
    x = 0
    for letter in "QED":
        glyph = glyphs[cmap[ord(letter)]]
        transform = (scale, 0, 0, -scale, x, 0)
        for pen in (path, bounds):
            glyph.draw(TransformPen(pen, transform))
        x += glyph.width * scale
    # The selected mark in design.md: a 5 px gap, an 11 px square on the baseline.
    square_x = x + 5
    x_min, y_min, _, y_max = bounds.bounds
    left = math.floor(min(0, x_min)) - 2
    top = math.floor(y_min) - 2
    width = math.ceil(square_x + 11) + 2 - left
    height = math.ceil(max(y_max, 0)) + 2 - top
    for variant, colour in (("on-light", "#201d18"), ("on-dark", "#f5f3ed")):
        svg = (
            f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
            f'viewBox="{left} {top} {width} {height}" role="img" aria-label="QED">'
            f'<title>QED</title><g fill="{colour}"><path d="{path.getCommands()}"/>'
            f'<rect x="{square_x:.5f}" y="-11" width="11" height="11"/></g></svg>\n'
        )
        (OUT / f"qed-wordmark-{variant}.svg").write_text(svg, encoding="utf-8")


def main():
    OUT.mkdir(exist_ok=True)
    export_wordmarks()
    (OUT / "qed-compact-mark.svg").write_bytes((STATIC / "favicon.svg").read_bytes())
    assets = []
    for stem, width in (
        ("qed-wordmark-on-light", 1200),
        ("qed-wordmark-on-dark", 1200),
        ("qed-compact-mark", 512),
    ):
        svg = OUT / f"{stem}.svg"
        png = OUT / f"{stem}.png"
        run(["rsvg-convert", "-w", str(width), "-o", str(png), str(svg)], check=True)
        assets.extend((svg, png))
    assets.append(OUT / "README.txt")
    with ZipFile(OUT / "qed-media-kit.zip", "w") as archive:
        for path in assets:
            # Use fixed metadata so an unchanged set of assets yields the same archive.
            info = ZipInfo(path.name, date_time=(1980, 1, 1, 0, 0, 0))
            archive.writestr(info, path.read_bytes(), compress_type=ZIP_DEFLATED)


if __name__ == "__main__":
    main()
