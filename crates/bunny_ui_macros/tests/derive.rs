//! What `#[derive(Component)]` writes, on structs with no view in them:
//! the derive needs nothing of the framework.

use bunny_ui_macros::Component;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Tone {
    #[default]
    Neutral,
    Info,
}

/// A badge.
#[derive(Component, Clone, Debug, PartialEq)]
pub struct Badge {
    /// The text the badge shows.
    label: String,
    tone: Tone,
    count: Option<u32>,
}

#[test]
fn the_function_makes_the_struct_with_each_field_at_its_default() {
    assert_eq!(badge(), Badge { label: String::new(), tone: Tone::Neutral, count: None });
}

#[test]
fn a_method_sets_its_field_and_returns_the_struct() {
    let made: Badge = badge().label("Inbox".to_owned()).count(Some(3));
    assert_eq!(made, Badge { label: "Inbox".to_owned(), tone: Tone::Neutral, count: Some(3) });
}

#[test]
fn the_struct_literal_and_the_function_mix() {
    let made = Badge { count: Some(1), ..badge().tone(Tone::Info) };
    assert_eq!(made, Badge { label: String::new(), tone: Tone::Info, count: Some(1) });
}

#[derive(Component, Debug, PartialEq)]
struct Counter {
    #[required]
    start: i32,
    step: i32,
    #[required]
    name: &'static str,
}

#[test]
fn a_required_field_is_an_argument_in_field_order() {
    assert_eq!(counter(10, "a"), Counter { start: 10, step: 0, name: "a" });
    assert_eq!(counter(10, "a").step(2).start(11), Counter { start: 11, step: 2, name: "a" });
}

#[derive(Component, Debug, PartialEq)]
struct Title {
    #[component(into)]
    text: String,
    #[component(skip)]
    revision: u32,
}

#[test]
fn an_into_method_converts_and_a_skipped_field_has_no_method() {
    assert_eq!(title().text("Inbox"), Title { text: "Inbox".to_owned(), revision: 0 });
}

#[derive(Component, Debug, PartialEq)]
struct Card<C: Clone, T, const N: usize = 2>
where
    T: PartialEq,
{
    content: C,
    extra: T,
    #[required]
    sides: [u8; N],
}

#[test]
fn generics_bounds_and_const_parameters_pass_through() {
    let made: Card<String, u8, 2> = card([1, 2]).content("x".to_owned());
    assert_eq!(made, Card { content: "x".to_owned(), extra: 0, sides: [1, 2] });
}

#[derive(Component, Debug, PartialEq)]
#[component(init = make_row)]
struct HTTPRow {
    r#type: u8,
}

#[derive(Component, Debug, PartialEq)]
#[component(init = false)]
struct Plain {
    value: u8,
}

/// Written by hand: the derive made none.
fn plain() -> Plain {
    Plain { value: 7 }
}

#[test]
fn the_function_takes_another_name_or_is_left_out() {
    assert_eq!(make_row().r#type(4), HTTPRow { r#type: 4 });
    assert_eq!(plain().value(8), Plain { value: 8 });
}

#[derive(Component, Debug, PartialEq)]
struct Divider;

#[derive(Component, Debug, PartialEq)]
struct SearchField {}

#[test]
fn a_struct_with_no_fields_still_gets_its_function() {
    assert_eq!(divider(), Divider);
    assert_eq!(search_field(), SearchField {});
}

mod inner {
    use bunny_ui_macros::Component;

    #[derive(Component)]
    pub struct Hidden {
        secret: u8,
    }

    impl Hidden {
        pub fn read(&self) -> u8 {
            self.secret
        }
    }
}

#[test]
fn a_private_field_is_set_from_outside_through_its_method() {
    assert_eq!(inner::hidden().secret(9).read(), 9);
}
