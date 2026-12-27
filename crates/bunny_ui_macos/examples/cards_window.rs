//! A page of cards under a header that stays, scrolled by itself: the scene hop is measured on,
//! made of views. `--plain` has the header hide what is under it; `--hand` leaves the scrolling to
//! whoever looks.
//!
//! ```sh
//! BUNNY_PRESENT_TRACE=/tmp/cards.trace cargo run --release -p bunny-ui-macos --example cards_window
//! ```

#![cfg_attr(not(target_os = "macos"), allow(dead_code, unused_imports))]

use std::time::{Duration, Instant};

use bunny_ui::layout::{Gradient, Size, UnitPoint};
use bunny_ui::prelude::*;

const CARDS: usize = 60;
const TURNS: u32 = 150;
const LINE: &str = "Um parágrafo comum de texto que enche a coluna e obriga o navegador a desenhar glifos de verdade em cada tile da página. ";

#[derive(Clone)]
struct Cards {
    frosted: bool,
    hand: bool,
}

fn hue(degrees: usize, light: f64) -> Color {
    let channel = |of: f64| {
        let k = (of + degrees as f64 / 30.0) % 12.0;
        let reach = 0.65 * light.min(1.0 - light);
        ((light - reach * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)) * 255.0) as u8
    };
    Color::rgba(channel(0.0), channel(8.0), channel(4.0), 255)
}

fn card(index: usize) -> impl UnaryView {
    vstack((
        text(format!("Item {index}")).font_size(24.0).bold(),
        spacer().frame(640.0, 360.0).background_gradient(
            Gradient::linear(hue(index * 23 % 360, 0.6), hue(index * 51 % 360, 0.4))
                .direction(UnitPoint::TOP_LEADING, UnitPoint::BOTTOM_TRAILING),
        ),
        text(LINE.repeat(4)).font_size(16.0).frame_width(648.0),
    ))
    .spacing(16.0)
    .padding_length(16.0)
    .background_color(Color::WHITE)
    .corner_radius(14.0)
    .shadow_color(14.0, Color::rgba(0, 0, 0, 46))
}

impl Component for Cards {
    fn body(self) -> impl View {
        let hand = self.hand;
        let header = text("Topo").frame_max(f64::INFINITY, 56.0, Alignment::Leading).frame_height(56.0);
        let clear = Color::rgba(255, 255, 255, 178);
        let glass = Glass::frosted().blur(12.0).tint(clear).saturation(1.0).chromatic(0.0);
        zstack((
                scroll(
                    vstack((for_each((0..CARDS).collect::<Vec<_>>(), |index| index.to_string(), |index| card(*index))
                        .vertical()
                        .spacing(20.0),))
                    .padding_edge(Edge::Top, 76.0)
                    .frame_max(f64::INFINITY, f64::INFINITY, Alignment::Top),
                ),
                if self.frosted {
                    bunny_ui::view::Either::First(header.glass(glass))
                } else {
                    bunny_ui::view::Either::Second(header.background_color(Color::WHITE))
                },
        ))
        .alignment(Alignment::Top)
        .foreground_color(Color::BLACK)
        .background_color(Color::hex(0xF3F4F6))
        .task(move || async move {
            if hand {
                return;
            }
            let (sender, receiver) = task::channel::<bool>();
            // the pace of hop's own bench
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(4));
                let started = Instant::now();
                for turn in 0..TURNS {
                    let due = started + Duration::from_millis(16 * u64::from(turn));
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                    let _ = sender.send(true);
                }
                std::thread::sleep(Duration::from_secs(1));
                let _ = sender.send(false);
            });
            while let Some(turn) = receiver.recv().await {
                if !turn {
                    std::process::exit(0);
                }
                #[cfg(target_os = "macos")]
                bunny_ui_macos::drive::wheel(600.0, 500.0, 0.0, -40.0);
            }
        })
    }
}

#[cfg(target_os = "macos")]
fn main() {
    let asked = |flag: &str| std::env::args().any(|arg| arg == flag);
    let (frosted, hand) = (!asked("--plain"), asked("--hand"));
    bunny_ui_macos::run_window("cards", Size { width: 1280.0, height: 800.0 }, Cards { frosted, hand });
}

#[cfg(not(target_os = "macos"))]
fn main() {} // this example is macOS-only
