# Arena Rivals Benchmark Results

This November 2026 macOS session compared Bunny UI with GPUI, Floem, Iced, Slint, egui, Dioxus Native, Makepad, and SwiftUI on one Apple M5 machine. [Benchmark methodology](arena_rivals_methodology.md).

CPU is the app process's usage as a percentage of one core. Runtime figures are medians of admitted samples. GPU execution and the macOS window compositor were outside those CPU measurements. The launch table reports both the application's first-frame marker and the time until the window appeared on screen.

Use the `bunny_ui` row for cross-framework comparisons. It uses the same native event path as the other frameworks. The `bunny_ui-door` row records the same Bunny UI scenes with test input delivered directly to the platform shell.

Bunny UI had the lowest median process CPU in chat streaming and in the 60 fps canvas run. egui used less CPU when scrolling the 10,000-row table. GPUI and SwiftUI displayed the table window sooner.

### Build and size

| framework | executable | stripped | crates | clean build, wall | clean build, CPU | incremental, wall | incremental, CPU |
|---|---:|---:|---:|---:|---:|---:|---:|
| bunny_ui | 4.76 MB | 3.60 MB | 5 | 16.1 s | 94.0 s | 1.2 s | 6.0 s |
| gpui | 5.86 MB | 4.54 MB | 576 | 113.7 s | 580.8 s | 0.8 s | 3.4 s |
| floem | 11.44 MB | 8.55 MB | 287 | 67.6 s | 434.5 s | 5.5 s | 5.6 s |
| iced | 11.54 MB | 8.73 MB | 202 | 60.8 s | 366.4 s | 2.7 s | 11.7 s |
| slint | 14.84 MB | 12.30 MB | 344 | 112.5 s ‡ | 483.2 s | 0.7 s | 1.5 s |
| egui | 14.05 MB | 11.12 MB | 234 | 53.6 s | 375.0 s | 1.5 s | 1.7 s |
| dioxus | 27.84 MB | 21.55 MB | 563 | 111.2 s | 647.5 s | 1.5 s | 2.3 s |
| makepad | 7.54 MB | 6.13 MB | 94 | 22.1 s | 146.6 s | 0.7 s | 2.5 s |
| swiftui | 0.25 MB | 0.15 MB | 0 | 5.0 s | 7.4 s | 0.6 s | 0.5 s |

‡ Other processes used more than four cores during this build: the wall time is too long by an unknown amount. The CPU time is the build's own.

### Launch

| framework | spawn to `FIRST_FRAME`, median (min–max) | spawn to window on screen, median (min–max) | admitted |
|---|---:|---:|---:|
| bunny_ui | 109.0 ms (87.0–132.0) | 172.1 ms (141.6–229.1) | 10/13 |
| bunny_ui-door | 115.0 ms (95.0–153.0) | 176.6 ms (158.7–228.5) | 9/9 |
| gpui | 132.0 ms (111.0–152.0) | 160.2 ms (135.9–200.0) | 10/15 |
| iced | 141.0 ms (117.0–169.0) | 238.5 ms (182.8–276.0) | 9/12 |
| swiftui | 145.0 ms (130.0–162.0) | 164.8 ms (151.1–184.5) | 9/10 |
| egui | 156.0 ms (137.0–246.0) | 189.8 ms (166.0–299.9) | 9/9 |
| makepad | 172.0 ms (158.0–189.0) | 193.5 ms (182.7–216.2) | 9/9 |
| floem | 251.0 ms (196.0–744.0) | 234.5 ms (190.9–716.0) | 10/10 |
| slint | 312.0 ms (254.0–474.0) | 274.4 ms (244.5–458.0) | 9/9 |
| dioxus | 1123.5 ms (1043.0–1260.0) | 1096.5 ms (1020.6–1232.6) | 8/14 |

### Table at rest (20 s, counters over seconds 10–18 after the first frame)

