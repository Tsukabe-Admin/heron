# The look of Heron's window

The window shows what runs AI on this PC, and it is looked at for a second at a time. It takes
its colours from Heron's logo (`assets/logo/`): the flat, strong colours of Japanese graphic
design of the 1980s. On the logo the colours are only colours. In the window each one says
something, so that a glance from across the room is enough to know what every agent is doing.
Everything that can be clicked stands off the wall a little, like a card on a table. The
window comes in two modes, light grey and dark; the colours that say something are the same
in both.

Heron is made by Skerrie, as Skua and Init Launcher are, and shares with them what makes the
three read as one family: the colours of rule 2 and the two walls, the three text sizes, the
four-pixel steps, the corner ladder and the typefaces a product writes its name in. Those are
Skerrie's design tokens. Heron keeps its own copy, `assets/skerrie/tokens.json`, and `build.rs`
turns it into the constants `src/look.rs` names when the window is built; change a shared value
there, not in the code. The tones Heron mixes from those colours, and every rule below, are
Heron's own.

## Rules

1. **A thing on the wall is a sculpted 3D-clay security-cam monitor, standing off the wall.**
   Each card uses a Blender Cycles 9-slice matte polymer-clay monitor housing (`12 px` rounded
   corners, warm top-left studio bevel light, shaded bottom-right shoulder, and soft drop shadow)
   tinted in its status colour of rule 2, holding a recessed dark phosphor CRT viewport (`#121823`)
   with live sanitized agent activity and a tactile bottom status strip. Active (`at work`) and
   asking (`asks you`) monitors wear crisp `7 px` CCTV corner reticle ticks inside the CRT glass
   echoing Heron Studio, and agent/local-model monitors show their 3D clay (or pixel) Studio mascot
   in a recessed portrait beside their dash. Keep grain and wobbles on the sculpted clay shoulders,
   never behind small lettering.
2. **A colour says one thing, everywhere on the wall.** The key at the foot of the wall says it
   in words, always, so that nobody has to remember it. The one place where colours name
   something else is the panel (rule 13), with its readout in the bar of the tabs: it names its
   colours itself.

   | Colour | Says |
   | --- | --- |
   | green `#23603f` | at work right now |
   | yellow `#f5b61a` | asks you something, or warns you (a plate: a graphics card too hot). In a view: the one thing to do next |
   | pink `#f3a0b6` | an agent has finished and waits for what you tell it next |
   | mint `#58bfae` | runs, with nothing to do |
   | white `#fafbf8`, in dark `#262b28` | not running |
   | navy `#223a70` | open: the thing that was clicked, and its view |
   | red `#e2452b` | ended by itself. Only ever the dash before a name, never a ground for words |
   | the wall and its ink | nothing: the wall, and what is written on it (rule 16) |

3. **One ink on each clay housing; two text strengths plus each monitor's status accent inside the CRT.**
   On the status-coloured clay housing itself: paper-coloured (`#eeefec`) on the dark ones (green,
   navy), ink (`#1f2421`) on the light ones (yellow, pink, mint), and the wall's softer or full
   ink on what is not running. Inside the recessed dark phosphor CRT viewport (`#121823`): primary
   paper (`#eeefec`), muted slate (`#b9c3dc`), and each monitor's own Rule 2 status header accent
   (`#58bfae`, `#f5b61a`, or `#f3a0b6`) — up to five inks across a mixed-status wall, every single
   one exceeding `8 : 1` contrast on `#121823`.
4. **Every text can be read.** Each ink has a contrast of at least 4.5 to 1 against what it
   stands on, as it is drawn, also under the pointer. That is why red carries no words:
   neither ink reaches that on it.
5. **Three text sizes at most.** Large is for the name a view is about. Body is for names: of
   things, of the wall's tabs and of its parts. Small is for facts, for the words on a button,
   and for the first fact of a card, which says what the thing is doing in a heavier weight.
6. **Four typefaces, each with a clear job.** Nunito ExtraBold for names, titles, card
   status lines and buttons, paired with Nunito SemiBold for facts — clean and geometric to match
   Heron Studio's workstation voice. JetBrains Mono Medium for what is typed into a shell:
   commands, paths, file names and numeric tables. All weights are a step heavier than book text
   so small words stay readable on every colour. Skerrie Round for one thing only: the
   product's own name, "Heron" in a capital and small letters, at the top of the wall. It is the
   typeface every Skerrie product writes its name in, and the logo's name is set in it too.
   Skerrie Caps, Skerrie's compact capitals, for one other: the maker's plate on the bezel of a
   view, "HERON PVM-90 // CRT MONITOR". Nothing that is read as a sentence is set in either, no
   heading, and no name that changes (a thing's name, a view's channel tag).
7. **Things line up.** In every card the dash and the hollow sit on one left edge, the name
   on a second; headings, cards, the top line and the key share the wall's left edge.
8. **A dash stands before every name**: the dash of the logo's old, drawn name. Filled for
   what runs, an outline for what does not, red for what ended by itself. So what runs and
   what does not are told apart by shape too, not by colour alone. While a thing is in use
   (rule 10), its dash fades out and back.
9. **What can be clicked answers the pointer.** A card or a button gets a little lighter and
   rises (its shadow grows) under the pointer, and gets darker and sinks while it is pressed.
   A card keeps its colour through this: the colour is what the thing is doing. A dial of the
   panel has no face at rest; under the pointer a lighter navy lies behind it, and while it is
   pressed the navy is pressed in, as deep as a hollow.
