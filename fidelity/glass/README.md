# Glass fidelity

A harness that holds bunny's glass against the system's own, pixel by
pixel.

The page harness next door measures bunny against Chrome, because Chrome
is what a page is measured by. For glass the measure is Apple's Liquid
Glass, so this one shows the same picture in two windows — one laying the
system's `glassEffect` over it, one bunny's `Glass` — captures both with
one camera and compares them where the panes are.

There is no text and no control in either window: a pane is the material
and nothing else. The picture behind is a file both apps read, a device
pixel for each of its pixels, so wherever there is no glass the two
windows hold the same bytes — and the harness proves that before it
believes any other number.

| | What | How |
|---|---|---|
| **A** | the system's glass | `reference/GlassReference.swift`: SwiftUI `glassEffect(.regular \| .clear, in:)` in an AppKit window |
| **B** | bunny's glass, in a window | `app/`: `Glass::regular()` / `Glass::clear()` through `bunny_ui_macos`, drawn by Metal |
| **C** | bunny's glass, no window | the same frame drawn by the rasterizer, which every GPU tier repeats |

- **A×B** — how far is bunny's material from the system's? The number
  that matters.
- **B×C** — does the window show what the rasterizer computes? It says a
  difference in A×B is the material's and not the screen's.

## Running

```sh
cargo run -p bunny-cli --release -- fidelity glass
```

| Option | |
|---|---|
| `--only SCENE` | Capture this scene alone; may repeat |
| `--background NAME` | The picture behind: `edges`, `dots`, `grid`, `flat`, `clouds`; may repeat |
| `--variant NAME` | `regular`, `clear`, or `none` for the scene without its panes; may repeat |
| `--scheme NAME` | `light`, `dark`; may repeat |
| `--knobs LIST` | Knobs laid over bunny's material for this run (below) |
| `--recapture` | Capture the system's glass again where its picture is kept |
| `--check-determinism` | Capture both windows twice and compare the two |
| `--bless` | Write the numbers that shrank, and new cases, into `baseline.tsv` |
| `--accept CASE` | With `--bless`: write this case's zones that grew too (may repeat; below) |

macOS 26 or later, with Xcode's command line tools: the two Swift
programs are built with `swiftc` the first time, and again when their
source changes. The program the sweep runs in needs the Screen Recording
permission.

It writes:

- `target/fidelity/glass/report.md` — the table, the gates, and each case
  by pane;
- `target/fidelity/glass/cases/<case>/{A,B,C}.png` — the three pictures;
- `…/diff-AxB.png` — A faded to gray, each differing pixel coloured by how
  far off it is (yellow a level or two, orange up to eight, red up to
  thirty-two, purple beyond), the zones outlined in blue;
- `…/delta-AxB.png` — the difference itself, four times as loud;
- `…/rim-<pane>.png` — the pane's top left corner magnified: A, B, and
  the difference.

It exits non-zero when a number grew against the baseline or a gate did
not hold.

## The screen it needs

The system draws its glass in two ways: as a lens in the front window,
and as a flat frosted sheet in every other. What is measured is the
lens, so **the reference must be the front window while it is captured**.
It takes the focus when it opens, says whether it got it, and says so
the moment it loses it; a capture that did not have the focus the whole
time is thrown away and taken again (a `~` in the progress line), for
some five minutes before the sweep gives up.

