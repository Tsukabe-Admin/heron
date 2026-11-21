#!/usr/bin/env python3
"""Measures pictures of the dashboard against the rules in LOOK.md.

    dashboard/measure-look.py picture.png [picture.png ...]

It knows nothing about the program: it only looks at the pixels. For each picture it reports

  papers      the colours that cover large areas (the ground and the open view)
  empty       how much of the picture has nothing on it
  tones       how many strengths of ink the text is in, and the accent colours
  contrast    the weakest contrast any run of text has against its paper
  text sizes  how many different heights the lines of text have

and it fails when a rule is broken: a contrast under 4.5 to 1, more than three text sizes,
more than two papers, more than three strengths of ink, or more than one accent.

How: everything that is not paper is cut into touching groups of pixels (letters, dots).
Letters that stand side by side are joined into runs of text. A run's colour is its
strongest pixel, because the edges of letters are blends with the paper; that is the colour
as it was drawn, which for thin letters is a little weaker than the colour that was asked
for. A run's size is how tall its capitals, digits and letters like "d" are: in a run of
text most letters are small ones ("a", "n", "o"), and the ones clearly taller than those
are all about equally tall whatever the typeface. Signs like "(" and "$" reach higher
still, so the tallest letter would not do. Runs of fewer than five letters are too short
to judge and are left out; so is a run without small letters, or without tall ones, when
it comes to size; and so is a picture shown inside the window (a virtual machine's screen).
"""

import sys

import numpy as np
from PIL import Image

PAPER_SHARE = 0.02  # a colour covering this much of the picture is paper
PICTURE_SIDE = 80  # a touching group larger than this both ways is a picture, not text
LETTERS = 5  # a run needs this many touching groups to be judged
TINT = 30  # an ink whose channels differ by more than this, beyond its paper's, is an accent
GAP = 14  # grey levels further apart than this are different strengths of ink
NEXT_SIZE = 8 / 7  # a line this much taller than the last one is in the next text size
MIN_CONTRAST = 4.5
MAX_SIZES, MAX_PAPERS, MAX_TONES, MAX_ACCENTS = 3, 2, 3, 1


def luminance(colour):
    channels = [c / 255 for c in colour]
    linear = [c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4 for c in channels]
    return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]


def contrast(a, b):
    lighter, darker = sorted((luminance(a), luminance(b)), reverse=True)
    return (lighter + 0.05) / (darker + 0.05)


def name(colour):
    return "#%02x%02x%02x" % tuple(int(c) for c in colour)


def groups_of(mask):
    """Touching groups of true pixels, as (top, bottom, left, right) boxes and a label map."""
    height, width = mask.shape
    labels = np.zeros(mask.shape, dtype=np.int32)
    parent = [0]

    def find(label):
        while parent[label] != label:
            parent[label] = parent[parent[label]]
            label = parent[label]
        return label

    above = []  # the runs of the row above: (start, end, label)
    for y in range(height):
        row = mask[y]
        edges = np.flatnonzero(np.diff(np.concatenate(([0], row.view(np.int8), [0]))))
        runs = []
        for start, end in zip(edges[::2], edges[1::2]):
            label = 0
            for other_start, other_end, other in above:
                if other_start <= end and start <= other_end:  # touching, corners included
                    other = find(other)
                    if label == 0:
                        label = other
                    elif label != other:
                        parent[max(label, other)] = min(label, other)
                        label = min(label, other)
            if label == 0:
                label = len(parent)
                parent.append(label)
            labels[y, start:end] = label
            runs.append((start, end, label))
        above = runs
    roots = np.array([find(label) for label in range(len(parent))])
    labels = roots[labels]
    boxes = {}
    ys, xs = np.nonzero(labels)
    for label, y, x in zip(labels[ys, xs], ys, xs):
        box = boxes.get(label)
        if box is None:
            boxes[label] = [y, y, x, x]
        else:
            box[0], box[1], box[2], box[3] = min(box[0], y), max(box[1], y), min(box[2], x), max(box[3], x)
    return boxes, labels


