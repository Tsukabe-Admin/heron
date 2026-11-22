#!/usr/bin/env python3
"""Builds Heron Caps, the typeface of the window's headings, from the lettering of the name
in Heron's logo: wide capitals with one heavy stroke, corners cut at an angle, and pieces set
apart by small gaps like a stencil.

    ./heron-caps.py        writes HeronCaps.ttf beside this file (needs python-fonttools)

The font file cannot be changed by hand: change a letter here and build it again.

Every letter is drawn on the same grid: 100 units tall, strokes 20 thick, corners cut by 14,
gaps of 8. A letter is a list of pieces; a piece is a line down the middle of a stroke ("line"),
the same closed into a ring ("ring"), or an outline given outright ("shape", for slanted
strokes, whose ends are cut level). The small letters are the capitals again, so text set in
this typeface reads as capitals whatever case it was written in. It has the letters A to Z and
the space, nothing else: it is for a few short headings.
"""
import math
import os

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

STROKE = 20
BETWEEN = 18      # room between two letters
SPACE = 46
UNIT = 7          # font units per grid unit: capitals 700 of 1000

LETTERS = {
    "A": (104, [("shape", [(0, 100), (22, 100), (63, 0), (41, 0)]), ("shape", [(104, 100), (82, 100), (41, 0), (63, 0)]),
                ("line", [(38, 90), (86, 90)])]),
    "B": (94, [("line", [(10, 0), (10, 100)]), ("line", [(28, 50), (72, 50)]),
               ("line", [(28, 10), (70, 10), (84, 24), (84, 36), (72, 50), (84, 64), (84, 76), (70, 90), (28, 90)])]),
    "C": (90, [("line", [(90, 10), (24, 10), (10, 24), (10, 76), (24, 90), (90, 90)])]),
    "D": (98, [("line", [(10, 0), (10, 100)]), ("line", [(28, 10), (74, 10), (88, 24), (88, 76), (74, 90), (28, 90)])]),
    "E": (86, [("line", [(86, 10), (24, 10), (10, 24), (10, 76), (24, 90), (86, 90)]), ("line", [(36, 50), (78, 50)])]),
    "F": (84, [("line", [(84, 10), (24, 10), (10, 24), (10, 100)]), ("line", [(28, 50), (70, 50)])]),
    "G": (96, [("line", [(90, 10), (24, 10), (10, 24), (10, 76), (24, 90), (72, 90), (86, 76), (86, 50), (54, 50)])]),
    "H": (96, [("line", [(10, 0), (10, 100)]), ("line", [(86, 0), (86, 100)]), ("line", [(28, 50), (68, 50)])]),
    "I": (60, [("line", [(30, 0), (30, 100)]), ("line", [(0, 10), (60, 10)]), ("line", [(0, 90), (60, 90)])]),
    "J": (80, [("line", [(70, 0), (70, 76), (56, 90), (24, 90), (10, 76), (10, 62)])]),
    "K": (96, [("line", [(10, 0), (10, 100)]), ("shape", [(28, 50), (54, 50), (96, 0), (70, 0)]),
               ("shape", [(28, 50), (54, 50), (96, 100), (70, 100)])]),
    "L": (80, [("line", [(10, 0), (10, 76), (24, 90), (80, 90)])]),
    "M": (116, [("line", [(10, 0), (10, 100)]), ("line", [(106, 0), (106, 100)]),
                ("shape", [(0, 0), (22, 0), (69, 100), (47, 100)]), ("shape", [(116, 0), (94, 0), (47, 100), (69, 100)])]),
    "N": (100, [("shape", [(0, 0), (26, 0), (80, 73), (80, 0), (100, 0), (100, 100), (74, 100), (20, 27), (20, 100), (0, 100)])]),
    "O": (100, [("ring", [(24, 10), (76, 10), (90, 24), (90, 76), (76, 90), (24, 90), (10, 76), (10, 24)])]),
    "P": (96, [("line", [(0, 10), (42, 10)]), ("line", [(10, 30), (10, 100)]),
               ("line", [(52, 10), (72, 10), (86, 24), (86, 40), (74, 52), (28, 52)])]),
    "Q": (104, [("ring", [(24, 10), (76, 10), (90, 24), (90, 76), (76, 90), (24, 90), (10, 76), (10, 24)]),
                ("shape", [(58, 70), (82, 70), (104, 100), (80, 100)])]),
    "R": (98, [("line", [(0, 10), (42, 10)]), ("line", [(10, 30), (10, 100)]),
               ("line", [(52, 10), (72, 10), (86, 24), (86, 40), (74, 52), (28, 52)]),
               ("shape", [(44, 62), (70, 62), (98, 100), (72, 100)])]),
    "S": (92, [("line", [(88, 10), (24, 10), (10, 24), (10, 36), (24, 50), (68, 50), (82, 64), (82, 76), (68, 90), (4, 90)])]),
    "T": (92, [("line", [(0, 10), (92, 10)]), ("line", [(46, 28), (46, 100)])]),
    "U": (96, [("line", [(10, 0), (10, 76), (24, 90), (72, 90), (86, 76), (86, 0)])]),
    "V": (104, [("shape", [(0, 0), (22, 0), (63, 100), (41, 100)]), ("shape", [(104, 0), (82, 0), (41, 100), (63, 100)])]),
    "W": (132, [("shape", [(0, 0), (22, 0), (48, 100), (26, 100)]), ("shape", [(55, 0), (77, 0), (48, 100), (26, 100)]),
                ("shape", [(55, 0), (77, 0), (106, 100), (84, 100)]), ("shape", [(132, 0), (110, 0), (84, 100), (106, 100)])]),
    "X": (100, [("shape", [(0, 0), (24, 0), (100, 100), (76, 100)]), ("shape", [(100, 0), (76, 0), (0, 100), (24, 100)])]),
    "Y": (100, [("shape", [(0, 0), (24, 0), (63, 52), (37, 52)]), ("shape", [(100, 0), (76, 0), (37, 52), (63, 52)]),
                ("line", [(50, 60), (50, 100)])]),
    "Z": (92, [("line", [(0, 10), (92, 10)]), ("line", [(0, 90), (92, 90)]), ("shape", [(56, 28), (92, 28), (36, 72), (0, 72)])]),
}