| framework | CPU, median (min–max) | instructions | wakeups/s | power | footprint | resident | admitted |
|---|---:|---:|---:|---:|---:|---:|---:|
| bunny_ui | 0.0000 % (0.0000–0.0000) | 0.0000 G/s | 0.0 | 0.00 mW | 34.6 MB | 64.7 MB | 3/3 |
| bunny_ui-door | 0.0000 % (0.0000–0.0000) | 0.0000 G/s | 0.0 | 0.00 mW | 35.3 MB | 64.4 MB | 3/5 |
| dioxus | 0.0009 % (0.0008–0.0009) | 0.0000 G/s | 0.4 | 0.02 mW | 667.0 MB | 637.2 MB | 2/5 |
| iced | 0.0035 % (0.0008–0.0180) | 0.0001 G/s | 0.4 | 0.08 mW | 58.7 MB | 69.2 MB | 3/3 |
| swiftui | 0.0040 % (0.0032–0.0126) | 0.0002 G/s | 0.1 | 0.13 mW | 27.6 MB | 62.3 MB | 3/3 |
| slint | 0.0051 % (0.0028–0.0296) | 0.0002 G/s | 0.4 | 0.18 mW | 113.8 MB | 72.2 MB | 3/4 |
| egui | 0.0053 % (0.0018–0.0070) | 0.0001 G/s | 0.6 | 0.02 mW | 75.0 MB | 110.4 MB | 3/7 |
| floem | 0.1705 % (0.0008–0.3402) | 0.0057 G/s | 1.0 | 4.20 mW | 75.4 MB | 71.9 MB | 2/4 |
| gpui | 0.3781 % (0.3694–0.3868) | 0.0073 G/s | 123.1 | 9.08 mW | 80.7 MB | 53.2 MB | 2/7 |
| makepad | 1.4698 % (1.4115–1.5281) | 0.0467 G/s | 135.1 | 39.26 mW | 195.7 MB | 136.3 MB | 2/4 |

### Table under the wheel (240 steps a second, counters over seconds 1–9 of the script)

| framework | CPU, median (min–max) | instructions | power | footprint | resident | footprint after | resident after | admitted |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| egui | 10.405 % (9.405–17.327) | 0.393 G/s | 308.9 mW | 160.1 MB | 83.1 MB | 155.9 MB | 81.8 MB | 3/3 |
| bunny_ui-door | 11.090 % (7.608–15.424) | 0.690 G/s | 196.1 mW | 60.5 MB | 119.1 MB | 60.5 MB | 118.9 MB | 3/5 |
| bunny_ui | 12.428 % (11.236–20.655) | 0.687 G/s | 184.5 mW | 61.4 MB | 117.7 MB | 61.0 MB | 117.5 MB | 3/6 |
| slint | 16.259 % (12.161–17.544) | 1.473 G/s | 661.6 mW | 171.5 MB | 93.3 MB | 171.3 MB | 93.3 MB | 3/3 |
| floem | 18.163 % (14.009–39.545) | 1.046 G/s | 408.7 mW | 175.3 MB | 107.3 MB | 174.9 MB | 107.3 MB | 3/3 |
| gpui | 21.529 % (16.201–36.202) | 1.647 G/s | 654.9 mW | 128.8 MB | 80.3 MB | 128.8 MB | 80.3 MB | 3/3 |
| swiftui | 32.580 % (32.146–33.014) | 3.212 G/s | 988.0 mW | 34.0 MB | 90.6 MB | 33.4 MB | 90.5 MB | 2/4 |
| makepad | 54.001 % (53.784–54.498) | 10.171 G/s | 2442.1 mW | 260.8 MB | 202.6 MB | 260.8 MB | 202.6 MB | 3/3 |
| iced † | 17.134 % (11.976–21.225) | 1.076 G/s | 335.6 mW | 138.5 MB | 95.9 MB | 138.5 MB | 95.9 MB | 3/3 |
| dioxus † | 97.373 % (97.266–97.492) | 16.046 G/s | 6007.6 mW | 759.6 MB | 638.7 MB | 759.5 MB | 638.8 MB | 3/7 |

† Not admitted: the motion diagnostic of iced, dioxus failed, so the scene did other work than the script asks. The row is shown and not ranked.

### Chat streaming (one message every 33 ms, seconds 1–9)