So a sweep wants the main screen to itself: the desktop in front (not
another app's full-screen Space), and nobody typing. To ask that as
seldom as possible, a picture of the system's glass is **kept** once it
is taken — under `target/fidelity/glass/reference/`, beside a hash of
everything it shows: the system's build, the scene, the picture behind,
the material and the reference's own source. A later sweep reads it
back and opens only bunny's window. `--recapture` takes it again.

`glass-reference --focus leave` opens the window behind, to look at the
other material.

## Scenes and pictures

A scene is a file both apps read (`scenes/*.tsv`): the window's content
in points and one line per pane — its box, its radius, its shape. The
geometry cannot drift apart, because there is one copy of it. Corners
are circular on both sides: a continuous corner is a difference of
shape, and this harness measures the material.

The pictures are painted by the harness itself, in device pixels, each
to isolate one thing:

| Picture | What it shows |
|---|---|
| `edges` | black and white steps, colour bars: the blur's reach, the saturation, the tint |
| `dots` | lone dots on a dark ground: the blur's kernel, and where the lens sends a point |
| `grid` | a ruled grid and rings over a gradient: how the lens bends a line |
| `flat` | flat bands: the tint, the brightness and the rim's light, with nothing to blur |
| `clouds` | soft noise with a hard ridge: something like a photograph |

## Zones

Every pixel of the content belongs to one zone, by its distance from the
nearest pane's outline:

| Zone | Where | What it answers to |
|---|---|---|
| `face` | inside, deeper than 16 pt | the blur, the tint, the saturation |
| `rim` | the 16 pt inside the edge, and the edge itself (1 pt out) | the lens, the light on it, the pixels the outline half covers |
| `halo` | the 48 pt outside | whatever the material casts around itself — the system's shadow |
| `far` | beyond every halo | the picture alone: **must not differ at all** |
| `edge` | the content's outer 24 pt | the window's rounded corners; counted, kept out of `far` |

Pixels are compared exactly, as the page harness compares them. A count
alone says little where every pixel is a level or two off, so each zone
keeps three numbers: the pixels that differ, the largest difference of a
channel, and the mean difference of a channel in thousandths of a level.

## Gates

Before a number of a case means anything:

1. **Each side holds still.** A window is captured until two frames in a
   row hold the same bytes. If the system's glass never does, the report
   says by how much it moves, and that much of A×B is its own.
2. **The capture is lossless.** The far zone of A is the picture's own
   file, byte for byte.
3. **The two apps show the same picture.** The far zone of A×B is zero. A
   case that fails this is not blessed: nothing it says is about the
   material.

Each scene is also taken once with no pane at all (`--variant none`): the
whole content is far zone then, and it must come out zero.

The harness refuses to run with Reduce Transparency or Increase Contrast
on — the system draws another material then.

## The baseline

`baseline.tsv` keeps, for every case, pair and zone, the three numbers,
and names the system it was measured on.

The page harness fails when any number grows, because its numbers are
counts that only ever shrink. A material is not like that: a better one
moves every pixel, and the largest difference of one of them may grow
while the picture comes nearer. So here **the mean decides**: a zone is
worse when its mean grew, better when it shrank, and the count and the
largest difference are kept to be read. The system's own glass is a few
pixels off by a level from one capture to the next, so a mean within
three thousandths and half a percent of the kept one is the same.

A sweep fails when a zone is worse. `--bless` writes the zones that are
better and the cases that are new — never the ones that held, or the
slack would let them creep — and refuses while any is worse, while a
gate fails, or with `--knobs`.

A material fitted again trades one zone for others, and such a trade is
a decision, so it is made by name:

```sh
bunny fidelity glass --bless --accept shapes/dots/clear/light@2x
```

`--accept` takes a case as a sweep prints it, may repeat, and lets the
bless write that case's zones that grew. A case named where nothing grew
refuses the bless, so a list of accepted cases never outlives its reason.
Say in the commit which zones were accepted and why.

A sweep on another build of macOS warns: the reference may have moved.

## Tuning

`--knobs` lays numbers over bunny's material without a rebuild:

```sh
bunny fidelity glass --background grid --variant clear \
    --knobs blur=6,refraction=14/30,tint=ffffff20
```

`blur=SIGMA`, `tint=RRGGBBAA`, `refraction=BAND/AMOUNT`,
`chromatic=AMOUNT`, `highlight=RRGGBBAA/BAND/INTENSITY`,
`saturation=AMOUNT`, `brightness=AMOUNT` — the builder methods of
`bunny_ui::Glass`, in points.

`bunny fidelity glass fit` searches them:

```sh
bunny fidelity glass fit --variant regular --scheme light --pane pill --pane chip
```

It holds the kept pictures of the system's glass still and moves one knob
at a time — the face's first, then the rim's — keeping a move when the
pictures come closer, with a step that halves each round (`--rounds`,
4 by default). The cost is the face's mean error and the rim's, each for
half. The frames it reads are drawn by Metal with no window, so a search
opens nothing on the screen. `--pane` counts some panes alone, which
matters: the system's regular glass is not one material at every size.
`--move` names the knobs that may move and holds the others where they
start — how the dark wash was fitted under the light material's lens:

```sh
bunny fidelity glass fit --variant regular --scheme dark --move tint \
    --knobs tint=4848487d
```

What it finds is a suggestion — a sweep with the same `--knobs` measures
it through the window.

## What the first sweeps found

On macOS 27.0 (26A425), at 2×:

- **The system's regular glass changes with the pane's size.** A pane
  200 pt tall is frosted: a blur that erases a 16 pt grid, under a strong
  light tint. A pane 44–64 pt tall is a lens: the grid stays legible and
  bends at the ends. bunny has one `Glass::regular()` for every size.
- **It casts a shadow, and the shadow grows with the pane too.** Around
  the large panes it reaches 24 pt above, 36 pt to the sides and 44 pt
  below, up to 18 levels deep at the edge; around the small ones, 10 pt
  below and 3 levels. bunny's glass casts none.
- **It follows the appearance.** In dark the regular material darkens
  what is behind it. bunny's lightened in both; since the first fit its
  wash follows the palette.
- **The clear glass does not**: light and dark are the same picture.
- **A window that is not in front gets another material** (above).

## The first fit

`Glass::regular()` and `Glass::clear()` carry the numbers the search
found, rounded: one lens for the regular material in both schemes with a
wash for each, and the clear material's own. Mean error of a channel
against the system's glass, in levels of 255, through the window — the
face, then the rim, from the nearest picture to the farthest:

| material | face before | face now | rim before | rim now |
|---|---|---|---|---|
| regular, light | 23 – 72 | 2 – 12 | 31 – 65 | 5 – 11 |
| regular, dark | 27 – 77 | 3 – 21 | 25 – 64 | 5 – 21 |
| clear | 6 – 27 | 1 – 15 | 11 – 34 | 5 – 19 |

What no knob reaches, and so is left: the size the regular material
answers to, its shadow, a wash that reads the picture's own lightness in
dark, the clear material's lens profile, and a blur below the material's
floor of 5.2 device pixels — the system's clear glass blurs by about 2.5.
That last one is why one zone grew: over the picture of dots the clear
material's face went from 6.06 to 6.28, a dot drawn sharper and still
not sharp enough.

The baseline holds this material. It was blessed with six zones
accepted: that face, in light and in dark, and four means of the window
against the CPU over the dots and the flat picture — hundredths of a
level each, every one with a worst channel no larger than before.