def beside(points, closed, by):
    """The line `by` units to one side of a line through `points`, with pointed joins."""
    count = len(points)
    normals = []
    for i in range(count if closed else count - 1):
        (ax, ay), (bx, by_) = points[i], points[(i + 1) % count]
        length = math.hypot(bx - ax, by_ - ay)
        normals.append((-(by_ - ay) / length, (bx - ax) / length))
    out = []
    for i, (x, y) in enumerate(points):
        if closed or 0 < i < count - 1:
            (ax, ay), (bx, by_) = normals[i - 1], normals[i % len(normals)]
            k = by / (1 + ax * bx + ay * by_)
            out.append((x + (ax + bx) * k, y + (ay + by_) * k))
        else:
            nx, ny = normals[0] if i == 0 else normals[-1]
            out.append((x + nx * by, y + ny * by))
    return out


def area(points):
    return sum(ax * by - bx * ay for (ax, ay), (bx, by) in zip(points, points[1:] + points[:1])) / 2


def outlines(pieces):
    """The outlines of a letter's pieces as (points, is a hole)."""
    out = []
    for kind, points in pieces:
        if kind == "shape":
            out.append((points, False))
        elif kind == "line":
            out.append((beside(points, False, STROKE / 2) + beside(points, False, -STROKE / 2)[::-1], False))
        else:
            a, b = beside(points, True, STROKE / 2), beside(points, True, -STROKE / 2)
            outer, inner = (a, b) if abs(area(a)) > abs(area(b)) else (b, a)
            out += [(outer, False), (inner, True)]
    return out


def glyph(pieces):
    """A letter as a font glyph. Solid outlines all run one way round and holes the other, so
    that pieces lying over one another fill as one shape."""
    pen = TTGlyphPen(None)
    for points, hole in outlines(pieces):
        points = [(round(x * UNIT), round((100 - y) * UNIT)) for x, y in points]
        if (area(points) > 0) != hole:
            points.reverse()
        pen.moveTo(points[0])
        for point in points[1:]:
            pen.lineTo(point)
        pen.closePath()
    return pen.glyph()


def build(path):
    order = [".notdef", "space"] + list(LETTERS)
    glyphs = {".notdef": TTGlyphPen(None).glyph(), "space": TTGlyphPen(None).glyph()}
    metrics = {".notdef": (SPACE * UNIT, 0), "space": (SPACE * UNIT, 0)}
    cmap = {ord(" "): "space"}
    for letter, (width, pieces) in LETTERS.items():
        glyphs[letter] = glyph(pieces)
        left = min(x for points, _ in outlines(pieces) for x, _ in points)
        metrics[letter] = ((width + BETWEEN) * UNIT, round(left * UNIT))
        cmap[ord(letter)] = cmap[ord(letter.lower())] = letter
    font = FontBuilder(1000, isTTF=True)
    font.setupGlyphOrder(order)
    font.setupCharacterMap(cmap)
    font.setupGlyf(glyphs)
    font.setupHorizontalMetrics(metrics)
    font.setupHorizontalHeader(ascent=800, descent=-200)
    # Iced does not load a font that lacks a PostScript name.
    font.setupNameTable({"familyName": "Heron Caps", "styleName": "Regular", "fullName": "Heron Caps",
                         "psName": "HeronCaps-Regular", "uniqueFontIdentifier": "Heron Caps 1.000",
                         "copyright": "Drawn for Heron's logo and window. Free to use.",
                         "version": "Version 1.000"})
    font.setupOS2(sTypoAscender=800, sTypoDescender=-200, sTypoLineGap=0, usWinAscent=800, usWinDescent=200,
                  sCapHeight=700, sxHeight=700, usWeightClass=400)
    font.setupPost()
    font.save(path)


if __name__ == "__main__":
    build(os.path.join(os.path.dirname(os.path.abspath(__file__)), "HeronCaps.ttf"))
