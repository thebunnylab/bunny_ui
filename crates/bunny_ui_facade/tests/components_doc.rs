#![cfg(feature = "derive")]
#![forbid(unsafe_code)]
//! The code of `docs/components.md`, compiled and rendered: the page
//! and this file change together.

use bunny_ui::prelude::*;

#[derive(Clone, Copy, Default)]
enum Tone {
    #[default]
    Neutral,
    Info,
}

impl Tone {
    fn color(self) -> Color {
        match self {
            Tone::Neutral => Color::BLACK,
            Tone::Info => Color::WHITE,
        }
    }
}

mod a_struct_with_a_body {
    use super::*;

    #[derive(Clone, Copy)]
    pub struct Counter {
        pub count: State<i32>,
    }

    impl View for Counter {
        fn body(self) -> impl View {
            vstack((text!("Count: {}", self.count), button(text("Tap"), move || self.count.add(1))))
        }
    }

    pub fn two() -> impl View {
        vstack((Counter { count: State::new(0) }, Counter { count: State::new(10) }.padding()))
    }
}

mod the_function_that_makes_the_struct {
    use super::*;

    #[derive(Component, Clone)]
    pub struct Badge {
        label: String,
        tone: Tone,
        count: Option<u32>,
    }

    impl View for Badge {
        fn body(self) -> impl View {
            let count = self.count.map_or(String::new(), |count| format!(" ({count})"));
            text(format!("{}{count}", self.label)).foreground_color(self.tone.color())
        }
    }

    #[derive(Component, Clone, Copy)]
    pub struct Counter {
        count: State<i32>,
        #[required]
        step: i32,
    }

    impl View for Counter {
        fn body(self) -> impl View {
            button(text!("{}", self.count), move || self.count.add(self.step))
        }
    }

    pub fn all() -> impl View {
        let (label, tone, count) = ("literal".to_owned(), Tone::Info, None);
        vstack((
            badge(),
            badge().label("Inbox".to_owned()),
            badge().label("Inbox".to_owned()).count(Some(3)),
            Badge { label, tone, count },
            badge().label("Inbox".to_owned()).padding(),
            counter().step(2),
            counter().step(2).count(State::new(10)),
        ))
    }
}

mod a_component_written_as_a_function {
    use super::*;

    #[component]
    pub fn badge(label: String, tone: Tone) -> impl View {
        let taps = State::new(0);
        button(text!("{} ({})", label, taps), move || taps.add(1)).foreground_color(tone.color())
    }

    #[component]
    pub fn counter(#[required] step: i32, #[component(into)] unit: String) -> impl View {
        text(format!("{step}{unit}"))
    }

    #[component]
    pub fn card<C: View>(#[required] content: C) -> impl View {
        vstack((text("card"), content))
    }

    pub fn all() -> impl View {
        vstack((
            badge().label("Inbox".to_owned()).tone(Tone::Info).padding(),
            counter().step(2).unit("px"),
            card().content(counter().step(1)),
        ))
    }
}

mod a_plain_function {
    use super::*;

    pub fn title(label: impl Into<String>) -> impl View {
        text(label.into()).font(Font::Title)
    }

    pub fn tally(label: &'static str) -> impl View {
        let count = State::new(0);
        button(text!("{}: {}", label, count), move || count.add(1))
    }

    pub fn rows(names: Vec<String>) -> impl Views {
        names.into_iter().map(|name| text(name)).collect::<Vec<_>>()
    }

    #[derive(Clone)]
    pub struct Pair;

    impl View for Pair {
        fn body(self) -> impl View {
            vstack((text("a"), text("b")))
        }
    }

    #[derive(Clone)]
    pub struct Banner {
        pub message: Option<String>,
    }

    impl View for Banner {
        fn body(self) -> impl View {
            self.message.map(|message| text(message).padding())
        }
    }

    pub fn all() -> impl View {
        vstack((
            Banner { message: Some("banner".to_owned()) },
            Banner { message: None }.padding(),
            title("Inbox").padding(),
            a_component_written_as_a_function::counter().step(1),
            tally("a"),
            vstack(rows(vec!["x".to_owned(), "y".to_owned()])),
            Pair,
        ))
    }
}

#[test]
fn every_sample_of_the_page_renders() {
    let runtime = Runtime::scene("components-doc");
    let tree = runtime.render_stable(&vstack((
        a_struct_with_a_body::two(),
        the_function_that_makes_the_struct::all(),
        a_component_written_as_a_function::all(),
        a_plain_function::all(),
    )));
    for expected in ["Count: 0", "Count: 10", "Inbox (3)", "literal", "Inbox (0)", "2px", "card", "a: 0", "\"x\"", "\"y\"", "banner"] {
        assert!(tree.contains(expected), "`{expected}` is not in\n{tree}");
    }
}