| framework | CPU, median (min–max) | instructions | power | footprint | resident | footprint after | resident after | admitted |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| bunny_ui | 1.123 % (1.042–1.204) | 0.083 G/s | 43.5 mW | 47.7 MB | 89.7 MB | 47.7 MB | 89.7 MB | 2/4 |
| bunny_ui-door | 1.354 % (1.027–3.319) | 0.083 G/s | 40.8 mW | 47.6 MB | 75.5 MB | 47.6 MB | 75.6 MB | 3/4 |
| gpui | 2.284 % (1.759–8.923) | 0.122 G/s | 75.9 mW | 119.8 MB | 73.1 MB | 119.8 MB | 73.1 MB | 3/3 |
| iced | 2.517 % (2.148–6.604) | 0.079 G/s | 53.0 mW | 135.3 MB | 87.1 MB | 135.3 MB | 87.1 MB | 3/4 |
| floem | 2.912 % (2.868–8.489) | 0.132 G/s | 67.8 mW | 165.3 MB | 89.1 MB | 161.3 MB | 89.0 MB | 3/6 |
| egui | 5.253 % (4.502–12.313) | 0.150 G/s | 84.3 mW | 152.0 MB | 111.7 MB | 151.9 MB | 111.7 MB | 3/6 |
| makepad | 8.475 % (1.878–8.522) | 0.115 G/s | 17.5 mW | 237.9 MB | 195.7 MB | 238.0 MB | 195.7 MB | 3/4 |
| swiftui | 9.766 % (2.770–10.374) | 0.182 G/s | 24.2 mW | 19.7 MB | 81.5 MB | 19.6 MB | 81.5 MB | 3/3 |
| dioxus | 10.068 % (9.854–24.286) | 1.123 G/s | 290.5 mW | 350.0 MB | 116.4 MB | 346.6 MB | 116.3 MB | 3/3 |
| slint | 10.730 % (10.125–13.573) | 0.645 G/s | 273.6 mW | 166.4 MB | 90.3 MB | 166.4 MB | 90.2 MB | 3/3 |

### Looping canvas at 60 fps (seconds 2–8 after the first frame)

| framework | CPU, median (min–max) | instructions | wakeups/s | power | footprint | resident | admitted |
|---|---:|---:|---:|---:|---:|---:|---:|
| bunny_ui-door | 2.6542 % (1.1503–3.1022) | 0.0263 G/s | 352.1 | 5.60 mW | 15.8 MB | 79.2 MB | 3/5 |
| bunny_ui | 2.8671 % (2.4691–2.9909) | 0.0263 G/s | 384.5 | 4.11 mW | 16.0 MB | 79.4 MB | 3/3 |
| floem | 4.5348 % (4.4723–8.6030) | 0.1087 G/s | 68.0 | 79.34 mW | 162.2 MB | 94.5 MB | 3/5 |
| makepad | 6.1575 % (3.1696–9.3367) | 0.1093 G/s | 218.4 | 47.15 mW | 252.3 MB | 193.8 MB | 3/4 |
| slint | 6.3495 % (3.8697–6.9197) | 0.0852 G/s | 266.0 | 31.19 mW | 163.4 MB | 94.4 MB | 3/3 |
| egui | 7.1925 % (3.5877–7.8091) | 0.1129 G/s | 70.5 | 37.33 mW | 149.8 MB | 110.1 MB | 3/3 |
| swiftui | 7.2133 % (3.4192–10.8890) | 0.0778 G/s | 163.7 | 33.05 mW | 65.0 MB | 84.9 MB | 3/3 |
| gpui | 7.3757 % (2.3250–7.4265) | 0.0644 G/s | 254.1 | 40.21 mW | 117.8 MB | 71.2 MB | 3/3 |
| iced | 10.1176 % (4.2645–10.1298) | 0.1690 G/s | 78.4 | 85.34 mW | 229.2 MB | 95.4 MB | 3/3 |
| dioxus | 15.8590 % (10.6401–21.0719) | 0.5249 G/s | 306.6 | 202.31 mW | 359.5 MB | 113.7 MB | 3/4 |

### Editor, 400 lines, typing (seconds 1–9)

| framework | CPU, median (min–max) | instructions | power | footprint | resident | footprint after | resident after | admitted |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| bunny_ui-door | 0.415 % (0.253–0.650) | 0.006 G/s | 2.5 mW | 22.0 MB | 85.7 MB | 22.0 MB | 85.7 MB | 3/3 |
| bunny_ui | 0.440 % (0.398–1.123) | 0.008 G/s | 6.1 mW | 22.6 MB | 91.8 MB | 22.6 MB | 91.8 MB | 3/7 |
| iced | 2.318 % (1.062–2.670) | 0.029 G/s | 8.5 mW | 139.9 MB | 96.0 MB | 139.9 MB | 96.0 MB | 3/3 |
| floem | 2.798 % (1.487–4.396) | 0.110 G/s | 27.9 mW | 164.2 MB | 103.4 MB | 164.3 MB | 103.5 MB | 3/4 |
| egui | 6.623 % (1.961–6.782) | 0.092 G/s | 17.0 mW | 154.3 MB | 119.8 MB | 154.1 MB | 119.8 MB | 3/4 |
| makepad | 8.767 % (8.251–10.151) | 0.474 G/s | 80.1 mW | 257.4 MB | 204.8 MB | 257.4 MB | 204.8 MB | 3/5 |
| slint | 10.062 % (8.839–10.915) | 0.560 G/s | 82.4 mW | 169.0 MB | 107.3 MB | 169.0 MB | 107.3 MB | 3/4 |
| swiftui | 20.748 % (14.065–21.949) | 3.205 G/s | 370.8 mW | 36.8 MB | 105.8 MB | 33.0 MB | 113.6 MB | 3/4 |

