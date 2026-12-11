#!/usr/bin/env python3
"""Measures pictures of the dashboard against the rules in LOOK.md.

    dashboard/measure-look.py [--screen] picture.png [picture.png ...]

It knows nothing about the program: it only looks at the pixels. For each picture it reports

  grounds     the flat colours things lie on, and how much of the picture each covers
  inks        for each ground, the colours text on it is written in
  contrast    the weakest contrast any run of text has against its ground
  text sizes  how many different heights the lines of text have

and it fails when a rule is broken: a ground that is not one of the look's colours, more
inks on a ground than it may carry, a contrast under 4.5 to 1, or more than three text sizes.

How: a ground is a colour that fills a solid block somewhere; a letter never does. Where a
ground lies under a shadow it is still that ground: a shadow only mixes some of its own
dark colour in. Everything else is cut into touching groups of pixels (letters, dashes).
Letters that stand side by side are joined into runs of text. A run's colour is its
strongest pixel, because the edges of letters are blends with the ground; that is the colour
as it was drawn, which for thin letters is a little weaker than the colour that was asked
for. A run's size is how tall its capitals, digits and letters like "d" are: in a run of
text most letters are small ones ("a", "n", "o"), and the ones clearly taller than those
are all about equally tall whatever the typeface. Signs like "(" and "$" reach higher
still, so the tallest letter would not do. Runs of fewer than five letters are too short
to judge and are left out; so is a run without small letters, or without tall ones, when
it comes to size (the headings, which are all capitals, are such runs).

A view of a virtual machine shows its screen, which is a picture with flat colours of its
own. With `--screen`, flat colours that are not the logo's count as such a picture and are
left out; without it they are grounds, and break the first rule.

While a card stands open over the window, the rest lies under a scrim. Every colour of the
look dimmed by it is known, and text on such a ground is left out: it is not there to be read.
"""

import sys

import numpy as np
from PIL import Image

# The colours of the logo, and the tones made from them in both modes (`src/look.rs`).
PALETTE = {
    "paper": (0xEE, 0xEF, 0xEC),
    "ink": (0x1F, 0x24, 0x21),
    "navy": (0x22, 0x3A, 0x70),
    "red": (0xE2, 0x45, 0x2B),
    "yellow": (0xF5, 0xB6, 0x1A),
    "pink": (0xF3, 0xA0, 0xB6),
    "mint": (0x58, 0xBF, 0xAE),
    "green": (0x23, 0x60, 0x3F),
    "well": (0x1A, 0x2D, 0x58),  # what a field in a view lies in
    "plain": (0x2E, 0x47, 0x83),  # a button in a view that is not the one thing to do next
    "deep": (0x13, 0x22, 0x47),  # a removed line in a diff
    "rise": (0x3D, 0x55, 0x90),  # changed words on an added line in a diff
    "dial lit": (0x28, 0x40, 0x7A),  # a dial of the panel under the pointer
    # Day workstation: warm 1980s studio putty wall and warm paper card.
    "light grey": (0xE4, 0xE2, 0xD8),
    "white": (0xF5, 0xF4, 0xEC),
    # Night workstation: midnight studio slate wall and elevated hardware card.
    "night": (0x16, 0x1A, 0x20),
    "dark card": (0x24, 0x29, 0x33),
    # Recessed dark phosphor CRT viewport inside Direction B 3D-clay monitor cards (`src/wall_clay.rs`).
    "crt": (0x12, 0x18, 0x23),
}
# A card's facts lie in a hollow: the card's colour mixed with this share of black.
HOLLOW_FLOOR = 0.11
for card in ("green", "yellow", "pink", "mint", "navy", "white", "dark card"):
    PALETTE[f"{card} hollow"] = tuple(round(c * (1 - HOLLOW_FLOOR)) for c in PALETTE[card])
