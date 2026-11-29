# Arena Rivals Benchmark Methodology

Bunny UI and eight other UI frameworks ran the same desktop scenarios with shared fixtures, event schedules, and admission criteria. [Benchmark results](arena_rivals_results.md).

## Test environment

- Apple M5, 10 CPU cores, 16 GiB RAM
- macOS 26.5.1, build 25F80
- 120 Hz display, 1800 × 1169 points, at 2× scale
- AC power, Low Power Mode off
- Rust and Cargo 1.99.1, Xcode 26.6, Apple Swift 6.3.3
- Bunny UI 0.5.0 benchmark revision `f6c2311fb199893853343ab04764b848dc623ae7`

| Framework | Tested version |
|---|---|
| GPUI | 0.2.2 |
| Floem | 0.2.0 |
| Iced | 0.14.0 |
| Slint | 1.18.1 |
| egui via eframe | 0.37.0 |
| Dioxus Native | 0.7.10 |
| Makepad Widgets | 1.0.0 |
| SwiftUI | 7.5.3, supplied by the macOS SDK |

## Method

### Scenes and scripts

The scenes follow the `scene-geometry-v1` contract: a
1280×800 pt window; a table of 10 000 rows of six columns (24 pt rows under a 40 pt header);
a chat that grows by one 28 pt row every 33 ms; a 240 pt canvas with a 12 pt square on a
two-second orbit, painted 60 times a second; a text editor over 400 or 30 000 lines. Menlo
everywhere, `#17171c` and `#1c1c21` stripes, `#e6e6ea` text.

The scripts are the same too. A worker thread keeps absolute monotonic deadlines: wheel step
`i` is due at `i / 240` s (6 px a step, half of the steps down, then half up), key `i` at
`i / 10` s, message `i` at `i × 33` ms. The script starts one second after `FIRST_FRAME` and
keeps a one-second grace after its duration. Every app prints `FIRST_FRAME`, `SCRIPT_START`,
`SCRIPT_QUEUED` and `SCRIPT_DONE` with the same fields.

Every Rust rival links one small crate, `apps/arena/rivals/common` (`arena-rival`), which
holds the clock, the markers, the input and the witness. SwiftUI carries a Swift port of it.
A rival app only builds the scene with its framework's own views. The crate uses the
standard library and the system's frameworks, and nothing else.

### Fixtures

This session used three synthetic fixtures generated from a fixed seed: `rows-10k.tsv`,
`lines-400.txt`, and `lines-30k.txt`. These inputs were shared across all implementations.

The table's cells contain no space and are at least two characters shorter than their column.
The editor documents are source-like text of at most 103 characters a line (no line wraps at
1280 pt), mostly ASCII, with a few Latin letters outside ASCII so that a UTF-16 count and a
byte count of the document differ.

### Input: the same native event for every framework

A step does not enter a framework through a private door. For every step the protocol
builds a real `NSEvent` on the main thread and hands it to the window:

- **Wheel**: a scroll event with precise deltas (`CGEventCreateScrollWheelEvent2`, pixel
  units, 6 px), no gesture phase, located at the centre of the window, sent with
  `-[NSWindow sendEvent:]`. The window hit-tests it and calls the framework's own
  `scrollWheel:`.
- **Keys**: a key-down and a key-up (`x`, or Backspace) sent with
  `-[NSApplication sendEvent:]`. The key window's first responder receives `keyDown:` and
  its input context turns the key into text.
- **Pointer**: before the first step, one mouse-moved event puts the pointer over the scene.
  The system's pointer does not move.

The only part of the system's path that is skipped is the queue between the window server
and the application. No accessibility permission is involved. The window is floated above
the others and made key, and its application is activated, as `BUNNY_WINDOW_FLOATING` does.

bunny_ui is measured the same way: `ARENA_INPUT=native` makes its arena send the same
events through the same code (`apps/arena/src/lib.rs` includes the two files by path). This
is the `bunny_ui` row of every table. Its own rounds use the shell's door
(`bunny_ui_macos::drive`), which enters one function later and builds no `NSEvent`; that road
is measured too and shown as `bunny_ui-door`, so the difference between the two doors is on
the page and not assumed.

A message of the chat is not an input event. The step runs on the main thread between two
events, and each app appends the message the way an app of that framework receives a
message from outside; each rival's `README.md` says how.

### Admission

A sample counts only when all of this holds; a rejected sample keeps its raw log and leaves
the tables.

- **The script**: the queued, handled and requested counts are equal; the
  producer was never more than 20 ms late on a step or on the duration; `SCRIPT_DONE` came
  within the duration plus two seconds; the process exited with status 0.
