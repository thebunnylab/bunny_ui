//! A counter that mounts its first view from `main`.
//!
//! cargo run -p bunny-ui --example counter

use bunny_ui::prelude::*;

#[derive(Clone, Copy)]
struct Counter {
    count: State<i32>,
}

impl Component for Counter {
    fn body(self) -> impl View {
        vstack!(
            text!("Count: {}", self.count).font(Font::Title),
            spacer(),
            button(text("Tap me!"), move || self.count.add(1)),
        )
        .alignment(HorizontalAlignment::Leading)
        .padding()
    }
}

fn home() -> impl View {
    Counter { count: State::new(0) }
}

fn main() {
    bunny_ui::mount(home);
}