# How many inks a ground may carry. A wall has two strengths; a view (navy) has two and the
# yellow of words that lead somewhere, and a happening in its hollow the two strengths; the
# card of what is not running is soft when the thing is stopped and full when it ended by
# itself, and so is its hollow; a field has what is typed and its hint.
MOST_INKS = {
    "light grey": 2,
    "night": 2,
    "navy": 3,
    "navy hollow": 2,
    "white": 2,
    "dark card": 2,
    "white hollow": 2,
    "dark card hollow": 2,
    "well": 2,
    "deep": 2,
    "rise": 1,
    "dial lit": 2,
    # Paper + muted slate + up to 3 Rule 2 status accents (mint, pink, yellow) across monitors sharing #121823.
    "crt": 5,
}
MOST_INKS_ELSEWHERE = 1
SHADES = [(0x10, 0x15, 0x12), (0x00, 0x00, 0x00)]  # what shadows are made of, in each mode
SHADED = ["light grey", "night", "navy"]  # the grounds that things stand off, and so throw shadows on
# While a card stands open over the window (`look::scrim`), the rest of it lies under a scrim:
# the mode's shadow colour, 30 % of it in light grey and 60 % in dark. What lies under it is
# not there to be read, so its text is left out. Each mode's scrim only covers the colours that
# mode shows, or a dimmed colour of one mode could be taken for a real one of the other (the
# dark card under the light scrim is exactly the ink).
SCRIMS = {
    # `look::scrim` applies `(0.3 * palette.depth).min(0.6)`: 0.345 on Day (`depth = 1.15`) and 0.60 on Night.
    "light scrim": ((0x10, 0x15, 0x12), 0.345, ("night", "dark card", "dark card hollow", "paper")),
    "dark scrim": ((0x00, 0x00, 0x00), 0.60, ("light grey", "white", "white hollow", "ink")),
}
UNDER_SCRIM = set()
for scrim, (shade, share, not_shown) in SCRIMS.items():
    for word, value in list(PALETTE.items()):
        if word in not_shown or word in UNDER_SCRIM:
            continue
        dimmed = tuple(round(c * (1 - share) + s * share) for c, s in zip(value, shade))
        # Two dimmed colours may look alike (both are left out); a dimmed one and a real one not.
        real = (other for other in PALETTE.items() if other[0] not in UNDER_SCRIM)
        clash = [other for other, known_value in real if max(abs(a - b) for a, b in zip(dimmed, known_value)) <= 3]
        assert not clash, f"{word} under the {scrim} looks like {clash}"
        PALETTE[f"{word} under the {scrim}"] = dimmed
        UNDER_SCRIM.add(f"{word} under the {scrim}")
        if word in ("light grey", "night"):
            SHADED.append(f"{word} under the {scrim}")
DEEPEST = 0.25  # no shadow mixes more than this share of its colour into a ground
BLOCK = (16, 48)  # a colour that fills a block this tall and wide somewhere is a ground
RING_SIDE = 40  # a touching group this tall and as wide as a picture is the edge of a card
NEAR = 3  # channels this close are the same colour
PICTURE_SIDE = 80  # a touching group larger than this both ways is a picture, not text
SAMPLE_SIDE = 10  # a solid block at least this large both ways is a sample of a colour, not a letter
LETTERS = 5  # a run needs this many touching groups to be judged
WORD_TALL = 9  # or, with fewer, to be at least this tall and four times as wide: a word whose letters touch
TINT = 30  # an ink whose channels differ by more than this, beyond its ground's, is a colour
GAP = 20  # grey levels further apart than this are different strengths of ink
NEXT_SIZE = 8 / 7  # a line this much taller than the last one is in the next text size
MIN_CONTRAST = 4.5
MAX_SIZES = 3
# Colours that are only ever drawn on a ground, never written on it: on the navy panel and
# recessed well, mint, pink, and yellow are the segmented LED dials, Pixel LED scope columns,
# and stepped LED Usage bars (yellow is omitted on navy since links in views are yellow).
DRAWN = {
    "navy": ("mint", "pink"),
    "well": ("mint", "pink", "yellow"),
    "deep": ("mint", "pink", "yellow"),
}
GRID_COLOUR = (0x36, 0x4C, 0x7C)  # `look::GRID` dotted oscilloscope lines drawn on `well` / `deep`
DRAWN_NEAR = 40  # an ink this close to a drawn colour is that colour, blended into its ground
DRAWN_MOSTLY = 0.5  # on navy, a drawn stroke blended with its ground
DRAWN_LED_MIN = 0.12  # on well/deep, lower Pixel LED bricks fade down to ~14% alpha


