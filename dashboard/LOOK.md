# The look of Heron's window

The window shows what runs AI on this PC, and it is looked at for a second at a time. The look
follows Japanese minimalism in what it leaves out, not in what it pictures: the page is mostly
empty, a few things sit on it exactly, and nothing is there for decoration.

## Rules

1. **Space separates, nothing else does.** No frames, no boxes, no lines between things. A
   group is a wider gap. The one exception is the open view: it lies on a second, slightly
   different tone of the same paper. A field to type or pick in lies on the first tone
   again, inside the view: the change of tone is its edge, and the text cursor says which
   field is being typed into.
2. **Three text sizes at most**, and two weights. Large is for the one name a part of the
   window is about. Body is for names of things. Small is for facts about them.
3. **Paper and ink, and one accent.** Paper is the ground. Ink comes in three strengths:
   names, facts, and what matters least. The accent has one meaning: something is at work
   right now. Nothing else is coloured, not even a failure: that is said in words. An agent
   that waits on an answer is not at work, so its question gets no accent either: it is
   listed first, above the columns, under "Asks you".
4. **Every text can be read.** Each ink on each paper has a contrast of at least 4.5 to 1.
5. **A proportional typeface for words; mono only for what is typed into a shell**: commands,
   paths and file names. The mono is JetBrains Mono, which the project already carries. The
   proportional one is carried too, because none is installed.
6. **Things line up.** Text starts on a few shared left edges, and numbers end on shared
   right edges.
7. **What runs and what does not are told apart by shape and strength**, not by colour: a
   filled circle and full ink for what runs, a ring and faint ink for what does not.
8. **Words are plain and in sentence case.** Times are "12 min" and "2 h", not timestamps.
9. **Nothing moves by itself.** The window is still until something on this PC changes. The
   one exception is the text cursor, which blinks while a field is being typed into.
10. **What does something is words.** "Start", "Answer", "End it" are links like "close":
    they get stronger under the pointer, and nothing else marks them. Whatever ends
    something asks first, in words, and waits for "Yes, end it".

## Not allowed

- Kanji or kana as decoration; sun, wave or blossom motifs; brush typefaces.
- ASCII boxes, brackets as buttons, meters drawn with characters.
- Rounded cards, shadows, gradients, icons that only decorate.
- A second accent, or the accent used for emphasis.

## The look that was chosen: "Three depths"

Picked by the user from three studies on 2026-11-21 (`pictures/studies/`). The values live in
`src/look.rs`.

- **Layout:** three columns, one for each way a thing can be kept apart from the rest of
  the PC: on this PC, in a container, in a virtual machine. Further right means further
  apart. The view of a clicked thing is a sheet at the right; in a window narrower than
  1150 pixels it takes the place of the wall.
- **Paper:** `#eeefec`, a grey-green white. The sheet is `#e2e4df`.
- **Ink:** `#1f2421` for names, `#434b46` for facts, `#515853` for what matters least. The
  last one is used on the paper only: its thin letters are too weak on the sheet.
- **Accent:** `#23603f`, pine green.
- **Sizes:** 12, 17 and 24 pixels. They are this far apart so that they can be told from
  one another, by eye and by `measure-look.py`.
- **Typefaces:** Zen Kaku Gothic New (regular and medium), by a Japanese foundry, cut down
  to its Latin letters; JetBrains Mono for what is typed into a shell.

## Checking it

`dashboard/measure-look.py picture.png …` measures pictures of the window against rules 1
to 4: papers, empty area, strengths of ink, accents, the weakest contrast and the number of
text sizes. It fails when one is broken. The pictures are taken of the real window with
init-native's `tools/shot.py`. The ones it last passed on are in `pictures/`.

## The logo is not the window

The app icon and the name beside it (`assets/logo/`) follow a brief of their own: Japanese
graphic design of the 1980s and 90s, few shapes and a lot of colour. The heron stands on nine
flat colour squares, after Ikko Tanaka's 1981 poster "Nihon Buyo", and changes ink with the
square it is on. Three of its colours are the window's own: the paper (the middle square), the
ink (the bird) and the pine green (a square). The rules above are for the window and do not
bind the logo; the logo's other colours never come into the window.

The name HERON is drawn, not set in a typeface. It follows the title lettering of the anime
Plastic Memories: wide capitals with one heavy stroke, corners cut at an angle, pieces set
apart by small gaps like a stencil, and two short dashes that stand in for a stroke (the
middle of the E, the top left of the R). The dashes take two colours from the icon's squares,
the same on light and dark pages: the E's is the yellow `#f5b61a`, which shows on both, and
the R's is the pine green `#23603f`, which is dim on a dark page, where the R reads without it.

The files are plain shapes only (no clipping, masks or filters), so GTK's and Qt's SVG code
draw the same picture. `heron-icon.svg` is the app icon, `heron-mark.svg` the bird alone in
the colour of the text around it, `heron-logo-light.svg` and `heron-logo-dark.svg` the icon
with the name for light and dark pages.