### Editor, 30 000 lines, typing (seconds 1–9)

| framework | CPU, median (min–max) | instructions | power | footprint | resident | footprint after | resident after | admitted |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| bunny_ui-door | 1.930 % (0.620–2.249) | 0.090 G/s | 7.4 mW | 27.8 MB | 91.5 MB | 27.8 MB | 91.5 MB | 3/3 |
| iced | 2.184 % (2.042–2.326) | 0.027 G/s | 7.6 mW | 503.5 MB | 464.7 MB | 501.5 MB | 464.7 MB | 2/8 |
| bunny_ui | 2.251 % (1.084–2.507) | 0.092 G/s | 7.7 mW | 28.9 MB | 98.1 MB | 28.9 MB | 98.1 MB | 3/3 |
| floem | 5.122 % (2.179–7.239) | 0.276 G/s | 48.8 mW | 150.8 MB | 105.9 MB | 146.9 MB | 105.9 MB | 3/5 |
| makepad | 5.239 % (5.046–12.173) | 0.418 G/s | 158.2 mW | 274.2 MB | 128.4 MB | 273.1 MB | 128.4 MB | 3/3 |
| egui | 11.538 % (9.835–22.450) | 1.292 G/s | 409.2 mW | 311.4 MB | 108.5 MB | 307.8 MB | 105.5 MB | 3/3 |
| swiftui | 99.176 % (98.589–99.763) | 28.727 G/s | 6594.8 mW | 73.6 MB | 214.3 MB | 95.7 MB | 214.2 MB | 2/3 |
| slint | — | — | — | — | — | — | — | 0/7 |

### Editor, 30 000 lines, append (seconds 1–9)

| framework | CPU, median (min–max) | instructions | power | footprint | resident | footprint after | resident after | admitted |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| bunny_ui | 1.351 % (0.953–3.051) | 0.114 G/s | 32.9 mW | 30.3 MB | 99.6 MB | 30.5 MB | 99.8 MB | 3/4 |
| iced | 2.104 % (1.405–2.964) | 0.028 G/s | 12.4 mW | 501.0 MB | 464.9 MB | 501.0 MB | 464.9 MB | 3/3 |
| bunny_ui-door | 2.151 % (1.745–2.557) | 0.111 G/s | 13.5 mW | 29.5 MB | 93.1 MB | 29.7 MB | 93.4 MB | 2/3 |
| floem | 7.533 % (2.239–7.793) | 0.281 G/s | 21.8 mW | 151.6 MB | 105.5 MB | 147.7 MB | 105.6 MB | 3/3 |
| egui | 9.676 % (9.133–22.813) | 1.341 G/s | 500.9 mW | 309.7 MB | 131.2 MB | 305.5 MB | 131.2 MB | 3/3 |
| makepad | 9.708 % (3.515–12.537) | 0.185 G/s | 117.7 mW | 273.6 MB | 107.4 MB | 273.3 MB | 107.5 MB | 3/4 |
| slint | — | — | — | — | — | — | — | 0/5 |
| swiftui | — | — | — | — | — | — | — | 0/4 |

### Frames (separate pass, a tape of every frame)

