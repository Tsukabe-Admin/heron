# The look of Heron's window

The window shows what runs AI on this PC, and it is looked at for a second at a time. It takes
its look from Heron's logo (`assets/logo/`): flat squares of a few strong colours, as in
Japanese graphic design of the 1980s, and the wide capitals of the name. On the logo the
colours are only colours. In the window each one says something, so that a glance from across
the room is enough to know what every agent is doing.

## Rules

1. **Everything lies on a square of flat colour, and squares touch.** No frames, no lines, no
   gaps between squares, no rounded corners, no shadows, no gradients. Two things in the same
   colour, one under the other, make one larger square; space inside it tells them apart.
2. **A colour says one thing, everywhere.**

   | Colour | Says |
   | --- | --- |
   | green `#23603f` | at work right now |
   | yellow `#f5b61a` | asks you something. In a view: words that do something |
   | pink `#f3a0b6` | an agent has finished and waits for what you tell it next |
   | mint `#58bfae` | runs, with nothing to do |
   | paper `#eeefec` | not running; and the wall where nothing is |
   | navy `#223a70` | open: the thing that was clicked, and its view |
   | ink `#1f2421` | the window itself: the headings and the foot |
   | red `#e2452b` | ended by itself. Only ever a mark, never a ground for words |

3. **One ink on each square.** Paper-coloured on the dark ones (green, navy, ink), ink on the
   light ones (yellow, pink, mint, paper). The two exceptions: what is not running is in a
   fainter ink on its paper; and a view has a second, softer strength for facts and for the
   names of its parts.
4. **Every text can be read.** Each ink has a contrast of at least 4.5 to 1 against its
   square, as it is drawn. That is why red carries no words: neither ink reaches that on it.
5. **Three text sizes at most**, and two weights. Large is for the name a view is about and
   for the headings. Body is for names of things. Small is for facts about them.
6. **Three typefaces, each with one job.** Heron Caps for the four headings of the wall
   ("Asks you", "This PC", "Container", "Virtual PC"): the lettering of the logo's name, made
   into a typeface. It has capitals only and they are wide, so a heading is one or two short
   words. Zen Kaku Gothic New for all other words. JetBrains Mono only for what is typed into
   a shell: commands, paths and file names.
7. **Things line up.** In every square the dash sits on one left edge and the words on a
   second; the headings share the dash's edge.
8. **A dash stands before every name**: the dash of the logo's name. Filled for what runs, an
   outline for what does not, red for what ended by itself. So what runs and what does not
   are told apart by shape too, not by colour alone.
9. **Words are plain and in sentence case.** Times are "12 min" and "2 h", not timestamps.
10. **Nothing moves by itself.** A square changes its colour when the thing changes what it
    does, and at no other time; under the pointer only the pointer changes. The one thing
    that moves is the text cursor, which blinks while a field is being typed into.
11. **What does something is words.** "Start", "Answer", "End it" are words in yellow in a
    view, and turn paper-coloured under the pointer; in the foot it is the other way round.
    Whatever ends something asks first, in words, and waits for "Yes, end it".
12. **A field has no frame.** It lies a step darker than its view: the change of tone is its
    edge, and the text cursor says which field is being typed into.

## Not allowed

- A colour that is not one of the logo's eight, or one of them used for anything but what
  rule 2 says. No colour for decoration or for emphasis.
- Words on red.
- Heron Caps for anything but the headings: it has no digits and no punctuation, and whole
  sentences in it are tiring to read.
- Kanji or kana as decoration; sun, wave or blossom motifs; brush typefaces.
- ASCII boxes, brackets as buttons, meters drawn with characters.
- Icons that only decorate.

## The look that was chosen: "Squares"

Picked by the user from three studies on 2026-11-22 (`pictures/studies/logo-look-*.png`),
after the logo and the name were drawn. It replaced "Three depths" of the day before, which
was paper, ink and one green accent (`pictures/studies/look-study-*.png`). The values live in
`src/look.rs`.

- **Layout:** the wall is three columns of squares, each a third of the wall wide, from edge
  to edge: one for each way a thing can be kept apart from the rest of the PC. Further right
  means further apart. Above them, when an agent asks something, a row with one square for
  each question. A black band holds the headings, a black foot the two ways out of the
  wall. The view of a clicked thing is navy and stands at the right; in a window narrower
  than 1150 pixels it takes the place of the wall.
- **Colours:** the eight of rule 2, and three tones made from them: `#515853`, the faint ink
  for what is not running; `#b9c3dc`, the softer strength in a view; `#1a2d58`, what a field
  lies on.
- **Sizes:** 12, 17 and 24 pixels. They are this far apart so that they can be told from
  one another, by eye and by `measure-look.py`. Heron Caps is set at 26, where its capitals
  are as tall as those of a name at 24.
- **Typefaces:** Heron Caps, built by `assets/fonts/heron-caps.py` from the strokes of the
  name in the logo (a font file cannot be changed by hand: change a letter there and run it
  again); Zen Kaku Gothic New (regular and medium), by a Japanese foundry, cut down to its
  Latin letters; JetBrains Mono.

## Checking it

`dashboard/measure-look.py picture.png …` measures pictures of the window against rules 1 to
5: that every flat colour is one of the logo's, how many inks each carries, the weakest
contrast, and the number of text sizes. It fails when one is broken. A view of a virtual
machine shows that machine's screen, which has colours of its own: such a picture is
measured with `--screen`. The pictures are taken of the real window with init-native's
`tools/shot.py`. The ones it last passed on are in `pictures/`.

Two tests keep the rules in the code: one in `src/look.rs` works out the contrast of every
ink on every ground it is used on, and one in `src/app.rs` says which colour a thing gets
for what it does.

## The logo

The app icon and the name beside it (`assets/logo/`) came first, and the window follows
them. The brief was Japanese graphic design of the 1980s and 90s: few shapes and a lot of
colour. The heron stands on nine flat colour squares, after Ikko Tanaka's 1981 poster "Nihon
Buyo", and changes ink with the square it is on. The window uses the same eight colours and
the same change of ink.

The name HERON is drawn, not set in a typeface. It follows the title lettering of the anime
Plastic Memories: wide capitals with one heavy stroke, corners cut at an angle, pieces set
apart by small gaps like a stencil, and two short dashes that stand in for a stroke (the
middle of the E, the top left of the R). The dashes take two colours from the icon's squares,
the same on light and dark pages: the E's is the yellow `#f5b61a`, which shows on both, and
the R's is the pine green `#23603f`, which is dim on a dark page, where the R reads without it.
Heron Caps gives the rest of the alphabet the same strokes, and the dash before every name in
the window is the name's dash.

The files are plain shapes only (no clipping, masks or filters), so GTK's and Qt's SVG code
draw the same picture. `heron-icon.svg` is the app icon, `heron-mark.svg` the bird alone in
the colour of the text around it, `heron-logo-light.svg` and `heron-logo-dark.svg` the icon
with the name for light and dark pages.