def drawn_on(ink, ground, colour, min_share=DRAWN_MOSTLY):
    """Whether `ink` is `colour` drawn on `ground`: near it, or a blend of the two that is
    at least `min_share` of `colour`, as segmented rings and fading Pixel LED bricks are."""
    if max(abs(int(a) - b) for a, b in zip(ink, colour)) <= DRAWN_NEAR:
        return True
    toward = np.array(colour) - ground
    share = float(np.dot(np.array(ink) - ground, toward) / max(np.dot(toward, toward), 1))
    blend = ground + share * toward
    return min_share <= share <= 1.05 and np.abs(np.array(ink) - blend).max() <= NEAR + 6


def is_scope_grid(ink, ground):
    """Whether `ink` is a dotted oscilloscope `look::GRID` pixel (full or 45% alpha) on `well` or `deep`."""
    if known(ground) not in ("well", "deep"):
        return False
    toward = np.array(GRID_COLOUR) - ground
    share = float(np.dot(np.array(ink) - ground, toward) / max(np.dot(toward, toward), 1))
    blend = ground + share * toward
    return 0.40 <= share <= 1.08 and np.abs(np.array(ink) - blend).max() <= NEAR + 2


def luminance(colour):
    channels = [c / 255 for c in colour]
    linear = [c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4 for c in channels]
    return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]


def contrast(a, b):
    lighter, darker = sorted((luminance(a), luminance(b)), reverse=True)
    return (lighter + 0.05) / (darker + 0.05)


def name(colour):
    return f"#{int(colour[0]):02x}{int(colour[1]):02x}{int(colour[2]):02x}"


def known(colour):
    """What the logo calls `colour`, if it is one of its colours: the nearest one, since the
    hollow of the dark card lies only three levels from the ink."""
    distance, word = min((max(abs(int(a) - b) for a, b in zip(colour, value)), word) for word, value in PALETTE.items())
    return word if distance <= NEAR else None


def fills_a_block(mask):
    """Whether `mask` is true all over some block of `BLOCK` pixels."""
    tall, wide = BLOCK
    sums = np.pad(mask.astype(np.int32), ((1, 0), (1, 0))).cumsum(axis=0).cumsum(axis=1)
    blocks = sums[tall:, wide:] - sums[:-tall, wide:] - sums[tall:, :-wide] + sums[:-tall, :-wide]
    return bool((blocks == tall * wide).any())


def groups_of(mask):
    """Touching groups of true pixels, as (top, bottom, left, right) boxes and a label map."""
    height, _width = mask.shape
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


def inks_of(texts, few):
    """The inks a ground's runs of text are in: greys by strength, colours by hue."""
    spread = lambda colour: max(colour) - min(colour)
    # Grey inks differ only in strength: sorted by level, a gap marks the next strength.
    greys = sorted((sum(c) / 3, c, p) for c, p in texts if spread(c) - spread(p) <= TINT)
    inks = []
    for level, colour, ground in greys:
        if inks and level - inks[-1][-1][0] < GAP:
            inks[-1].append((level, colour, ground))
        else:
            inks.append([(level, colour, ground)])
    inks = [[(c, p) for _, c, p in ink] for ink in inks]
    # Colours are told apart by which way they lean away from their ground.
    leans = []
    for colour, ground in (text for text in texts if spread(text[0]) - spread(text[1]) > TINT):
        lean = np.subtract(colour, ground) / np.linalg.norm(np.subtract(colour, ground))
        for other, runs in leans:
            if float(lean @ other) > 0.97:
                runs.append((colour, ground))
                break
        else:
            leans.append((lean, [(colour, ground)]))
    return [ink for ink in inks + [runs for _, runs in leans] if not few(len(ink))]