| framework | sample | frames | frames/s | interval p50 | p95 | p99 | max | admitted |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| bunny_ui | table-wheel | 1188 | 118.776 | 8.300 ms | 8.900 ms | 9.500 ms | 12.500 ms | yes |
| bunny_ui | stream | 300 | 29.997 | 33.000 ms | 40.300 ms | 41.600 ms | 43.300 ms | yes |
| bunny_ui | canvas | not exposed | — | — | — | — | — | yes |
| bunny_ui | editor-type-400 | 100 | 9.995 | 100.200 ms | 107.000 ms | 108.200 ms | 108.200 ms | yes |
| gpui | table-wheel | not exposed | — | — | — | — | — | yes |
| gpui | stream | not exposed | — | — | — | — | — | yes |
| gpui | canvas | not exposed | — | — | — | — | — | yes |
| floem | table-wheel | 1194 | 119.400 | 8.357 ms | 9.436 ms | 9.857 ms | 10.381 ms | yes |
| floem | stream | 301 | 30.097 | 33.067 ms | 39.911 ms | 41.702 ms | 42.141 ms | yes |
| floem | canvas | 602 | 60.140 | 16.665 ms | 16.782 ms | 17.671 ms | 21.341 ms | yes |
| floem | editor-type-400 | 100 | 9.990 | 99.719 ms | 106.516 ms | 109.851 ms | 109.851 ms | no |
| floem | editor-type-400 | 100 | 9.990 | 100.062 ms | 106.801 ms | 109.168 ms | 109.168 ms | yes |
| iced | table-wheel | 1183 | 118.276 | 8.324 ms | 9.224 ms | 10.402 ms | 18.374 ms | yes |
| iced | stream | 303 | 30.276 | 33.021 ms | 40.117 ms | 42.251 ms | 42.681 ms | yes |
| iced | canvas | 600 | 59.940 | 16.551 ms | 22.662 ms | 24.435 ms | 25.639 ms | yes |
| iced | editor-type-400 | 100 | 9.990 | 100.081 ms | 108.437 ms | 109.677 ms | 109.677 ms | yes |
| slint | table-wheel | 1187 | 118.700 | 8.332 ms | 8.529 ms | 9.497 ms | 18.694 ms | no |
| slint | stream | 1111 | 111.044 | 8.332 ms | 8.471 ms | 33.329 ms | 44.311 ms | yes |
| slint | canvas | 607 | 60.670 | 16.663 ms | 16.826 ms | 16.916 ms | 23.519 ms | yes |
| slint | editor-type-400 | 233 | 23.288 | 8.387 ms | 99.996 ms | 100.656 ms | 100.781 ms | no |
| egui | table-wheel | 1177 | 117.688 | 8.316 ms | 8.858 ms | 16.384 ms | 16.956 ms | yes |
| egui | stream | 614 | 61.369 | 8.294 ms | 34.549 ms | 36.084 ms | 37.410 ms | yes |
| egui | canvas | 601 | 60.070 | 16.663 ms | 17.392 ms | 17.665 ms | 27.394 ms | yes |
| egui | editor-type-400 | 317 | 31.684 | 4.804 ms | 95.488 ms | 96.047 ms | 97.589 ms | yes |
| dioxus | table-wheel | not exposed | — | — | — | — | — | yes |
| dioxus | stream | not exposed | — | — | — | — | — | yes |
| dioxus | canvas | not exposed | — | — | — | — | — | yes |
| makepad | table-wheel | not exposed | — | — | — | — | — | no |
| makepad | stream | not exposed | — | — | — | — | — | yes |
| makepad | canvas | not exposed | — | — | — | — | — | yes |
| makepad | editor-type-400 | not exposed | — | — | — | — | — | yes |
| swiftui | table-wheel | not exposed | — | — | — | — | — | yes |
| swiftui | stream | not exposed | — | — | — | — | — | yes |
| swiftui | canvas | 568 | 56.772 | 16.664 ms | 16.844 ms | 17.006 ms | 586.993 ms | no |
| swiftui | editor-type-400 | not exposed | — | — | — | — | — | yes |
| bunny_ui-door | table-wheel | 1183 | 118.300 | 8.300 ms | 8.600 ms | 9.700 ms | 23.500 ms | yes |
| bunny_ui-door | stream | 306 | 30.588 | 33.000 ms | 36.900 ms | 37.800 ms | 62.900 ms | yes |
| bunny_ui-door | canvas | 7 | 0.700 | 100.000 ms | 3517.100 ms | 3517.100 ms | 3517.100 ms | no |
| bunny_ui-door | editor-type-400 | 99 | 9.895 | 100.000 ms | 104.600 ms | 105.100 ms | 105.100 ms | yes |

### Rejected samples

94 samples were disturbed by other processes on the machine, rejected, and run again; their logs are in `raw/` and their rows in `samples.tsv`.