- **The scene, from pixels** (`scene-pixels-v1`): at the script's boundaries the app captures
  its own window from the window server (`CGWindowListCreateImage`; a process may always read
  its own windows) and prints what the image shows. The driver then checks, for every
  framework and with the same code:
  the content is 1280×800 pt and visible;
  down two text-free columns (x = 3 pt and x = 1100 pt) the stripes are a 40 pt header and
  24 pt rows (table) or 28 pt rows from the top (chat), in the two colours;
  in each of the 31 whole table rows the ink forms six clusters that start at the six column
  origins (12, 90, 398, 496, 644, 742 pt) and are as wide as that row's own cells in Menlo
  12 pt, read from the fixture, which also names the row at the top and so the scroll offset;
  each visible chat row starts at 8 pt and is as wide as its message in Menlo 13 pt;
  the canvas marker is a 12 pt square 72 pt from the centre of its box.
- **Motion**: a separate, untimed diagnostic run sends 120 steps down, waits, and 120 up. The
  top row must be row 30 after the first leg (720 pt exactly) and row 0 after the second.
  The canvas is sampled eight times, a quarter of a second apart; the marker must turn.
- **Content**: the app's own count of rows or messages, and every stored message.
- **The canvas rate**: 60 ± 6 painted frames a second, from the app's own count.
- **The editor** (`editor-tail-v1`): the window has the keyboard; before the first key the
  caret is collapsed at the document's end; after the script the whole document equals the
  requested text and the caret is at the new end.
- **The host**: the console session is on screen and unlocked and the display is awake before
  and after the sample and at every 500 ms poll, with no gap above 1.5 s between polls.
- **A quiet machine**: a fixed integer workload (the canary) runs before each sample. The
  sample starts only when the canary is within 1.3× the session's first; a busy machine is
  waited out for at most five minutes, then the sample is rejected.

bunny_ui passes its own layout witness (`scene-geometry-v1`) and, beside it, the same pixel
witness as every rival.

### What is read

Everything is read by the driver from outside the app; nothing an app says about its own
speed is used.

- **CPU** is the process's user and system time from the kernel (`proc_pid_rusage`), read
  twice; the column is the difference over the wall time between the two reads, as percent of
  one core. The windows were seconds 1–9 after `SCRIPT_START` for a
  ten-second active script, seconds 10–18 after `FIRST_FRAME` for twenty seconds of rest,
  seconds 2–8 for the canvas. No tracing is on during these samples.
- **Memory** is read at the end of the CPU window, and for active scripts once more half a
  second after the last step: the resident size, and the physical footprint (what Activity
  Monitor shows; it includes the graphics memory charged to the process).
- **Power** is the energy the kernel bills to the process over the same window
  (`ri_energy_nj`), in milliwatts. It is the kernel's model, not a meter.
- **Wakeups** are the process's idle wakeups a second, at rest.
- **Launch** is the time from the driver's `spawn` to the app's `FIRST_FRAME` line, over ten
  launches of the table. `FIRST_FRAME` is each framework's first pass of its root in an open
  window (each README names the exact place); it is an application marker, not a first pixel.
  The second column needs no cooperation from the app: the time until the window server
  lists a window of the process on screen.
- **Frames** come from a separate pass, because a tape is extra work: bunny_ui writes its
  present tape (`BUNNY_PRESENT_TRACE`), and a rival calls `arena_rival::painted()` once for
  every painted frame where its framework has a place that runs once a frame and only then.
  Where it has none, the cell says so. The intervals are those of the marks between
  `SCRIPT_START` and `SCRIPT_QUEUED`.
- **Build time** is the wall time of a release build from an empty target directory with
  every dependency already downloaded, and again after the table scene's source file was
  touched. Every app uses cargo's plain `--release` profile (SwiftUI: `swift build -c release`).
- **Executable size** is the table app as built, and after `strip`.
- **Crates** is the number of packages from outside this repository that cargo compiles for
  the app on this machine (`cargo tree --edges normal,build --target aarch64-apple-darwin`).

Rounds are interleaved: every app runs a sample before any app runs the next sample, and
the order of the apps turns each round. The tables give the median of the admitted samples
and their range.

## What this comparison does not show

- One machine, one display mode, one session. Absolute values belong to this session; only
  the rows of one table are compared with each other.
- CPU time is the app's process. The window server composes every window and its work is
  not charged to the app; no GPU time was recorded in this round. A framework that moves
  work to the compositor or to the GPU shows less CPU here.
- `FIRST_FRAME` is not a first pixel, and handling an event is not input-to-photon latency.
- Frame intervals are compared only between apps that expose a frame mark, and a painted
  frame is not proof of a presented one.
- The plain release profile is the ruler. A framework that ships with LTO, a smaller
  optimisation level or `strip` would have a smaller executable than its row here.
- Each rival is written the way its documentation and examples write a long list. A
  specialist of a framework may know a faster form; each rival's README says which form was
  used, so it can be challenged.

## Future comparisons

Flutter and Compose Multiplatform were outside the scope of this session.