def measure(path, screen):
    picture = np.asarray(Image.open(path).convert("RGB")).astype(np.int16)
    height, width, _ = picture.shape
    wide = picture.astype(np.uint32)
    packed = (wide[..., 0] << 16) | (wide[..., 1] << 8) | wide[..., 2]
    colours, counts = np.unique(packed, return_counts=True)
    flat = [
        (np.array([c >> 16, (c >> 8) & 255, c & 255]), n / packed.size)
        for c, n in sorted(zip(colours, counts), key=lambda pair: -pair[1])
        if n >= BLOCK[0] * BLOCK[1] and fills_a_block(packed == c)
    ]
    grounds = [(colour, share) for colour, share in flat if not screen or known(colour)]
    is_ground = np.zeros(packed.shape, dtype=bool)
    ground_of = np.full(packed.shape, -1, dtype=np.int32)
    for index, (ground, _) in enumerate(grounds):
        here = np.all(np.abs(picture - ground) <= 2, axis=-1)
        is_ground |= here
        ground_of[here] = index
    # A ground under a shadow: some share of the shadow's colour is mixed in. The soft edge
    # of a dark letter on a light ground looks the same and goes with it; its core does not.
    for index, (ground, _) in enumerate(grounds):
        if known(ground) not in SHADED:
            continue
        for shade in SHADES:
            toward = np.array(shade) - ground
            most = np.abs(toward).argmax()
            share = (picture[..., most] - ground[most]) / toward[most]
            mixed = ground + share[..., None] * toward
            here = np.all(np.abs(picture - mixed) <= 3, axis=-1) & (share > 0) & (share <= DEEPEST) & ~is_ground
            ground_of[here] = index
            is_ground |= here

    boxes, labels = groups_of(~is_ground)
    # What is not text: pictures inside the window; the edge of a card, should it show as a
    # thin ring around all that is on the card (a letter is never this tall, and a ring is
    # mostly empty inside); the edge of a plate in a card's hollow, a small ring with letters
    # inside it (no letter holds another one); the samples of colour in the key; and the dark
    # rim a compositor leaves in the corners.
    labels_in_order = list(boxes)
    edges = np.array([boxes[label] for label in labels_in_order]).reshape(-1, 4)
    drawn, pictures = {}, np.zeros(packed.shape, dtype=bool)
    for index, (label, (top, bottom, left, right)) in enumerate(zip(labels_in_order, edges)):
        filled = (labels[top : bottom + 1, left : right + 1] == label).mean()
        if bottom - top >= PICTURE_SIDE and right - left >= PICTURE_SIDE and filled >= 0.5:
            pictures[top : bottom + 1, left : right + 1] = True
            continue
        # Small multi-colour 3D clay mascot portrait wells (`26×22 px`) on cards: unlike monochrome
        # text glyphs, a portrait box holds both saturated colour and dark outline pixels.
        w_box, h_box = right - left + 1, bottom - top + 1
        if 18 <= w_box <= 36 and 14 <= h_box <= 30 and filled >= 0.45:
            patch = picture[top : bottom + 1, left : right + 1]
            spread = patch.max(axis=-1) - patch.min(axis=-1)
            if (spread > TINT).sum() >= 20 and (patch.mean(axis=-1) < 60).sum() >= 20:
                pictures[top : bottom + 1, left : right + 1] = True
                continue
        if bottom - top >= RING_SIDE and right - left >= PICTURE_SIDE:
            continue
        # The scroller of a scroll bar: a line this tall and thinner than a sample is no letter.
        # Taken for one, it joins whatever stands beside it over its whole height (the corner
        # ticks and fold marks of the cards in the wall's last column) into one run of "text".
        if bottom - top >= RING_SIDE and right - left + 1 < SAMPLE_SIDE:
            continue
        if min(bottom - top, right - left) + 1 >= SAMPLE_SIDE and filled >= 0.9:
            continue
        if top == 0 or left == 0 or bottom == height - 1 or right == width - 1:
            continue
        inside = (edges[:, 0] > top) & (edges[:, 1] < bottom) & (edges[:, 2] > left) & (edges[:, 3] < right)
        if filled < 0.5 and inside.any():
            continue
        drawn[label] = (int(top), int(bottom), int(left), int(right))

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

    texts, heights = {}, []
    for members in runs.values():
        tops = np.array([drawn[m][0] for m in members])
        bottoms = np.array([drawn[m][1] for m in members])
        left = min(drawn[m][2] for m in members)
        right = max(drawn[m][3] for m in members)
        top, bottom = tops.min(), bottoms.max()
        around = ground_of[max(top - 2, 0) : bottom + 3, max(left - 2, 0) : right + 3]
        around = around[around >= 0]
        # Heavy letters, light on a dark ground, touch one another and make fewer groups than
        # they are letters. A run as long as a word is still judged for its ink; only its size
        # cannot be read off it. Joined letters fill a good part of their box (0.4 to 0.6); the
        # cut-off edge of a card, a thin line, does not (under 0.1).
        tall_run = bottom - top + 1
        full = np.isin(labels[top : bottom + 1, left : right + 1], members).mean()
        is_word = len(members) >= 2 and tall_run >= WORD_TALL and right - left + 1 >= 4 * tall_run and full >= 0.2
        if (
            tall_run < 5
            or (len(members) < LETTERS and not is_word)
            or around.size == 0
            or pictures[top : bottom + 1, left : right + 1].any()
        ):
            continue
        on = int(np.bincount(around).argmax())
        ground = grounds[on][0]
        # Under the scrim of an open card, text is not there to be read.
        if known(ground) in UNDER_SCRIM:
            continue
        # The colour of the letters themselves: what lies between them is not ink, be it the
        # ground or a sample of another colour standing in the same line.
        patch = picture[top : bottom + 1, left : right + 1][np.isin(labels[top : bottom + 1, left : right + 1], members)]
        strongest = patch[np.abs(patch - ground).sum(axis=-1).argmax()]
        ground_name = known(ground)
        drawn_here = (PALETTE[colour] for colour in DRAWN.get(ground_name, ()))
        min_share = DRAWN_LED_MIN if ground_name in ("well", "deep") else DRAWN_MOSTLY
        if is_scope_grid(strongest, ground) or any(
            drawn_on(strongest, ground, colour, min_share) for colour in drawn_here
        ):
            continue
        texts.setdefault(on, []).append((tuple(int(c) for c in strongest), tuple(int(c) for c in ground)))
        if len(members) < LETTERS:
            continue
        # The baseline is where most letters end; the few that go lower have tails.
        letters = bottoms[(bottoms - tops + 1) >= 0.5 * (bottoms - tops + 1).max()]
        baseline = np.bincount(letters).argmax()
        tall = (baseline - tops + 1)[np.abs(bottoms - baseline) <= 1]
        small_letter = np.bincount(tall).argmax()
        capitals = tall[tall >= 1.2 * small_letter]
        if len(capitals):
            heights.append(float(np.median(capitals)))

    every = [text for on in texts.values() for text in on]

    def few(count):
        return count < max(2, len(every) // 50)

    # Sizes: within one size a run with a "d" in it is a little taller than one of capitals
    # and digits only. A height more than a seventh above the last one is the next size.
    sizes = []
    for tall in sorted(heights):
        if sizes and tall <= sizes[-1][-1] * NEXT_SIZE:
            sizes[-1].append(tall)
        else:
            sizes.append([tall])
    sizes = [size for size in sizes if not few(len(size))]

    problems = []
    print(f"{path}  ({width}x{height})")
    print(f"  grounds     {len(grounds)}, with {len(every)} runs of text on them")
    for on, (ground, share) in enumerate(grounds):
        word = known(ground)
        if word is None:
            problems.append(f"a ground of {name(ground)} is not one of the logo's colours")
        inks = inks_of(texts.get(on, []), few)
        said = ", ".join(
            f"{name(max(ink, key=lambda run: contrast(*run))[0])} ({len(ink)} runs, weakest {min(contrast(*run) for run in ink):.1f} : 1)"
            for ink in inks
        )
        print(f"              {word or '?':6} {name(ground)} {share:4.0%}  {said or 'no text'}")
        most = MOST_INKS.get(word, MOST_INKS_ELSEWHERE)
        if len(inks) > most:
            problems.append(f"{len(inks)} inks on {word or name(ground)}, {most} allowed")
    weakest = min(((contrast(c, p), c, p) for c, p in every), default=None)
    if weakest:
        print(f"  contrast    weakest of all: {weakest[0]:.1f} : 1  ({name(weakest[1])} on {name(weakest[2])})")
        if weakest[0] < MIN_CONTRAST:
            below = sum(1 for c, p in every if contrast(c, p) < MIN_CONTRAST)
            problems.append(f"{below} runs of text have a contrast under {MIN_CONTRAST}")
    print(f"  text sizes  {len(sizes)}: " + ", ".join(
        f"{size[0]:.1f} to {size[-1]:.1f} px tall ({len(size)} runs)" for size in sizes))
    if len(sizes) > MAX_SIZES:
        problems.append(f"{len(sizes)} text sizes, {MAX_SIZES} allowed")
    for problem in problems:
        print(f"  BROKEN      {problem}")
    return not problems


if __name__ == "__main__":
    screen = "--screen" in sys.argv[1:]
    paths = [word for word in sys.argv[1:] if word != "--screen"]
    if not paths:
        sys.exit(__doc__)
    results = [measure(path, screen) for path in paths]
    sys.exit(0 if all(results) else 1)