- diagnostic round 0, iced `diag-wheel`: SCENE_DOWN: row 30 cell `jagged-meadow-4bae4cc4` has ink 90.5..234 pt, column at 90 (`raw/diagnostic-0-iced-diag-wheel.log`)
- diagnostic round 0, dioxus `diag-wheel`: SCENE_DOWN: row 30 cell `jagged-meadow-4bae4cc4` has ink 90.5..234 pt, column at 90 (`raw/diagnostic-0-dioxus-diag-wheel.try2.log`)
- measure round 1, floem `table-rest`: the producer was late: 0.0 ms on a step, 22.0 ms on the duration (`raw/measure-1-floem-table-rest.log`)
- measure round 1, slint `editor-type-30k`: the app finished 7508 ms after the requested duration (`raw/measure-1-slint-editor-type-30k.try5.log`)
- measure round 1, swiftui `editor-type-30k`: the app finished 2637 ms after the requested duration (`raw/measure-1-swiftui-editor-type-30k.log`)
- measure round 1, slint `editor-append-30k`: the app finished 6450 ms after the requested duration (`raw/measure-1-slint-editor-append-30k.try3.log`)
- measure round 1, swiftui `editor-append-30k`: the app finished 3278 ms after the requested duration (`raw/measure-1-swiftui-editor-append-30k.log`)
- measure round 1, bunny_ui-door `editor-append-30k`: editor: the final text is not the requested text (`raw/measure-1-bunny_ui-door-editor-append-30k.log`)
- measure round 2, dioxus `table-rest`: SCENE_DONE: the window is not visible (`raw/measure-2-dioxus-table-rest.try3.log`)
- measure round 2, makepad `table-rest`: SCENE_DONE: the window is not visible (`raw/measure-2-makepad-table-rest.try2.log`)
- measure round 2, swiftui `table-wheel`: the producer was late: 22.4 ms on a step, 1.4 ms on the duration (`raw/measure-2-swiftui-table-wheel.log`)
- measure round 2, slint `editor-type-30k`: the app finished 6152 ms after the requested duration (`raw/measure-2-slint-editor-type-30k.log`)
- measure round 2, slint `editor-append-30k`: the app finished 5264 ms after the requested duration (`raw/measure-2-slint-editor-append-30k.log`)
- measure round 2, swiftui `editor-append-30k`: the app finished 2901 ms after the requested duration (`raw/measure-2-swiftui-editor-append-30k.try2.log`)
- measure round 3, bunny_ui `stream`: SCENE_DONE: the offset is Some(5080.0), not 0 | SCENE_DONE: field 0 is not `message 0: a token lands, and the list grows by one line` at 8 pt in Menlo 13 | SCENE_DONE right: stripe 0 is 16 pt, not 28 | SCENE_DONE left: 29 stripes where 28 are expected | SCENE_DONE: message 0 ends at 461.5 pt for 56 characters (`raw/measure-3-bunny_ui-stream.try2.log`)
- measure round 3, slint `editor-type-30k`: the app finished 4374 ms after the requested duration (`raw/measure-3-slint-editor-type-30k.log`)
- measure round 3, slint `editor-append-30k`: the app finished 4537 ms after the requested duration (`raw/measure-3-slint-editor-append-30k.log`)
- measure round 3, swiftui `editor-append-30k`: the app finished 3185 ms after the requested duration (`raw/measure-3-swiftui-editor-append-30k.log`)
- frames round 0, slint `frames-table-wheel`: SCENE_READY right: stripe 1 is 21 pt, not 24 | SCENE_READY left: stripe 1 is 21 pt, not 24 | SCENE_READY: row 0 cell `eager-lantern-4f` has ink 90.5..241 pt, column at 90 (`raw/frames-0-slint-frames-table-wheel.log`)
- frames round 0, slint `frames-editor-type-400`: editor: the final text is not the requested text | SCENE_READY: the window is not visible (`raw/frames-0-slint-frames-editor-type-400.log`)
- frames round 0, makepad `frames-table-wheel`: SCENE_DONE: row 0 cell `eager-lantern-4f` has ink 90.5..198 pt, column at 90 (`raw/frames-0-makepad-frames-table-wheel.log`)
- frames round 0, swiftui `frames-canvas`: SCENE_DONE: the window is not visible | SCENE_DONE: the window's pixels could not be read | SCENE_DONE: no marker on the canvas (`raw/frames-0-swiftui-frames-canvas.log`)
- frames round 0, bunny_ui-door `frames-canvas`: the canvas painted 44.0 frames a second, not 60 (`raw/frames-0-bunny_ui-door-frames-canvas.log`)
