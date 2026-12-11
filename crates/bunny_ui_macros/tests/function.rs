//! What `#[component]` writes from a function, against a small `View`
//! of the test's own: the macro takes the trait from the signature and
//! needs nothing of the framework.

use bunny_ui_macros::{Component, component};

/// A view that is only its text.
pub trait View: Clone + 'static {
    fn body(self) -> impl View;

    fn shown(self) -> String {
        self.body().shown()
    }
}

#[derive(Clone)]
struct Text(String);

impl View for Text {
    fn body(self) -> impl View {
        self
    }

    fn shown(self) -> String {
        self.0
    }
}

#[derive(Clone, Copy, Default)]
enum Tone {
    #[default]
    Neutral,
    Info,
}

/// A badge: its label and its tone.
#[component]
fn badge(label: String, tone: Tone) -> impl View {
    let mark = match tone {
        Tone::Neutral => "",
        Tone::Info => "!",
    };
    Text(format!("{label}{mark}"))
}

#[test]
fn the_function_takes_no_parameters_and_each_one_is_a_method() {
    assert_eq!(badge().shown(), "");
    assert_eq!(badge().label("Inbox".to_owned()).tone(Tone::Info).shown(), "Inbox!");
}

#[test]
fn the_struct_has_the_name_of_the_function_in_camel_case() {
    let made: Badge = badge().label("x".to_owned());
    assert_eq!(made.clone().shown(), "x");
}

#[component]
fn counter(start: i32, #[component(into)] unit: String, mut step: i32) -> impl View {
    step += 1;
    Text(format!("{start}{unit}+{step}"))
}

#[test]
fn a_parameter_takes_the_attributes_of_a_field() {
    assert_eq!(counter().start(10).shown(), "10+1");
    assert_eq!(counter().start(10).unit("px").step(4).shown(), "10px+5");
}

#[component(name = WideCard)]
fn card<C>(content: Option<C>, title: String) -> impl View
where
    C: View,
{
    Text(format!("{title}[{}]", content.map(|content| content.shown()).unwrap_or_default()))
}

#[test]
fn generics_a_where_clause_and_a_given_name_pass_through() {
    let made: WideCard<Text> = card().content(Some(Text("in".to_owned()))).title("t".to_owned());
    assert_eq!(made.shown(), "t[in]");
}

#[component]
fn divider() -> impl View {
    Text("--".to_owned())
}

#[test]
fn a_function_with_no_parameters_is_a_component_with_no_fields() {
    assert_eq!(divider().shown(), "--");
    assert_eq!(Divider {}.shown(), "--");
}

// the derive and the attribute in one file: the field attribute
// `#[component(…)]` and the macro `#[component]` do not collide
#[derive(Component, Clone)]
struct Title {
    #[component(into)]
    text: String,
}

impl View for Title {
    fn body(self) -> impl View {
        Text(self.text)
    }
}

#[test]
fn the_derive_and_the_attribute_live_in_one_file() {
    assert_eq!(title().text("both").shown(), "both");
}

mod inner {
    use super::{Text, View};
    use bunny_ui_macros::component;

    #[component]
    pub fn hidden(secret: u8) -> impl View {
        Text(secret.to_string())
    }
}

#[test]
fn a_public_function_is_reached_from_outside_its_module() {
    use View as _;
    assert_eq!(inner::hidden().secret(9).shown(), "9");
    let _: inner::Hidden = inner::hidden();
}