10. **Nothing moves by itself when unfocused or idle.** While the window is focused on the Agents
    wall, visible active monitor cards stream throttled, sanitized live activity (`Want::Session`
    thoughts/replies and round-robin `tern capture` pane tails, max 1 capture in flight, skipped
    when a pane's output has not moved, and paused completely the instant the window loses focus).
    The panel waves step every two seconds, and while something is really in use, the small round
    light beside "Heron" and the dash before each active thing fade slowly out and back (1.6 s in
    eight 200 ms steps). Nothing polls or animates while unfocused and idle.

    **Studio is the one exception, and only while it is open.** It is a room to leave on a
    second screen and glance at, so it keeps living behind other windows: one step every
    300 ms while everybody sits, about 17 frames a second only while somebody walks, and the
    typewriter's tick only while a line is being typed. A frozen room would say that nothing
    is going on when something is. Closing Studio ends all three (rule 24).
11. **What does something is a button.** In a view one button is yellow and raised: the one
    thing to do next ("Answer", "Start"). The others lie flat in the view. Words that only
    lead to another view are yellow words. Whatever ends, stops or deletes something, or changes
    what it may use, asks first, in words that say what is lost and what follows, and waits for
    "Yes, end it", "Yes, stop it", "Yes, delete it", "Yes, restore it" or "Yes, change it"; "No"
    leaves everything as it was. What loses nothing (pause, resume, start, take a snapshot, copy
    a file out, unload a model or load it again, accept a warning) is done at once. An agent's
    request to do something (run a command, change
    files) is a question with flat buttons only, one for each answer it takes ("Yes", "Yes, for
    the rest of this session", "No") and "Do not answer": no answer is pushed on the user. An
    answer that grants more than the one request says all it grants and for how long ("Yes, and
    allow every edit for the rest of this session", "… in this project for good (saved in your
    Claude Code settings)"); one that cannot be said plainly is not offered, nor is opencode's
    "always", which would stop it asking in the whole project for good. A request for more
    permissions lists each thing the agent could then do ("It may reach the internet"), then the
    reason it gives. A helper's question says which helper asks ("Its helper "Find the parser"
    wants to run a command: ls"). Typing to an agent in another program's terminal is done only
    when Heron can tell that it shows no question there, where Enter would pick an answer;
    otherwise the view says why in the soft ink instead of offering the field ("It asks you
    something in Tern: answer it there first."). Heron looks again once the words are pasted,
    and presses Enter only when still no question shows; else it leaves them there and says to
    answer in Tern, then press Enter there. A program is called by its own name: "OMP", "Claude
    Code", "Codex", "opencode", "Antigravity", "Antigravity CLI".
12. **A field is a hollow; a wall monitor holds a recessed CRT viewport.** A field lies a step
    darker than its view, with round corners and no frame. Inside each wall monitor card, live
    facts and sanitized terminal/session lines sit in a recessed dark phosphor CRT viewport
    (`#121823`) framed by a light-catching clay lip; beneath the CRT sits a compact strip on the
    clay housing with who started it and raised tactile plates for what it uses. History session
    cards and views keep their card-tinted hollows (`11%` darker than the card or navy).

    **A view is made of hollows too**, pressed into the navy, so that its parts never run
    together. First the thing's facts: what it is doing, in the heavier weight, then each fact
    by its name (started by, program, model, folder, image, uses). Then its buttons, on the
    navy. Then each part under its name in a hollow of its own: a question (its words, then
    each field with its legend), the task, what it said last, what it did last, what runs
    under it; each model a runtime holds, and each graphics card. A model's hollow says where
    it sits ("657 MB in memory, all of it on card 1"), what it reads at once, and how busy and
    fast the runtime is with it where the runtime tells (never guessed); when part of it
    spilled into the PC's memory a yellow plate warns: "48% of it is in the PC's memory: it
    runs slower". Under the plate, in the softer ink, what would move it onto a card, and only
    where that would work. For Ollama, when what the model takes fits beside the 1 GB llama.cpp
    leaves free on a card: "It would fit on card 1 now.", and a flat button "Load it again".
    When it would not fit, no button but what holds each card: "Card 0 has 1.3 GB free: python
    holds 7.3 GB and tern holds 428 MB." For llama.cpp and llama-swap, that it was started so
    (`-ngl` on its command line). Then a flat button "Accept it", for that model on that
    runtime: the plate becomes a plain line in the softer ink ("93% of it is in the PC's
    memory, which you accepted") and the button "Warn again", which takes it back. On the
    runtime's card the yellow plate ("93% in RAM: slower") then becomes a plate of the card's
    own colour under what it uses ("93% in RAM"); the desktop is not told of it, and it is no
    warning in `now.json`. What is accepted is kept in `~/.config/heron/accepted` and holds
    while the model is unloaded and loaded again; it warns again once more than 10 points more
    of the model lie in the PC's memory than were accepted ("90% of it is in the PC's memory,
    more than the 20% you accepted: it runs slower"). After the cards, "Could be loaded": one
    hollow with the models the runtime has and does not hold, under a line saying that what
    each needs is an estimate (its file and a fifth more) and that a card has room for it only
    beside the 1 GB llama.cpp leaves free, each with its size and where it would fit ("needs
    about 1.3 GB: fits on card 1, 10.2 GB free"). Each thing done in a sandbox lies in a hollow
    of its own, like
    a block of code: when, where, how it ended, the command typed, why it was refused; in the
    log a click on it opens that sandbox, and its floor lightens under the pointer. What a
    console or a log printed lies in a code box: the well, a step deeper than a hollow and as
    sharp as a plate (2), in JetBrains Mono.
13. **The panel is the PC's own instruments, on "This PC"**, styled as a 1980s Japanese studio
    rack unit: a raised navy panel with a crisp `1 px` cool bevel, in two groups, each under its
    heading, and under both the span its columns reach back over.

    **On the wall the panel lies folded into a readout**, at the right of the bar of the tabs
    (rule 25): a small raised plate of the panel's navy that says "This PC" and, after a square
    of its colour, how busy the processor and each graphics card are now and how much of each
    one's memory is in use, "CPU 12% · 14.6 GB", "Card 0 27% · 3.0 GB"; in a wall too narrow
    for that, without the memory, and under the tabs where there is no room beside them. A
    graphics card's warning (its yellow plate, below) or a model in the PC's memory (rule 12) puts a
    yellow plate on it, "1 warns". A click opens "This PC": the panel in full, and under it
    the model runtimes, which are what holds the cards' memory. While "This PC" is open the
    readout lies pressed in, as deep as a hollow.

    "How busy", with its legend at
    the right of the heading (each colour with its newest value): how busy the processor and each
    graphics card were, rendered inside a recessed `WELL` oscilloscope screen as **separate
    horizontal Pixel LED lanes** (one recessed `DEEP` track per device — `CPU`, `Card 0`, `Card 1`
    — so traces never overlap or muddy each other: a colour bar and device tag on the left,
    stacked `4×2 px` LED bricks on a `6×3 px` pitch over a pixel-dotted 50% midline with a dim
    `1 px` baseline tick for live `0%` readings and a paper-white peak cap on the newest column,
    and a right-aligned `%` readout). A lane of how busy something was that stayed under a
    quarter, or under a half, for all that it shows is drawn that much closer: its full height
    then stands for a quarter (a half), so that a quiet device still shows what it does, and
    it says so under its tag in the view's ink, "to 25%". A lane of how full a memory was is
    never drawn closer, and neither is one too low for that second line (a short window's). "Memory
    in use": a **segmented LED dial** for each memory — 20 crisp radial LED blocks spanning 270°
    (open at the foot), filled as far as the memory is in use with a paper-white tip tick, with
    only the gigabytes and "GB" inside it, and under it what it is, which one, and its total:
    "RAM", "this PC", "of 30.3 GB"; "RTX 2080 Ti", "card 0", "of 11.0 GB". The legend names a
    card in full, "RTX 2080 Ti (card 0)", where the columns leave room for it, and "Card 0" where
    they do not. A trace and a dial in the same colour are of the same thing: pink the processor
    and the PC's memory, mint card 0, yellow card 1. Under a card's dial a line says how warm it
    is and what it draws, "45 °C, 76 W"; past 85 °C, when the card slows itself down to protect
    itself, or at 95 % of its memory, that line is a yellow plate instead ("87 °C", "96% full").

    **The span** is four choices built like History's (rule 21), "5 min", "1 h", "24 h" and
    "7 days"; the one picked lies pressed in. The window opens on "5 min", the live view: a
    sample every two seconds, evened out over ten seconds. The longer spans draw what was
    written down, a sample a minute (the mean of the window's readings in it): a point at
    least every four pixels, each the mean of its stretch of minutes and not evened out
    further, and a gap wherever nothing was written down (the PC was off or asleep), never a
    line across it. Over them "Memory in use" is waves too, in place of the dials: how full
    each memory was, in the dials' colours, which the legend beside it names; any card
    warning plate still shows beside the span choices (and opens what holds its memory on
    click), while the dials and warmth come back with "5 min". The times under the waves say the
    span in words, "24 h ago", "18 h", "12 h", "6 h", "now"; where they do not all fit, the
    first and "now". While what was written down is read, and where nothing was, the waves'
    place says so in the softer ink. In a window under 700 pixels tall the panel is lower:
    the waves lose their time labels (the heading says the span instead, "How busy, 24 h")
    and the dials their totals, so that the model runtimes still show under it.
14. **Tight hardware corners**, from the ladder the Skerrie products share (2, 4, 8, 16, 24): 8
    for a view sheet, 4 for a card or panel, a button, a field or a card's hollow, 2 for a plate
    in a hollow. What lies inside another thing is never rounder than it.
15. **Words are plain and in sentence case.** Times are "12 min" and "2 h", not timestamps.
16. **Two modes, and only the wall changes.** Day (Light grey): warm 1980s studio putty wall
    `#e4e2d8`, ink `#1f2421`, warm paper cards `#f5f4ec` for what is not running. Night (Dark):
    midnight studio slate wall `#161a20`, the logo's paper `#eeefec` as ink, elevated slate cards
    `#242933` for what is not running. The colours of rule 2 and the navy view are the same in
    both. On the dark wall raised things are lighter than the wall, shadows are black and
    stronger, and the light along a card's top shows more than its shadow. The switches are at
    the foot of the wall, at the right: "Notify me" and "Keep awake", then the mode; pressed in
    when on. The window opens in the mode picked last (kept in `~/.config/heron/look`; switches
    turned off in `~/.config/heron/switched-off`); before anything is picked, in the one the
    desktop prefers.
17. **Every distance is a step of four pixels**: 4, 8, 12, 16, 20, 24, 28 or 32, named once
    in `src/look.rs` (`S4` … `S32`) and used everywhere by name. Small lines of text are 20
    tall, so stacked lines keep the rhythm with no gap between them; a button is 32 tall.
    Space shows what belongs together: a heading is 16 from its cards, two cards 12 apart,
    two sections of the wall 32; in a view the name of a part has 24 above it and 8 below.
    Text never touches a drawn shape: what stands inside a ring keeps clear of it at any width.
18. **A card folds to its name.** At the right of a card's name a small chevron folds the
    card: its hollow goes, and only the dash and the name stay. It points down while the card
    is open and to the right while it is folded, in the card's ink; under the pointer a round
    shade of that ink lies under it. A click on it only folds, and never opens the view. What
    is folded is kept in `~/.config/heron/folded` (the 200 newest), by a name that outlives
    the thing's process: an agent by its harness and folder, a model runtime by its kind.
19. **Clicking any monitor card, Settings, or Give an agent a task opens a centered 70s/80s/90s
    3D-clay CRT security-monitor modal** standing over the full Monitor Wall (up to `740×690 px`),
    replacing the old navy side panel. The sculpted 9-slice clay casing carries the item's status
    colour of rule 2 (or navy for Settings / New Task), with a recessed `#121823` dark phosphor CRT
    screen bay overlaid with curved-tube corner shading, subtle `3 px` CRT scanlines, a glass glint,
    broadcast CCTV viewfinder corner brackets, and a hardware chin with cooling louver slots,
    rotary CRT dials, and a power LED. Everything behind it steps back under the scrim (`look::scrim`),
    and clicking outside the monitor, pressing Close, or hitting Escape closes it cleanly while
    keeping the wall's scroll position untouched. A dial of the panel similarly opens its memory
    holders card over the scrim (680 wide at most), naming the memory, how much is in use, and
    each program holding some with a share bar in the dial's colour.
20. **What an agent wrote is drawn as it wrote it**, the way OMP draws it in a terminal: its
    last words and its task are Markdown. Headings in the heavier weight (the first two levels at 17);
    words slanted; quotes beside a bar; tables over a faint line; `inline code` in JetBrains
    Mono on a chip of the flat button's tone; blocks of code in the code box, each line whole
    and scrolling sideways when it is longer than the room, as in a terminal. Links are yellow
    and underlined, and open in the desktop's browser. Its card shows the first line of it in
    plain words. The model it runs on is the one its session names on its last message.
21. **History is a view over the whole window, and Usage is an instrument in it**, like the
    panel (rule 13). History has three tabs as flat buttons; the open one, and a picked span
    or count, lies pressed in like a hollow. A session is a card as on the wall: in its wall
    colour while an agent on the wall writes it ("Now"), else the card of what does not run,
    with the red dash when it ended by itself (a signal, an error, or never closed); the
    session that is open is navy. Its steps lie each in a hollow of their own, newest at the
    foot, unfolded by a click. Inside Usage, colours name programs, and a legend says which:
    pink OMP, mint Claude Code, yellow Antigravity. Each day is a stack of **stepped LED bricks**
    (`3 px` lit + `1 px` dark gap, bright cap brick on top) inside a recessed `WELL` screen, one
    colour per program stacked on the last over pixel-dotted quarter lines. A list of models,
    folders or sessions is built like the rows of rule 19: a name, a **segmented LED share bar**
    (`look::bar`) as long as its share of the list, and the amount; a session's bar is in its
    program's colour, a model's or a folder's in the view's softer ink. A plan's limit is a
    segmented LED dial like the panel's, in the softer ink, and yellow when OMP warns that it is
    near (rule 2's yellow). Money is said as what it would cost "at API prices", and as paid only
    for a provider the plans file (`~/.config/heron/plans`) says is paid per token; a plan's own
    price stands beside this month's sum, never added to it.

22. **Changes is a view over the whole window**, like History: a files list on the left and one
    file's diff on the right (one at a time under 1150 pixels). Added lines stand up a step on
    `GHOST` (`#2e4783`) with a thin mint left edge and `+` (changed words highlighted on `RISE`
    `#3d5590`); taken-away lines sink a step on `DEEP` (`#132247`) with a thin pink left edge
    and `−` (changed words underlined); unchanged lines lie on the well. A legend at the top
    names mint as "added" and pink as "taken away". Clicking any line number adds a review
    comment sent back to the agent; "Undo this file" and every copy finish choice ("Bring it
    in", "Keep its branch", "Throw it away") ask first.

23. **Heron's own questions ask like an agent's, and nudge no answer.** Its sandbox server asks
    before a tool call the user's rules say to ask about ("Give a new sandbox the whole
    internet?"); its site filter asks when a sandbox tries a site it was not given ("Wants to
    reach pypi.org"). Each is a yellow row under "Asks you" (rule 25), named after the agent or
    the sandbox that asks, "asked 2 min ago, answer it here"; the sandbox's own card turns the
    asking yellow too. In the view, under "It asks you", the question's words lie in a hollow:
    the title, then what it is about in the softer ink. Under it one plain line says when it
    ends ("Refused by itself in 9 min if you do not answer") or how often the sandbox tried
    ("Tried 3 times, last 2 min ago. Its commands get "access denied" until you allow it.").
    A tool question has a field "Say why (the agent reads it)". The answers are flat buttons
    side by side ("Allow", "Allow for this session", "Deny"; "Allow for this sandbox", "Allow
    for every sandbox", "Keep it blocked"): none is yellow, so that a yes is never the easy
    click. A sandbox has at most 8 site questions open; a site it tries beyond them is blocked
    without one, and the newest says so: "And 3 more sites: blocked without a question while it
    has 8 open." A sandbox's card says "3 sites" on a plate when it may reach only named sites,
    and its story lists each site it reached or was kept from, once: "reached pypi.org
    (https)", "blocked example.org (https): not on its list".

24. **Studio is a toggled view over the whole window**, opened from the `Studio` button beside
    `History` or with `heron --studio`. It stays off until opened (so the wall costs no extra
    ticks or CPU while Studio is closed). Inside Studio, an 80s Japanese anime studio stage
    shows each live agent as its mascot with idle breakroom routines, under a three-mode CCTV
    tracker (`Active only`, `All`, `Off`) with a focus lens. Like a virtual machine's screen,
    the stage has colours of its own.

    **Studio is a viewfinder: the picture runs from edge to edge of the window under one
    bar, and the night wall is all that lies around it, in both modes.** The bar holds the
    icon, "Studio", one line of what goes on (a yellow square before "… asks you"), and
    `Full room`, `View` and `Close`. `View` opens what is not needed all the time: the
    camera's switches (in the bar from 1120 pixels of width, else in a row under it) and,
    under the picture, a row of who sits at which desk, yellow for the one that asks. A click
    on a desk, a mascot or a name in that row keeps the camera on it; a second click, `Full
    room` or Escape lets go, and only then does Escape close Studio.

    **A readout lies over the foot of the picture only while there is something to read**: a
    night card beside the lens, never on it, and no label or line is drawn under it. While an
    agent asks, it holds the question: a yellow mark and the mascot on yellow, "… asks you",
    the question and what it would run, drawn in the order it runs. A yes or no, or a pick of
    at most three short answers, is answered there in one click, by buttons as large as one
    another (rule 11), and only where the whole question can be read beside them; anything
    else, and an agent in a terminal, gets "Open its view". With no question, the readout
    types out what the agent the camera is kept on does and thinks. With neither, the picture
    has the window to itself.

    **In a window much taller than the room, the picture lies right under the bar and the
    desks are listed under it**: one that leaves 240 pixels or more free under the picture
    (a window turned upright, a tiled half of a tall screen), while somebody sits at a desk.
    The readout then stands under the picture, not on it, and under the readout a night card
    lists the desks, a line each: the mascot, who it is and "Desk 2 · Thinking" (a yellow
    square before the name of one that asks), then the question it waits on or up to two
    lines of what it last did, thought or said. A line keeps the camera on its desk, as the
    row that `View` opens does elsewhere, and lies in a groove while it does; the list is as
    wide as the readout, 1280 pixels at most, and scrolls where the window is too short for
    all desks. Any other window keeps the picture in its middle.

    **The pixel room is drawn at a whole-number scale**, four times its 320×180 in the window
    Heron opens with, so that every pixel of a sprite is exactly as large as the next; a few
    rows of empty floor and bare wall are cut where that does not quite fit. Only a canvas too
    small for twice the room's size gets it stretched to fit, uneven pixels and all. **The
    clay room takes any scale** and fills the window from side to side at every width: its
    pictures are smooth renders, not pixels, so nothing in them can come out uneven. Where
    everything stands is written once, in `src/studio/room.rs`, for the drawing and the
    walking alike: sprites keep to walkways that are clear of the furniture, a waking agent
    included, and a visitor stands in front of a neighbour's desk, never on it. A sprite
    turns to face the way it walks, and its walk is drawn every 60 ms. What stands on the
    floor is drawn from the back of the room to the front by where its feet are, so that
    whatever is behind something is hidden by it.

    **The lens is the room drawn again**, around the agent the camera follows and twice as
    large as the room; its header prints that number as it comes out of the two scales in
    use, "FOCUS LOCK 2.0x". It lies in the free corner right of the front row, and moves to
    the other corner only when its own subject walks through that one. A label never lies on
    another label, on a tracked box, on an agent that stands or sits, on the lens or on the
    camera's own corner texts, and the leader and the lines to the sandbox rack and the GPU
    station find their way round all of those and round the desks.

25. **The wall is a monitoring station: what asks, then a tab for each kind of thing, then its
    cards in a grid.** It takes three habits from the software that camera stations run,
    because each does a job here, and none of their costume (no camera numbers, no "REC", no
    scanlines: rule 10 and "Not allowed" stand). Studio (rule 24) is the camera picture, to
    watch; the wall is the desk, where every thing is a card with its facts, to read and to
    act on.

    **What asks stays in sight.** Under the top line, "Asks you": a row as wide as the wall
    for each open question, oldest first, yellow like the card of what asks (navy while its
    view is open): the dash and the name of what asks, the question in the heavier weight,
    and at the right since when and where it is answered. The names take one width, so the
    questions line up. The rows do not scroll away with the cards and are there whichever
    tab is open. Two rows at most (one in a window under 700 pixels tall), then "And 3 more:
    press n for the next one."

    **A tab for each kind of thing**, in one bar: "Agents", "Containers" (Incus sandboxes and
    other Incus containers, and Docker containers: a card says which it is) and "Virtual
    machines", which is "VMs" in a wall narrower than 1150 pixels, so that the readout keeps
    its place beside the tabs; at the bar's right the readout that opens "This PC" (rule 13).
    A tab says its name in the body size and, in the softer ink, how many things it holds,
    running or not: as many as it has cards. The open one is
    filled with the wall's ink, as the mode picked is at the foot (rule 16); the others lie
    flat and lighten under the pointer. The window opens on the agents. A tab that holds
    something asking wears a yellow plate, "1 asks", "2 ask": yellow says the same as
    everywhere (rule 2), also on a tab that is not open. Opening a thing by any way (a row of
    "Asks you", a notification, `n`, the command line) shows the tab it is on. `n` goes to the
    next thing that needs you: open questions first, an agent's or a sandbox's, then agents
    that wait for you.

    **The cards of the open tab stand in a grid**, as many in a row as fit at 280 pixels or
    more each (four near-square monitor cards across in the 1280×800 window Heron opens with,
    and two in the narrowest 900×560 window, four at most), under one line
    ("On this PC: an agent sees your files and your network."). Every card of what runs holds a
    fixed-height clipped dark CRT screen (`152 px` tall, up to six wrapped lines of live agent
    activity) and a compact bottom strip so every monitor in a row stands equally tall and a thing
    is found by where it stands. Cards never change places by themselves. An agent that ended by itself
    stays among the agents; a container or a virtual machine that does not run steps back
    under "Not running", as a card of one line. A tab with nothing on it says in one line what
    would show up there and how ("No virtual machine. One shows up here when an agent asks the
    sandbox server for a whole computer."); no empty cards are drawn.

    **A tab says what it cannot show**, under its first line, in the softer ink: a program it
    reads from that is not on this PC ("Docker is not installed.", "Incus is not installed:
    Heron's sandboxes and virtual machines need it.", on "This PC" "nvidia-smi is not
    installed: …"), and one that is there and did not answer, with what it said ("Docker did
    not answer: Cannot connect to the Docker daemon…"). What is not installed is no fault and
    nothing more is said of it; what did not answer is named in the top line too, after how
    many agents there are ("2 agents · Docker did not answer"), never in their place. Tern
    not being there says nothing: it only names the tabs agents run in.

    **An agent is pink or yellow only where Heron is told so**: by its keeper (one Heron
    started), by Tern (one that runs in it), or by the agent itself: Antigravity, and Claude
    Code in any terminal, which writes down for each of its sessions whether it is at work,
    done with its turn, or waits on a permission, a dialog or an answer
    (`<its folder>/sessions/<pid>.json`). What Claude Code waits for is its question, in a few
    words ("It asks for your permission"), answered in its own terminal. Of any other agent
    outside Tern only its processor tells, and its card says "quiet" in mint: a quiet
    processor is no sign that it waits.

## Not allowed

- A colour that is not in rule 2 or one of the tones named in `src/look.rs` / `src/wall_clay.rs`,
  or one of them used for anything but what rule 2 says. No colour for decoration or for emphasis.
- Words on red.
- A coloured shadow; a glow anywhere; a shadow under something that cannot be clicked, other
  than the view, the card over the window, the panel and the plates in a card's hollow/strip and
  on a tab; grain or wobble behind readable text.
- Skerrie Round anywhere but on the product's name; Skerrie Caps anywhere but on the maker's
  plate (rule 6).
- Kanji or kana as decoration; sun, wave or blossom motifs; brush typefaces.
- ASCII boxes, brackets as buttons, meters drawn with characters.
- Decorative icons unrelated to Heron Studio's mascots or the app icon.
## The look that was chosen: "Raised"

Picked by the user from three studies on 2026-11-22 (`pictures/studies/finish-*.png`), with
the wish for a way to see what the colours mean, which became the key. It is the third look in
three days: "Three depths" (paper, ink, one green accent; `look-study-*.png`), then "Squares"
(the logo's colours as flat squares edge to edge, headings in a typeface made from the logo's
lettering; `logo-look-*.png`), which the user found flat and bare, and wanted without the
logo's lettering. The values live in `src/look.rs`.

The same day the user found the text too thin to read, and pointed at the rounded typeface
Goji (a paid one, which cannot be shipped in the app). Of three free ones they picked
Fredoka for names and Nunito for facts (`pictures/studies/type-*.png`; Fredoka has since
given way to the heavier Nunito and is no longer shipped), and wanted a card's
small text set apart from its name and its facts from one another: the hollow, the heavier
first fact and the plates of rule 12 (`pictures/studies/hollow-*.png`).

Then the user asked for a designer's pass over every element, with a checklist made after
[unslop](https://github.com/heydamir/unslop), and for smoother, glassy waves instead of
glowing ones. The audit found the totals
of the dials crossing their rings, the legend standing over the dials it does not name, 39
distances off a four-pixel grid, headings at different distances from their cards, cards cut
off hard at the key and "GiB" beside "GB". Rule 17 and the two groups of rule 13 came from
it; of three glass finishes they picked the clear one (`pictures/studies/glass-*.png`).

Later on 2026-11-22 the user asked for a light that tells that something is in use, for
cards that fold, and for changing and deleting sandboxes and Docker containers from their
view. Of the studies (`pictures/studies/live-*.png`) they picked the light beside the name
over one on the panel's heading, and the slow fade over a hard on and off.

Then the user asked for the dials to open what takes up their memory, like dgop or GPU
Taskman, as a card over the window, and for the cards' model names, "RTX 2080 Ti (card 0)",
instead of "Card 0" alone: rule 19, and the names in rule 13. Then they wanted each entry
of the log "in its own little separated code block": the hollows of rule 12. Then they found
every view hard to read ("it seems like a plain text document") and wanted its parts kept
apart, code set as code, the model in use named, and an agent's text "the same format omp
uses": the views of rule 12 and the Markdown of rule 20.

- **Layout:** at the top of the wall the app's picture and name (with the light of rule 10
  beside it while something is in use), one line that says what is going on ("2 agents ·
  Docker did not answer · keeping the PC awake · press n for next": how many agents there
  are, what is there and did not answer (rule 25), that Heron holds the PC from sleeping while
  it does, rule 10's "in use", and the key to what needs you), and the ways to
  other views: "Give an agent a task", "Studio", "History" and "Settings". Then, when something
  asks, a row for each question. Then the bar of the tabs with the panel's readout at its right,
  and under it the cards of the open tab in a grid (rule 25). The panel itself, the waves taking
  about three fifths of its width and the dials the rest, and under both, at the left, the
  four choices of the span, is on "This PC", with the model runtimes under it. Until
  2026-12-03 the wall was the panel and under it three columns, one for each way a thing can
  be kept apart from the rest of the PC; measured, the first card started 59 % of the way
  down the window, and two thirds of the room under the panel went to things that were not
  running (`pictures/wall-before-*.png`, `pictures/studies/wall-*.png`).
  At the foot, the key, the switches ("Notify me", "Keep awake"), and the look switch ("Light
  grey", "Dark", and "Auto" for Day & Night sync). The view of a clicked thing, Settings, or a
  new task opens as a monitor in the middle of the window, over the wall (rule 19).
  The view of a sandbox or a Docker container lists what it may use as fields, with "Save
  changes" under them, and "Delete it" beside its other buttons ("Open a shell" for a running
  Incus machine: in a new Tern tab, or on a PC without Tern in a window of the desktop's
  terminal, the one `xdg-terminal-exec` or `$TERMINAL` names, else the first of kitty, foot,
  alacritty, wezterm, ghostty, gnome-terminal, konsole, xfce4-terminal and xterm; History's
  "Resume in Tern" is then "Resume in a terminal" and opens the same way, in the session's
  folder). A sandbox's buttons follow what it is doing: "Pause" and "Stop" while it runs,
  "Resume" and "Stop" while it is paused, "Start" once it is stopped; under them, in the softer
  ink, why it rests and what wakes it ("Stopped after 30 idle minutes, to give its memory back
  to this PC…"), and its card says "paused, 12 min left" or "stopped, 12 min left". While it
  runs, a Ports part lists each port this PC can reach in it as yellow words on the view, "Open
  port 3000", with the address typed beside them, opened in the desktop's browser. A sandbox's
  view has a Snapshots part: each snapshot in its own hollow with how long ago it was taken,
  "Restore" and "Delete"; under them a field for a name and "Take a snapshot". Then Files: the
  folder shown, typed, with "Up"; one hollow with a row for each of what it holds (folders
  first, a folder's name ending in its separator), its name typed and its size and age in the
  softer ink, a row lightening under the pointer like a happening in the log; a click walks
  into a folder or opens a file under the list, read only: its name, "Copy to Downloads" and
  "Close", and its first 64 KB in the code box. History always takes the place of the wall
  (rule 21): its Sessions tab has the list at the left, about a third of the window wide, and
  the open session beside it; under 1150 pixels one of the two at a time. Its Usage tab has two
  columns: what was spent, this month, the days and the plans' limits at the left, the lists at
  the right.
- **Colours:** those of rule 2 and rule 16, and the tones made from them: `#434b46` and
  `#b1b8b3`, the softer ink on the light grey and on the dark wall; `#b9c3dc`, the softer one
  in a view and on the panel; `#1a2d58`, what a field lies in and the empty part of a dial;
  `#2e4783`, a button that lies flat in a view, and the chip under `inline code`; `#132247`
  (`DEEP`), a removed line in a diff; `#3d5590` (`RISE`), changed words on an added line in
  a diff; `#364c7c`, the faint lines across the waves and under a table's head;
  `#d3d6d1` and `#2f3532`, where the switch lies under the pointer; `#101512` and black,
  what shadows are made of, and the scrim of rule 19. A card's hollow is its colour mixed
  with 11 % black, the shade under its upper lip with 38 % black (two pixels), its lower lip
  with 30 % white (one pixel). A darker floor would leave ink on the mint hollow under 5.5 to
  1. `#28407a`, a dial under the pointer: on the flat button's `#2e4783` the softer words
  under a dial would fall under 5.5 to 1. `#659079`, the light of rule 10, too small to be a
  ground.
- **The panel's numbers:** sampled every two seconds, 150 samples (five minutes) kept. How
  busy the processor is comes from `/proc/stat`; the cards from one `nvidia-smi` that keeps
  running and prints a line per card every two seconds (about 0.1 % of a core); the PC's
  memory in use is what `/proc/meminfo` says programs could not get. A sample a minute is
  kept for seven days in `~/.local/state/heron/samples/`: the window writes it while it is
  open; while it is closed, the user timer `heron-sample.timer` runs `heron --sample`, which
  reads them once (60 ms of processor time a minute, 0.1 % of a core) and stands aside
  while a window writes (`src/samples.rs`).
- **Sizes:** 13, 17 and 24 pixels. They are this far apart so that they can be told from
  one another, by eye and by `measure-look.py`.
- **Typefaces:** Nunito semibold, and extra bold for headings and a card's first fact;
  both made from the variable font at one weight with `fonttools varLib.instancer` and
  cut down to their Latin letters with `pyftsubset`. JetBrains Mono medium, from its own
  release. Skerrie Round and Skerrie Caps, copies of the files the Skerrie repository builds
  (`assets/fonts/skerrie-round.py` and `assets/fonts/skerrie-caps.py` there); their capitals
  are as tall as Nunito's at the same size. Skerrie Round comes in one weight, regular. All
  four under the SIL Open Font License (`assets/fonts/OFL-*.txt`).
- **How a thing is raised:** Iced draws one shadow for each shape, so a raised thing is two
  shapes. The one behind throws the wide shadow and is one pixel taller than the face in
  front; that pixel, in a lighter tone of the face, is the light along the top. The face
  throws the tight shadow, which is the one that changes under the pointer.

## Checking it

`dashboard/measure-look.py picture.png …` measures pictures of the window against rules 2 to
5: that every flat colour is one of the look's, in either mode, how many inks each carries,
the weakest contrast, and the number of text sizes. It fails when one is broken. A shadow
does not confuse it: a ground with some of the shadow's colour mixed in is still that
ground. A view of a virtual machine shows that machine's screen, which has colours of its
own: such a picture is measured with `--screen`, and so is Studio (rule 24). The pictures are
taken of the real window with the compositor's own screenshot of it, in the light grey mode,
and the dark ones as `*-dark.png`. A state that needs clicks (a question, a refusal) is drawn by
Iced's own simulator from real data at twice the size, and halved, four pixels into one,
before it is measured, since the measurer counts in the window's own pixels. Studio's states
do not come on cue from real agents: `HERON_PICTURES=<folder> cargo test -p heron
studio::pictures -- --ignored` stages pretend ones through the real simulation and draws the
real view at the window's own size (`pictures/studio/`). The wall's states do not come on cue
either (twelve agents, a question, a virtual machine): `HERON_PICTURES=<folder> cargo test -p
heron app::pictures -- --ignored` stages pretend things, feeds them to the window as a look at
the PC and draws the real view at 1280×800, 900×800, 1280×640 and 900×560 in both modes
(`pictures/wall/`, where `before-*.png` are the same states on the wall as it was until
2026-12-03). The ones it last passed on are in `pictures/`. That folder, and every picture this
file names in it, is kept on the PC it was made on and left out of the repository, since
pictures of the real window show real agents, folders and machines; a clone has the staged
ones the README shows, in `screenshots/`, and draws the rest with the commands above.

Tests keep the rules in the code: one in `src/look.rs` works out the contrast of every
ink on every ground it is used on, in both modes, at rest, under the pointer, pressed and in
a card's hollow; in `src/app.rs`, one says which colour a thing gets for what it does, one
that the switch puts the window in the other mode, one that the panel names each wave and
each dial, one that a longer span draws what was written down and "5 min" brings the dials
back, two that deleting and changing ask first and that "No" sets nothing going, one
that the fold control folds a card without opening its view, and one that a dial opens its
card and that the card closes by Close or a click beside it, but not by a click on it; in
`src/app/history_view.rs`, one that a session an agent on the wall writes is listed under
"Now" in that agent's colour, and in navy once it is open; in `src/graph.rs`, one that no
piece of a wave swings past its two samples, and one that a quiet lane is drawn closer and a
busy one in full. Rule 24 has its own in `src/studio/`: one in `sim.rs` walks every routine
from all six desks, the way back and a wake-up at every step, and fails if a sprite's box
ever enters a furniture box or leaves the floor; `room.rs` holds every walkway against the
furniture; `scene.rs` that the pixel room's scale is a whole number, that the clay room fills
the width, and that only spare rows are cut;
`overlay.rs` that a label takes a free place and a line goes round a desk. Rule 25 has five
in `src/app.rs`: that a tab shows only its kind, and says what would show up while it holds
nothing; that a question on a tab that is not open shows as a row of "Asks you" and as a
plate on its own tab, and that its row opens its view and shows its tab; that `n` goes to
the next thing that needs you and shows the tab it is on; that a program not on this PC
leaves the top line alone and its tab says so, while one that did not answer is named in
both; and that Claude Code in a plain terminal is pink while it waits and yellow while it
asks, and only quiet without its own word. `src/sight.rs` and `src/sources/claude.rs` hold
how a session's state file is read; `src/lookout.rs` that a missing program is told from one
that fails.
On the navy panel, mint and pink are only ever drawn, never written, and the measurer leaves
them out, also where they blend into the navy at a ring's soft edge; a window too short to
show whole lines at its foot is measured without them. The scroller of a scroll bar is no
letter: taken for one, it joins the corner ticks and fold marks of the cards beside it into
a run of "text". While a card stands open over the
window, the measurer knows every colour under the scrim, and leaves out the text there: it
is not there to be read.

## The logo

The app icon and the name beside it (`assets/logo/`) came first, and the window takes its
colours from them. The brief was Japanese graphic design of the 1980s and 90s: few shapes and
a lot of colour. The heron stands on nine flat colour squares, after Ikko Tanaka's 1981 poster
"Nihon Buyo", and changes ink with the square it is on. Since 2026-12-13 the bird is the one
the user picked from the Skerrie family's Shoreline study ("nine squares"): a few plain curves
with an eye, a long crest and a long bill, cream `#f6efd9` on the red square, ink `#172324`
from the yellow square down to the mint one. The squares are as before; the bird's cream and
ink are a step off the window's paper and ink. The window shows the icon small at the top of
the wall (`assets/heron-icon-64.png`, made with `rsvg-convert -w 64 -h 64` from
`assets/logo/heron-icon.svg`).

Since 2026-12-13 the name beside the icon is "Heron" in Skerrie Round, the typeface every
Skerrie product writes its name in and the one the window sets it in at the top of the wall:
the letters of the font file, with its kerning, turned into plain outlines, so that no
typeface is needed to draw them. Its capitals are 40 of the icon's 100 tall and centred on
it, 18 to the right of the icon; ink `#1f2421` on light pages, paper `#eeefec` on dark ones.
The poster on the wall of Studio's clay room (`assets/studio/room_*.png`) carries the same
name in the same typeface, in the ink and light of each time of day.

Until then the name HERON was drawn. It followed the title lettering of the anime Plastic
Memories: wide capitals with one heavy stroke, pieces set apart by small gaps like a stencil,
and two short bars in the icon's yellow and pine green that stood in for a stroke (the middle
of the E, the top left of the R); from 2026-11-22 its ends and corners were round, after the
typeface Goji (`pictures/studies/logo-round-*.png`). It is in the repository's history, and
so is the typeface built from its first, cut version, which set the window's headings for one
day (commit `7af67a0`, `dashboard/assets/fonts/heron-caps.py`). The window still borrows the
dash of that lettering, before every name.

The files are plain shapes only (no clipping, masks or filters), so GTK's and Qt's SVG code
draw the same picture. `heron-icon.svg` is the app icon (`heron-icon-512.png` a picture of
it), `heron-mark.svg` the bird alone in the colour of the text around it with its eye cut out,
`heron-logo-light.svg` and `heron-logo-dark.svg` the icon with the name for light and dark
pages, and `heron-banner.svg` (`heron-banner.png`) the icon with the name on a dark ground,
three times as large and centred, 1280 by 640.