def measure(path):
    picture = np.asarray(Image.open(path).convert("RGB")).astype(np.int16)
    height, width, _ = picture.shape
    wide = picture.astype(np.uint32)
    packed = (wide[..., 0] << 16) | (wide[..., 1] << 8) | wide[..., 2]
    colours, counts = np.unique(packed, return_counts=True)
    papers = [
        (np.array([c >> 16, (c >> 8) & 255, c & 255]), n / packed.size)
        for c, n in sorted(zip(colours, counts), key=lambda pair: -pair[1])
        if n / packed.size >= PAPER_SHARE
    ]
    is_paper = np.zeros(packed.shape, dtype=bool)
    paper_of = np.full(packed.shape, -1, dtype=np.int8)
    for index, (paper, _) in enumerate(papers):
        here = np.all(np.abs(picture - paper) <= 2, axis=-1)
        is_paper |= here
        paper_of[here] = index

    boxes, labels = groups_of(~is_paper)
    # Pictures inside the window, and the dark rim a compositor leaves in the corners.
    drawn = {}
    for label, (top, bottom, left, right) in boxes.items():
        if bottom - top >= PICTURE_SIDE and right - left >= PICTURE_SIDE:
            is_paper[top : bottom + 1, left : right + 1] = False
            continue
        if top == 0 or left == 0 or bottom == height - 1 or right == width - 1:
            continue
        drawn[label] = (top, bottom, left, right)

    # Join letters into runs of text: next to each other and on the same line.
    order = sorted(drawn, key=lambda label: drawn[label][2])
    run_of = {label: label for label in order}

    def root(label):
        while run_of[label] != label:
            run_of[label] = run_of[run_of[label]]
            label = run_of[label]
        return label

    for index, label in enumerate(order):
        top, bottom, left, right = drawn[label]
        tall = bottom - top + 1
        for other in order[index + 1 :]:
            other_top, other_bottom, other_left, _ = drawn[other]
            other_tall = other_bottom - other_top + 1
            if other_left - right > 0.9 * max(tall, other_tall, 8):
                break
            shared = min(bottom, other_bottom) - max(top, other_top) + 1
            if shared >= 0.5 * min(tall, other_tall):
                run_of[root(other)] = root(label)
    runs = {}
    for label in order:
        runs.setdefault(root(label), []).append(label)

    texts, heights = [], []
    covered = np.zeros(packed.shape, dtype=bool)
    for members in runs.values():
        tops = np.array([drawn[m][0] for m in members])
        bottoms = np.array([drawn[m][1] for m in members])
        left = min(drawn[m][2] for m in members)
        right = max(drawn[m][3] for m in members)
        top, bottom = tops.min(), bottoms.max()
        covered[top : bottom + 1, left : right + 1] = True
        around = paper_of[max(top - 2, 0) : bottom + 3, max(left - 2, 0) : right + 3]
        around = around[around >= 0]
        if len(members) < LETTERS or around.size == 0:
            continue
        paper = papers[np.bincount(around).argmax()][0]
        patch = picture[top : bottom + 1, left : right + 1]
        strongest = patch.reshape(-1, 3)[np.abs(patch - paper).sum(axis=-1).argmax()]
        texts.append((tuple(int(c) for c in strongest), tuple(int(c) for c in paper)))
        # The baseline is where most letters end; the few that go lower have tails.
        letters = bottoms[(bottoms - tops + 1) >= 0.5 * (bottoms - tops + 1).max()]
        baseline = np.bincount(letters).argmax()
        tall = (baseline - tops + 1)[np.abs(bottoms - baseline) <= 1]
        small_letter = np.bincount(tall).argmax()
        capitals = tall[tall >= 1.2 * small_letter]
        if len(capitals):
            heights.append(float(np.median(capitals)))

    def few(count):
        return count < max(2, len(texts) // 50)

    # Grey inks differ only in strength: sorted by level, a gap marks the next strength.
    spread = lambda colour: max(colour) - min(colour)
    greys = sorted((sum(c) / 3, c, p) for c, p in texts if spread(c) - spread(p) <= TINT)
    tones = []
    for level, colour, paper in greys:
        if tones and level - tones[-1][-1][0] < GAP:
            tones[-1].append((level, colour, paper))
        else:
            tones.append([(level, colour, paper)])
    tones = [tone for tone in tones if not few(len(tone))]
    # Accents are told apart by which way they lean away from their paper.
    accents = []
    for colour, paper in (text for text in texts if spread(text[0]) - spread(text[1]) > TINT):
        lean = np.subtract(colour, paper) / np.linalg.norm(np.subtract(colour, paper))
        for accent in accents:
            if float(lean @ accent["lean"]) > 0.97:
                accent["runs"].append((colour, paper))
                break
        else:
            accents.append({"lean": lean, "runs": [(colour, paper)]})

    # Sizes: within one size a run with a "d" in it is a little taller than one of capitals
    # and digits only. A height more than a seventh above the last one is the next size.
    sizes = []
    for tall in sorted(heights):
        if sizes and tall <= sizes[-1][-1] * NEXT_SIZE:
            sizes[-1].append(tall)
        else:
            sizes.append([tall])
    sizes = [size for size in sizes if not few(len(size))]

    weakest = min(((contrast(c, p), c, p) for c, p in texts), default=None)
    problems = []
    print(f"{path}  ({width}x{height})")
    print(f"  papers      {len(papers)}: " + ", ".join(f"{name(paper)} {share:.0%}" for paper, share in papers))
    print(f"  empty       {1 - covered.mean():.0%} of the picture has nothing on it")
    print(f"  tones       {len(tones)} strengths of ink, {len(accents)} accent, in {len(texts)} runs of text")
    for tone in tones:
        low = min(contrast(c, p) for _, c, p in tone)
        print(f"              {name(tone[0][1])} to {name(tone[-1][1])}  {len(tone):3} runs  weakest contrast {low:4.1f} : 1")
    for accent in accents:
        low, colour = min((contrast(c, p), c) for c, p in accent["runs"])
        print(f"              {name(colour)} (accent)        {len(accent['runs']):3} runs  weakest contrast {low:4.1f} : 1")
    if weakest:
        print(f"  contrast    weakest of all: {weakest[0]:.1f} : 1  ({name(weakest[1])} on {name(weakest[2])})")
        if weakest[0] < MIN_CONTRAST:
            below = sum(1 for c, p in texts if contrast(c, p) < MIN_CONTRAST)
            problems.append(f"{below} runs of text have a contrast under {MIN_CONTRAST}")
    print(f"  text sizes  {len(sizes)}: " + ", ".join(
        f"{size[0]:.1f} to {size[-1]:.1f} px tall ({len(size)} runs)" for size in sizes))
    for count, most, what in [(len(sizes), MAX_SIZES, "text sizes"), (len(papers), MAX_PAPERS, "papers"),
                              (len(tones), MAX_TONES, "strengths of ink"), (len(accents), MAX_ACCENTS, "accents")]:
        if count > most:
            problems.append(f"{count} {what}, {most} allowed")
    for problem in problems:
        print(f"  BROKEN      {problem}")
    return not problems


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    results = [measure(path) for path in sys.argv[1:]]
    sys.exit(0 if all(results) else 1)
