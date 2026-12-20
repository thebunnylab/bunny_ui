//! The built-in views, written the Rust way — generic end to end.
//!
//! Stack child placement parity:
//!
//! | Parameter | Native | DOM / served HTML |
//! | --- | --- | --- |
//! | `LazyVGrid(columns: n × .flexible())` | `grid!((…)).columns(n)` | Sparse equal-width CSS grid |
//! | `.position(x, y)` | Physical point, out of row/column flow; contributes to layer extent | Absolute in row/column, margins in layers; see `docs/freeform.md` |

//!
//! | Swift                            | bunny_ui                          |
//! |----------------------------------|-----------------------------------|
//! | `Text("x")`                      | [`text("x")`]                     |
//! | `VStack { }`                     | [`vstack((…))`]                   |
//! | `VStack(alignment: .leading) { }`| [`vstack((…)).alignment(Leading)`]|
//! | `List(items, id: \.id) { }`      | [`list(items, id, row)`]          |
//! | `Section(header: …) { }`         | [`section(header, (…))`]          |
//! | `NavigationStack(path: $p) { }`  | [`navigation_stack(path, root)`](crate::nav::navigation_stack) |
//! | `Button(action:) { Text(…) }`    | [`button(label, action)`]         |
//! | `ForEach(items, id: \.id) { }`   | [`for_each(items, id, row)`]      |
//! | `EmptyView`                      | [`empty()`]                       |
//!
//! Children are tuples (the implicit `TupleView` of a `@ViewBuilder`
//! block), not `Vec<AnyView>` — arity at compile time, zero
//! erasure. Where Swift prints an explicit `TupleView` node, the port
//! calls [`tuple`]. Configuration goes *after* the children, in methods
//! (`.alignment(…)`, `.spacing(…)`) — the default vanishes from the
//! callsite, like Swift's omitted argument. Signature convention: content
//! first, behavior (closures) last.

#[cfg(feature = "canvas")]
pub use crate::line_chart::{
    ChartDomain, ChartError, LineChart, LineSample, LineSeries, line_chart,
};
pub use crate::progress::{ProgressView, progress_view};
#[cfg(feature = "canvas")]
pub use crate::slider::{Slider, SliderRange, SliderRangeError, slider};
#[cfg(feature = "canvas")]
pub use crate::stepper::{StepValue, Stepper, stepper};

use std::collections::HashSet;
use std::fmt::Debug;
use std::rc::Rc;
use std::sync::Arc;

use motor::state::{Binding, Context};
use motor::view::RenderNode;

use crate::erased::{Erased, erased};
use crate::layout::{
    Axis, Color, Corners, CrossAlign, Edges, Fraction, LayoutNode, SeamUnit, VisualProps,
};
use crate::reconciler::LastRun;
use crate::state_ext::StateExt;
use crate::view::{Either, NodeList, Single, View};

/// Several layout nodes becoming ONE (composite labels, sections, explicit
/// tuples): one child passes straight through; several stack vertically.
pub(crate) fn wrap_layout(children: Vec<LayoutNode>) -> LayoutNode {
    let mut children = children;
    if children.len() == 1 {
        children.remove(0)
    } else {
        LayoutNode::Stack {
            axis: Axis::Vertical,
            spacing: 0.0,
            align: CrossAlign::Start,
            children,
            hints: Default::default(),
            action: None,
        }
    }
}

// MARK: - Leaves

/// `Text("…")` — `Rc<str>` for cheap clones (views are values).
#[derive(Clone)]
pub struct Text {
    /// What the text reads.
    pub source: crate::bind::TextSource,
    /// The runs of a [`rich_text`] paragraph — `None` for a text in one
    /// face, which is every `text(…)`.
    pub marks: Option<Rc<crate::layout::TextMarks>>,
    /// Where `text(…)` was called; an `IntoText` names itself until then.
    pub(crate) site: crate::provenance::Site,
}

impl View for Text {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::Text,
            None,
        );
    }
}

impl Text {
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, _ctx: &Context, out: &mut NodeList) {
        // a text that reads for itself takes its key here, where the
        // cursor names the node; the print shows what it reads now
        let content = self.source.place();
        out.push(match (&content, crate::view::print_enabled()) {
            (_, false) => RenderNode::leaf(String::new()),
            // the print of a text that reads for itself reads it too:
            // what the tree shows is what the node shows
            (crate::bind::TextSource::Bound(bound), true) => {
                let bound = Rc::clone(bound);
                RenderNode::live(Rc::new(move || format!("Text({:?})", bound.get())))
            }
            (fixed, true) => RenderNode::leaf(format!("Text({:?})", fixed.get())),
        });
        let semantics = crate::accessibility::capturing()
            .then(motor::identity::cursor_scope_rc)
            .flatten()
            .map(|path| {
                Rc::new(crate::accessibility::Semantics::Text {
                    path,
                    content: content.clone(),
                })
            });
        out.push_layout(LayoutNode::Text {
            content,
            highlights: self.marks.clone(),
            truncation: None,
            hints: crate::layout::ElementHints {
                semantics,
                ..Default::default()
            },
            action: None,
        });
    }
}

/// One run of a [`rich_text`] paragraph: its words, and how they differ
/// from the paragraph around them. A slot it does not name is the
/// paragraph's — `run("bold").bold()` keeps the paragraph's size, family
/// and ink.
#[derive(Clone, Debug)]
pub struct Run {
    words: Arc<str>,
    style: crate::layout::RunStyle,
}

/// A run of words for [`rich_text`].
pub fn run(words: impl Into<Arc<str>>) -> Run {
    Run {
        words: words.into(),
        style: crate::layout::RunStyle::default(),
    }
}

impl Run {
    /// `<strong>` — the run in the bold weight.
    pub fn bold(self) -> Self {
        self.weight(crate::text_engine::Weight::Bold)
    }

    /// The run at a weight by name.
    pub fn weight(mut self, weight: crate::text_engine::Weight) -> Self {
        self.style.font.weight = Some(weight);
        self
    }

    /// `<em>` — the run leaning.
    pub fn italic(mut self) -> Self {
        self.style.font.slant = Some(crate::text_engine::Slant::Italic);
        self
    }

    /// `<code>` — the run in the monospaced face.
    pub fn monospaced(mut self) -> Self {
        self.style.font.design = Some(crate::text_engine::FontDesign::Mono);
        self
    }

    /// The run at another size, in points.
    pub fn font_size(mut self, size: f64) -> Self {
        self.style.font.size = Some(size);
        self
    }

    /// The run in a named family.
    pub fn family(mut self, name: &str) -> Self {
        self.style.font.family = Some(crate::text_engine::Family::named(name));
        self
    }

    /// The run's ink.
    pub fn foreground_color(mut self, color: Color) -> Self {
        self.style.color = Some(color);
        self
    }

    /// A ground behind the run's line box — `<mark>`, an inserted clause.
    pub fn background_color(mut self, color: Color) -> Self {
        self.style.background = Some(color);
        self
    }

    /// A rule under the run, in its ink (`None`) or a colour of its own.
    pub fn underline(mut self, color: Option<Color>) -> Self {
        self.style.decoration.underline = Some(color.into());
        self
    }

    /// `<del>` — a rule through the run, in its ink (`None`) or a colour
    /// of its own (`text-decoration-color`).
    pub fn strikethrough(mut self, color: Option<Color>) -> Self {
        self.style.decoration.strikethrough = Some(color.into());
        self
    }
}

impl<S: Into<Arc<str>>> From<S> for Run {
    fn from(words: S) -> Run {
        run(words)
    }
}

/// A paragraph of styled runs — `Text("a") + Text("b").bold()` in
/// SwiftUI, `<p>a <strong>b</strong></p>` in a page.
///
/// The runs are ONE text: one string, measured and broken as one
/// paragraph — a bold word wraps with its sentence, a `\n` inside a run
/// breaks the line — and read, selected and spoken as one. Every modifier
/// a text takes applies to the whole: `.font_size(…)` sets the size the
/// runs patch over, `.foreground_color(…)` the ink the runs that name
/// none wear, `.highlight(…)` lays its inks over the runs.
///
/// ```ignore
/// rich_text([
///     run("Fees are payable within "),
///     run("thirty (30)").strikethrough(Some(clay)),
///     run(" "),
///     run("forty-five (45)").background_color(sage),
///     run(" days."),
/// ])
/// .font_size(15.0)
/// ```
#[track_caller]
pub fn rich_text(runs: impl IntoIterator<Item = impl Into<Run>>) -> Text {
    let mut words = String::new();
    let mut spans = Vec::new();
    for run in runs {
        let run: Run = run.into();
        let start = words.len();
        words.push_str(&run.words);
        if run.style != crate::layout::RunStyle::default() && start < words.len() {
            spans.push(crate::layout::TextRun {
                start,
                end: words.len(),
                style: run.style,
            });
        }
    }
    let source = crate::bind::TextSource::Fixed(Arc::from(words));
    crate::diagnostics::text(&source);
    let marks = (!spans.is_empty()).then(|| {
        Rc::new(crate::layout::TextMarks {
            runs: spans,
            ..Default::default()
        })
    });
    Text {
        source,
        marks,
        site: crate::provenance::here(),
    }
}

/// Displays fixed text or a reactive state/binding. Reactive inputs read at
/// the text node, so changing them does not rerun the component body.
/// An eager `text(state.get())` instead reads the snapshot in the body.
#[track_caller]
pub fn text(value: impl crate::text_value::IntoText) -> Text {
    let mut text = value.into_text();
    crate::diagnostics::text(&text.source);
    text.site = crate::provenance::here();
    text
}

/// A text that reads for itself. The closure is the NODE's: it runs
/// when the node is placed, what it reads registers on the node, and a
/// write to any of it moves the text alone — no body re-runs. `text!`
/// spells this for a format; this is the door for a closure of one's
/// own.
///
/// A closure that reads nothing is a fixed text: it costs the same as
/// [`text`].
#[track_caller]
pub fn text_with<S: Into<Arc<str>>>(read: impl Fn() -> S + 'static) -> Text {
    Text {
        source: crate::bind::TextSource::Lazy(Rc::new(move || read().into())),
        marks: None,
        site: crate::provenance::here(),
    }
}

// The button chrome geometry (Role/Size come later; the future
// reference is height 26/34/44 with text 11/13/15). The COLORS come
// from the theme, read at render — retheme rebuilds the scene.
const BUTTON_RADIUS: f64 = 6.0;
const BUTTON_PAD_H: f64 = 14.0;
const BUTTON_PAD_V: f64 = 6.0;

#[derive(Clone, Copy)]
enum ButtonChrome {
    Standard,
    Plain,
}

/// `Button(action:) { label }` — the action lives in an `F: Fn()` field,
/// called statically (there is no `Rc<dyn Fn()>` here).
#[derive(Clone)]
pub struct Button<L, F> {
    label: L,
    action: F,
    disabled: bool,
    checked: Option<bool>,
    /// What the control is: the keys that activate it and the role
    /// assistive technology hears follow from it.
    kind: crate::layout::ControlKind,
    /// The choice a pop-up button shows, for assistive technology.
    value: Option<Arc<str>>,
    /// Whether the list of a pop-up button is open.
    expanded: Option<bool>,
    chrome: ButtonChrome,
    site: crate::provenance::Site,
}

impl<L, F> View for Button<L, F>
where
    L: View,
    F: Fn() + Clone + 'static,
{
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::Button,
            None,
        );
    }
}

impl<L, F> Button<L, F>
where
    L: View,
    F: Fn() + Clone + 'static,
{
    /// The node itself, before its site is sealed over it.
    pub(crate) fn render_unsited(&self, ctx: &Context, out: &mut NodeList) {
        let mut label = NodeList::new();
        self.label.render_into(ctx, &mut label);
        let (prints, layouts) = label.into_parts();
        out.push(RenderNode::branch(
            crate::view::print_label(self.kind.print_name()),
            prints,
        ));

        // inside a pass, the button is an interaction target: the frame joins
        // the hit-test under the identity path, and the action stays registered
        // in the reconciler (retained like the effects — skipped view, live button)
        let target = motor::identity::cursor_scope_rc().inspect(|path| {
            if !self.disabled {
                let action = self.action.clone();
                crate::reconciler::attribute_action(Rc::clone(path), Rc::new(move |_, _| action()));
            }
        });

        // the default chrome lives in the SCENE (the print stays as it was):
        // background with corners + built-in padding, hover/pressed states
        // included — the hit-rect becomes the whole chrome, not just the label.
        // The chrome is the target itself, and paints by its own hover
        let theme = crate::theme::current();
        let semantics = crate::accessibility::capturing()
            .then_some(target.as_ref())
            .flatten()
            .map(|path| {
                Rc::new(crate::accessibility::Semantics::Control {
                    path: Rc::clone(path),
                    enabled: !self.disabled,
                    checked: self.checked,
                    role: self.kind.role(),
                    value: self.value.clone(),
                    expanded: self.expanded,
                })
            });
        let content = wrap_layout(layouts);
        let (mut props, child) = match self.chrome {
            ButtonChrome::Standard => (
                VisualProps {
                    background: Some(theme.control),
                    background_hovered: Some(theme.control_hovered),
                    background_pressed: Some(theme.control_pressed),
                    corner_radius: Some(Corners::all(BUTTON_RADIUS)),
                    ..VisualProps::default()
                },
                LayoutNode::Padding {
                    edges: Edges {
                        top: BUTTON_PAD_V,
                        bottom: BUTTON_PAD_V,
                        leading: BUTTON_PAD_H,
                        trailing: BUTTON_PAD_H,
                    },
                    child: Box::new(content),
                },
            ),
            ButtonChrome::Plain => (VisualProps::default(), content),
        };
        props.opacity = self.disabled.then_some(0.5);
        out.push_layout(LayoutNode::Styled {
            props: props.shared(),
            child: Box::new(child),
            hints: crate::layout::ElementHints {
                semantics,
                address: Some(crate::layout::Address::shared(crate::layout::Address {
                    control: Some(crate::layout::ControlState {
                        enabled: !self.disabled,
                        checked: self.checked,
                        expanded: self.expanded,
                        kind: self.kind,
                    }),
                    ..Default::default()
                })),
                ..Default::default()
            },
            action: target,
        });
    }
}

impl<L, F> Button<L, F>
where
    F: Fn() + Clone + 'static,
{
    /// Pressing the button, for the headless demo.
    pub fn tap(&self) {
        if !self.disabled {
            (self.action)();
        }
    }

    /// A disabled button remains visible to assistive technology but cannot
    /// receive focus or activate through pointer, keyboard or native actions.
    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Keep activation, focus and accessibility while the label supplies all
    /// geometry and visuals. No default padding or button chrome is added.
    #[must_use]
    pub const fn plain(mut self) -> Self {
        self.chrome = ButtonChrome::Plain;
        self
    }

    /// Expose a custom two-state control without adding a checkbox glyph.
    /// The application owns the value and draws it in the label; Space and
    /// accessibility activation invoke the existing callback.
    #[must_use]
    pub const fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        // a button that publishes a checked value is a two-state control
        if matches!(self.kind, crate::layout::ControlKind::Button) {
            self.kind = crate::layout::ControlKind::Checkbox;
        }
        self
    }

    /// Expose a custom one-of-a-set control: a row of a list the
    /// application draws, a language among languages. It is a radio to
    /// the keyboard and to assistive technology — Enter and Space choose
    /// it, where a two-state control (`checked`) answers Space alone —
    /// and it says whether it is the one chosen. The application owns
    /// the choice and draws it in the label.
    #[must_use]
    pub const fn selected(mut self, selected: bool) -> Self {
        self.checked = Some(selected);
        self.kind = crate::layout::ControlKind::Radio;
        self
    }

    /// Say whether what the button opens is open — a list it discloses,
    /// a panel under it. The button stays a button; assistive technology
    /// hears "collapsed" or "expanded" with its name.
    #[must_use]
    pub const fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }
}

/// `Button(action:) { label }` — the label first (it is what you read), the
/// action last (long closures format better at the end, and it is the
/// convention of the whole API: content before, behavior after).
#[track_caller]
pub fn button<L, F>(label: L, action: F) -> Button<L, F>
where
    L: View,
    F: Fn() + Clone + 'static,
{
    Button {
        label,
        action,
        disabled: false,
        checked: None,
        kind: crate::layout::ControlKind::Button,
        value: None,
        expanded: None,
        chrome: ButtonChrome::Standard,
        site: crate::provenance::here(),
    }
}

/// What a built-in control asks of the button it is made of.
pub(crate) struct ControlSpec {
    pub kind: crate::layout::ControlKind,
    /// The value a two-state control publishes; `None` for a press.
    pub checked: Option<bool>,
    pub disabled: bool,
    /// The label draws everything: no padding and no chrome are added.
    pub plain: bool,
    pub site: crate::provenance::Site,
    /// The choice a pop-up button shows, and whether its list is open.
    pub shows: Option<(Arc<str>, bool)>,
}

/// The one place a built-in activation control is made. A switch, a
/// segment, a tab and a row of a list of choices are each a label over
/// this: the target, the focus stop, the keys, the disabled state and
/// the semantics are the button's own, written once.
pub(crate) fn control<L, F>(label: L, action: F, spec: ControlSpec) -> Button<L, F>
where
    L: View,
    F: Fn() + Clone + 'static,
{
    let (value, expanded) = spec
        .shows
        .map_or((None, None), |(value, open)| (Some(value), Some(open)));
    Button {
        label,
        action,
        disabled: spec.disabled,
        checked: spec.checked,
        kind: spec.kind,
        value,
        expanded,
        chrome: if spec.plain {
            ButtonChrome::Plain
        } else {
            ButtonChrome::Standard
        },
        site: spec.site,
    }
}

/// A labelled two-state control backed by the application's boolean binding.
#[derive(Clone)]
pub struct Checkbox<L> {
    label: L,
    value: Binding<bool>,
    disabled: bool,
    site: crate::provenance::Site,
}

impl<L> Checkbox<L> {
    /// Prevent focus and activation while preserving the label and checked state.
    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl<L: View + Clone> View for Checkbox<L> {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let checked = self.value.wrappedValue();
        let value = self.value.clone();
        let label = crate::hstack!(
            text(if checked { "☑" } else { "☐" }).accessibility_hidden(),
            self.label.clone(),
        );
        Button {
            label,
            action: move || value.set(!value.wrappedValue()),
            disabled: self.disabled,
            checked: Some(checked),
            kind: crate::layout::ControlKind::Checkbox,
            value: None,
            expanded: None,
            chrome: ButtonChrome::Standard,
            site: self.site,
        }
        .render_into(ctx, out);
    }
}

/// A checkbox toggles with Space and publishes its checked state to native AT.
#[track_caller]
pub fn checkbox<L: View + Clone>(label: L, value: Binding<bool>) -> Checkbox<L> {
    Checkbox {
        label,
        value,
        disabled: false,
        site: crate::provenance::here(),
    }
}

/// `TextField("Placeholder", text: $binding)` — a field of one line, or
/// of many. The app owns the STRING (the binding); the framework owns
/// caret, selection and focus (by structural identity, like scroll).
/// Editing arrives through a closure retained in the reconciler — a
/// skipped view's field stays editable.
#[derive(Clone)]
pub struct TextField {
    site: crate::provenance::Site,
    placeholder: Arc<str>,
    text: Binding<String>,
    multiline: bool,
    submit: Option<Rc<dyn Fn()>>,
    submit_on_enter: bool,
    yields_on_submit: bool,
    bare: bool,
    /// Between the edge and the text: the house's
    /// ([`crate::layout::FIELD_INSET`]) unless
    /// [`TextField::content_inset`] names another.
    inset: Option<Rc<crate::layout::Edges>>,
    secret: bool,
    editing: Option<Rc<dyn crate::text_input::EditingStrategy>>,
    nav_intercept: Option<Binding<bool>>,
    paste_image: Option<Rc<dyn Fn(crate::clipboard::ClipboardImage)>>,
    focus: Option<Rc<dyn Fn(bool)>>,
    keyboard: crate::text_input::KeyboardType,
    /// The beat that summons the field ([`TextField::focus_on`]).
    summon: Option<crate::beat::Summon>,
    autocomplete: Option<crate::text_input::Autocomplete>,
}

impl TextField {
    /// The field takes the keyboard each time `beat` rings, from whoever
    /// holds it, and gives it back to that holder when the field leaves
    /// the scene still holding it.
    ///
    /// ```ignore
    /// text_field("Filter", self.filter.binding()).focus_on(self.summon)
    /// ```
    ///
    /// A ring is answered once, and the [`Beat`](crate::beat::Beat) keeps
    /// how far it was answered. A field that leaves the scene and comes
    /// back does not answer the same ring again — the rule a find bar in
    /// a tab needs. [`ViewExt::auto_focus_beat`] with a number is the
    /// other rule: the field forgets the number when it leaves, which is
    /// right for a popup whose field is made new on each opening.
    ///
    /// Write it on the field, before the modifiers. It is a method of the
    /// field and not a modifier, so a place where it would be lost does
    /// not compile.
    ///
    /// [`ViewExt::auto_focus_beat`]: crate::ext::ViewExt::auto_focus_beat
    pub fn focus_on(mut self, beat: crate::beat::Beat) -> Self {
        self.summon = Some(crate::beat::Summon {
            beat,
            select: false,
        });
        self
    }

    /// [`TextField::focus_on`], and each ring also selects the field's
    /// whole text, so the next keys REPLACE what it holds — whether the
    /// ring moved the keyboard to the field or found it there.
    ///
    /// ```ignore
    /// text_field("Find", self.query.binding()).select_on(self.find)
    /// ```
    pub fn select_on(mut self, beat: crate::beat::Beat) -> Self {
        self.summon = Some(crate::beat::Summon { beat, select: true });
        self
    }

    /// Decorate native editing with a retained policy (for example modal editing).
    pub fn editing_strategy(
        mut self,
        strategy: Option<Rc<dyn crate::text_input::EditingStrategy>>,
    ) -> Self {
        self.editing = strategy;
        self
    }

    /// Hands the bare vertical arrows and the bare Enter to the app's keys
    /// while `intercepting` reads true: the field declines the three and
    /// the stroke walks on to the keymap, where an open popover's own
    /// context answers.
    ///
    /// A composer with a completion open is the case. ↑ and ↓ walk the
    /// list and Enter accepts the row, and a field of many lines would
    /// take all three first — the arrows for its caret, Enter for its
    /// break or its submit — so the list never heard them. Read live, at
    /// the stroke: the field stands aside for exactly as long as the list
    /// is up. Everything else stays the field's — typing, the horizontal
    /// arrows, Backspace — so the query keeps growing under the list, and
    /// shift or a modifier with the arrows still selects and walks.
    pub fn nav_intercept(mut self, intercepting: Binding<bool>) -> Self {
        self.nav_intercept = Some(intercepting);
        self
    }

    /// A paste that carries a PICTURE goes here instead of into the text:
    /// ⌘V with a screenshot on the clipboard hands `take` the image, and
    /// the field inserts nothing. A paste of text is the field's, as it
    /// always was. The composer's attachment queue is the case — an image
    /// has no place in a line of text, and pasted as text it is nothing.
    ///
    /// The picture is read only when the field is focused, the stroke is
    /// a paste and this door is open; where the shell cannot read
    /// pictures ([`crate::clipboard::read_image`]) the paste is text.
    pub fn on_paste_image(
        mut self,
        take: impl Fn(crate::clipboard::ClipboardImage) + 'static,
    ) -> Self {
        self.paste_image = Some(Rc::new(take));
        self
    }

    /// Chat-style submission: Enter submits and Shift+Enter inserts a newline.
    /// Multiline editors otherwise retain Enter for a newline. A modal editing
    /// strategy still receives the stroke first, so command mode can consume it.
    pub fn submit_on_enter(mut self) -> Self {
        self.submit_on_enter = true;
        self
    }

    /// What the field's OWN key runs — the pair of a button's
    /// `.on_click`. A one-line field submits on the bare Enter; a
    /// field of many lines keeps Enter for its break and submits on
    /// `⌘↵`, which is where every box with a Send button puts it.
    ///
    /// Naming no handler leaves the field exactly as it was: the
    /// stroke walks on to the app's keys, and a list under a search
    /// box still answers Enter.
    pub fn on_submit(mut self, submit: impl Fn() + 'static) -> Self {
        self.submit = Some(Rc::new(submit));
        self
    }

    /// After [`TextField::on_submit`] runs, hand the keyboard back to
    /// whoever lent it — the editor a find bar's beat borrowed it from —
    /// while the field stays on screen.
    ///
    /// Commit-and-go: Enter in a find bar keeps the bar and its matches,
    /// and the next keys walk them in the editor instead of typing into
    /// the query. A field that holds keys it was never lent (a click put
    /// them there) keeps them: there is nobody to hand them to.
    pub fn yield_on_submit(mut self) -> Self {
        self.yields_on_submit = true;
        self
    }

    /// The field took the keyboard (`true`) or let it go (`false`) — by a
    /// click or a tap on its own line, the Tab walk, the app's
    /// `focus_named`, an auto-focus, a blur.
    ///
    /// A form that paints its own focus ring is the case. The ring is the
    /// app's state and the keyboard is the framework's, and a press that
    /// lands on the field's own line is the field's: a click handler on the
    /// box around it never hears it, so the keys went to the new field and
    /// the ring stayed on the old one.
    ///
    /// The word arrives on the next turn, never inside the press or the
    /// pass that moved the keyboard — the handler may move it again.
    pub fn on_focus(mut self, heard: impl Fn(bool) + 'static) -> Self {
        self.focus = Some(Rc::new(heard));
        self
    }

    /// The keys a software keyboard lays out while this field holds it:
    /// an email's `@`, a code's number pad. What the field is FOR, said to
    /// the platform — a hardware keyboard ignores it.
    ///
    /// ```ignore
    /// text_field("", email).keyboard_type(KeyboardType::Email)
    /// ```
    pub fn keyboard_type(mut self, keyboard: crate::text_input::KeyboardType) -> Self {
        self.keyboard = keyboard;
        self
    }

    /// No chrome of its own — no ground, no edge, no rounded corner.
    ///
    /// A field wears the theme's box, which is right almost everywhere
    /// and wrong wherever the field IS the surface: a cell in a grid
    /// with its own stripes, a title that becomes editable in place, a
    /// line of a table. There the box is one the design never had, and
    /// there was no way to take it off.
    ///
    /// What is behind shows through, so the caller's own background is
    /// the ground. Everything that is not paint stays: the padding, the
    /// caret, the selection, the scroll that follows it, and the key
    /// gate.
    pub fn bare(mut self) -> Self {
        self.bare = true;
        self
    }

    /// The room between the field's edge and its text, edge by edge —
    /// [`FIELD_INSET`] (8 × 5 points) unless named here.
    ///
    /// A field set into a design's own padding — a search box whose
    /// chrome is a row, a composer whose card is the padding, a cell —
    /// counts that padding once: `.bare().content_inset(Edges::ZERO)`
    /// puts the text exactly where the design does, instead of 8 points
    /// further in. Measure, the text, the caret, the selection and the
    /// run's scroll all count from this inset, and so does the browser's
    /// `<input>`.
    ///
    /// [`FIELD_INSET`]: crate::layout::FIELD_INSET
    pub fn content_inset(mut self, inset: crate::layout::Edges) -> Self {
        self.inset = (inset != crate::layout::FIELD_INSET).then(|| Rc::new(inset));
        self
    }

    /// The field must not SHOW what it holds — a password box.
    ///
    /// Every character draws as a bullet and the platform is refused a
    /// copy (a cut takes nothing and deletes nothing); a paste still
    /// lands, because the secret is what leaves the box, never what
    /// enters it. The app keeps the real string in its binding and the
    /// caret still walks it character by character, so a click, a
    /// selection and an arrow all land where the eye says.
    ///
    /// The reveal a password box offers is this flag, off:
    ///
    /// ```ignore
    /// text_field("", password).secret(!revealed.get())
    /// ```
    pub fn secret(mut self, secret: bool) -> Self {
        self.secret = secret;
        self
    }

    /// What the field holds, said to the platform's autofill: a password
    /// manager fills a box that says it is the current password, and
    /// offers to save one from a box that says it is a new one.
    ///
    /// The element lowering writes it as the input's `autocomplete`
    /// attribute; a field that says nothing leaves the choice with the
    /// browser, and [`Autocomplete::Off`] asks for no suggestion at all.
    /// The macOS and iOS shells hand it to their input system with the
    /// focus, so Passwords fills the box in place; the other pixel shells
    /// have no input system that asks, and ignore it.
    ///
    /// A sign-in form says both halves, and names each box for a reader
    /// that cannot see the words beside it:
    ///
    /// ```ignore
    /// text_field("", email)
    ///     .autocomplete(Autocomplete::Username)
    ///     .accessibility_label("Email");
    /// text_field("", password)
    ///     .secret(true)
    ///     .autocomplete(Autocomplete::CurrentPassword)
    ///     .accessibility_label("Password");
    /// ```
    ///
    /// [`Autocomplete::Off`]: crate::text_input::Autocomplete::Off
    /// [`Autocomplete`]: crate::text_input::Autocomplete
    pub fn autocomplete(mut self, holds: crate::text_input::Autocomplete) -> Self {
        self.autocomplete = Some(holds);
        self
    }
}

impl View for TextField {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::Field,
            None,
        );
    }
}

impl TextField {
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, _ctx: &Context, out: &mut NodeList) {
        let scope = motor::identity::cursor_scope();
        // the text as one shared allocation, carried from the field's last
        // render: a note of a megabyte is borrowed from the binding and
        // compared, and copied only when it changed — once, for the
        // layout, the reads and the input method alike
        let lent = scope
            .as_deref()
            .and_then(crate::reconciler::editor_text)
            .unwrap_or_default();
        let version = self.text.version();
        let value = self
            .text
            .with(|value| crate::text_input::lend_text(&lent, value, version));
        out.push(RenderNode::leaf(if crate::view::print_enabled() {
            format!("TextField({:?}, text: {:?})", self.placeholder, value)
        } else {
            String::new()
        }));
        match scope {
            Some(path) => {
                let binding = self.text.clone();
                let multiline = self.multiline;
                let submit = self.submit.clone();
                let strategy = self.editing.clone();
                let key_strategy = self.editing.clone();
                let typing_strategy = self.editing.clone();
                let key_binding = self.text.clone();
                let lent_for_edit = lent.clone();
                let history = self.editing.is_none().then(|| {
                    crate::field_history::FieldHistory::new(
                        self.text.clone(),
                        lent.clone(),
                        crate::reconciler::retained_editor_history(&path),
                    )
                });
                let edit_history = history.clone();
                crate::reconciler::attribute_editor(
                    path.clone(),
                    crate::reconciler::EditorFn {
                    answered: self.summon.map(|summon| summon.beat.answered()),
                    submit_on_enter: self.submit_on_enter,
                    yields_on_submit: self.yields_on_submit,
                    nav_intercept: self.nav_intercept.clone(),
                    paste_image: self.paste_image.clone(),
                    focus: self.focus.clone(),
                    keyboard: self.keyboard,
                    text: lent.clone(),
                    read: {
                        let binding = self.text.clone();
                        let lent = lent.clone();
                        let lends = self.editing.is_none();
                        Rc::new(move |state: &mut crate::text_input::CaretState| {
                            // an app's strategy answers its own reads
                            lends.then(|| {
                                let version = binding.version();
                                binding.with(|value| {
                                    crate::text_input::clamp_state(value, state);
                                    crate::text_input::lend_text(&lent, value, version)
                                })
                            })
                        })
                    },
                    key: self.editing.as_ref().map(|_| Rc::new(move |stroke: &crate::action::Stroke, state: &mut crate::text_input::CaretState| {
                        let Some(strategy) = &key_strategy else { return false };
                        let mut value = key_binding.wrappedValue();
                        let original = value.clone();
                        let handled = strategy.key(stroke, &mut value, state);
                        if value != original { key_binding.set(value); }
                        handled
                    }) as crate::reconciler::FieldKeyFn),
                    policy: typing_strategy,
                    history,
                    command: Rc::new(move |command, state| {
                        // the field's own key never touches the text.
                        // An EMPTY answer says a handler took the
                        // stroke; no answer at all says the app named
                        // none, and the stroke walks on
                        if matches!(command, crate::text_input::EditCommand::Submit) {
                            if let Some(history) = &edit_history { history.separate(); }
                            submit.as_ref()?();
                            return Some(String::new());
                        }
                        // a ONE-line field cannot hold a break: a paste
                        // of several lines arrives flattened, the way
                        // every one-line field on every platform takes it
                        let command = match command {
                            crate::text_input::EditCommand::Insert(text)
                                if !multiline && text.contains('\n') =>
                            {
                                crate::text_input::EditCommand::Insert(
                                    text.replace('\n', " "),
                                )
                            }
                            command => command,
                        };
                        // a read lends the text once: no copy to compare
                        // against and no write — the runtime reads the
                        // focused field after every frame, and a note of a
                        // megabyte made each read three copies of it
                        if strategy.is_none() && matches!(command, crate::text_input::EditCommand::Read) {
                            let value = binding.wrappedValue();
                            crate::text_input::clamp_state(&value, state);
                            return Some(value);
                        }
                        match &strategy {
                            // an app's strategy may rewrite anything: its edit
                            // runs on a copy and is compared whole
                            Some(strategy) => {
                                let mut value = binding.wrappedValue();
                                let original = value.clone();
                                let output = strategy.edit(&mut value, state, command);
                                // the set dirties whoever READS — only when the
                                // text actually changed
                                if value != original {
                                    binding.set(value);
                                }
                                output
                            }
                            // the field's own edit, made where the text lives: a
                            // state's own binding edits in place, so a note of a
                            // megabyte is not copied to gain a letter, and an edit
                            // that changed nothing writes nothing. It touches the
                            // text only at the caret, the selection or the
                            // composition: a change that keeps the length can only
                            // have rewritten those bytes, so they are all that is
                            // kept to compare — never a copy of the note
                            None => {
                                let record = edit_history.as_ref().and_then(|history| history.begin(&command, state));
                                let mut command = Some(command);
                                let mut output = None;
                                let before = binding.version();
                                let mut touched = usize::MAX;
                                let changed = binding.modify(|value| {
                                    let Some(command) = command.take() else {
                                        return false;
                                    };
                                    crate::text_input::clamp_state(value, state);
                                    let before = value.len();
                                    let span = [state.selection(), state.marked]
                                        .into_iter()
                                        .flatten()
                                        .reduce(|(a, b), (s, e)| (a.min(s), b.max(e)));
                                    let kept = span.map(|(start, end)| value[start..end].to_owned());
                                    // the first byte this edit can touch: the span it
                                    // replaces, or the grapheme boundary first touched
                                    // by a deletion (a native caret may sit inside it)
                                    let edit_start = match &command {
                                        crate::text_input::EditCommand::Backspace if state.selection().is_none() => {
                                            crate::grapheme::previous(value, state.caret)
                                        }
                                        crate::text_input::EditCommand::Delete if state.selection().is_none() => {
                                            crate::grapheme::floor(value, state.caret)
                                        }
                                        _ => state.caret,
                                    };
                                    // Committing marked text may join it to the
                                    // preceding cluster: deletion can begin BEFORE
                                    // the marked range the IME originally supplied.
                                    touched = span.map_or(edit_start, |(start, _)| start.min(edit_start));
                                    output = crate::text_input::apply(value, state, command);
                                    value.len() != before
                                        || span.zip(kept).is_some_and(|((start, end), kept)| {
                                            value.get(start..end) != Some(kept.as_str())
                                        })
                                });
                                // the bytes before the first one touched are as the
                                // lent text has them — told only while the lent text
                                // is the one these edits started from
                                if changed
                                    && let Some(lent) = lent_for_edit.borrow_mut().as_mut()
                                    && (lent.kept_before.is_some()
                                        || (before.is_some() && lent.version == before))
                                {
                                    lent.kept_before = Some(
                                        lent.kept_before.map_or(touched, |kept| kept.min(touched)),
                                    );
                                }
                                if let Some(history) = &edit_history { history.finish(record, *state); }
                                output
                            }
                        }
                    }),
                    },
                );
                out.push_layout(LayoutNode::Field {
                    bare: self.bare,
                    inset: self.inset.clone(),
                    // a chain writes this, never the constructor
                    highlights: None,
                    path,
                    content: value,
                    placeholder: self.placeholder.clone(),
                    multiline: self.multiline,
                    // the read is recorded: a ring runs this body again.
                    // A beat that never rang summons nobody
                    auto_focus: match self
                        .summon
                        .map(|summon| (summon.beat.rung(), summon.select))
                    {
                        None | Some((0, _)) => crate::layout::AutoFocus::Off,
                        Some((rung, false)) => crate::layout::AutoFocus::Beat(rung),
                        Some((rung, true)) => crate::layout::AutoFocus::Selecting(rung),
                    },
                    secret: self.secret,
                    autocomplete: self.autocomplete,
                    // a chain writes this too (`.accessibility_label`)
                    label: None,
                });
            }
            // outside a pass (decorative use): the value becomes plain text
            None => out.push_layout(LayoutNode::Text {
                content: if value.is_empty() {
                    self.placeholder.clone().into()
                } else {
                    value.into()
                },
                highlights: None,
                truncation: None,
                hints: Default::default(),
                action: None,
            }),
        }
    }
}

/// What a seam can be measured in. The unit rides the BINDING's type,
/// so a seam and its floors can never disagree: `Binding<f64>` is
/// points, `Binding<Fraction>` is a share of the container.
///
/// The trait is closed in practice — the two implementations below are
/// the two units the framework knows.
pub trait SeamValue: Clone + 'static {
    /// Which arithmetic the layout runs.
    const UNIT: SeamUnit;
    /// The floor each lane gets when the app names none: a hundred
    /// points, or a tenth of the pair.
    const FLOOR: f64;
    /// The number, for the layout node and the printed tree.
    fn amount(&self) -> f64;
    /// The number, on its way back from a drag.
    fn of(amount: f64) -> Self;
}

impl SeamValue for f64 {
    const UNIT: SeamUnit = SeamUnit::Points;
    const FLOOR: f64 = 100.0;

    fn amount(&self) -> f64 {
        *self
    }

    fn of(amount: f64) -> f64 {
        amount
    }
}

impl SeamValue for Fraction {
    const UNIT: SeamUnit = SeamUnit::Fraction;
    const FLOOR: f64 = 0.1;

    fn amount(&self) -> f64 {
        self.0
    }

    fn of(amount: f64) -> Fraction {
        Fraction(amount)
    }
}

/// A two-lane split with the seam as APP state: the binding's value
/// renders in as lane A's extent, a drag on the divider writes back —
/// clamped between the lanes' floors. The framework owns the grip (a 6pt
/// band over the 1pt hairline) and the drag loop; the app owns where the
/// seam rests, so persisting or animating it is ordinary state.
///
/// A `Binding<f64>` puts the seam in POINTS: lane A is exactly that
/// wide and everything the window gains goes to lane B. A
/// [`Binding<Fraction>`] puts it in SHARES: both lanes keep their
/// slice through a resize, and the floors become shares too — which is
/// what a tree of panes needs, where a boundary is a proportion and
/// not a pixel.
///
/// [`Binding<Fraction>`]: Fraction
#[derive(Clone)]
pub struct Split<T: 'static, A, B> {
    at: Binding<T>,
    axis: Axis,
    min_a: f64,
    min_b: f64,
    trailing: bool,
    hide_a: bool,
    hide_b: bool,
    a: A,
    b: B,
}

/// `hsplit(at, leading, trailing)` — the two-lane split. Floors default
/// to a hundred points each (a tenth of the pair, for a fractional
/// seam); tune them with [`Split::min_sizes`]. The vertical twin is
/// [`vsplit`].
pub fn hsplit<T, A, B>(at: Binding<T>, a: A, b: B) -> Split<T, A, B>
where
    T: SeamValue,
    A: View<Arity = Single>,
    B: View<Arity = Single>,
{
    Split {
        at,
        axis: Axis::Horizontal,
        min_a: T::FLOOR,
        min_b: T::FLOOR,
        trailing: false,
        hide_a: false,
        hide_b: false,
        a,
        b,
    }
}

/// `vsplit(at, top, bottom)` — the same seam, stacked. `at` is the TOP
/// lane's height, and the grip drags up and down.
pub fn vsplit<T, A, B>(at: Binding<T>, a: A, b: B) -> Split<T, A, B>
where
    T: SeamValue,
    A: View<Arity = Single>,
    B: View<Arity = Single>,
{
    Split {
        at,
        axis: Axis::Vertical,
        min_a: T::FLOOR,
        min_b: T::FLOOR,
        trailing: false,
        hide_a: false,
        hide_b: false,
        a,
        b,
    }
}

impl<T, A, B> Split<T, A, B> {
    /// The lanes' floors, in the SEAM's own unit — points for a
    /// `f64` seam, shares for a `Fraction` one. The drag clamps
    /// against them, and so does every measure.
    pub fn min_sizes(mut self, min_a: f64, min_b: f64) -> Self {
        self.min_a = min_a;
        self.min_b = min_b;
        self
    }

    /// The seam names the TRAILING lane: that lane is exactly `at`, and
    /// everything the window gains goes to the LEADING one.
    ///
    /// A workbench needs this the moment it grows a dock on the right or
    /// along the bottom. A dock has to BE the trailing lane to sit on
    /// that side — and the trailing lane is otherwise the one that
    /// absorbs the window, so the dock swells with the screen while the
    /// surface the user came for stays the size it was born. This is the
    /// mirror, floors included: `min_sizes` keeps naming the lanes, and
    /// the drag writes back the lane the app is actually holding.
    pub fn seam_on_trailing(mut self) -> Self {
        self.trailing = true;
        self
    }

    /// The leading lane is not shown: the trailing one takes the whole
    /// extent and the seam goes with it — and BOTH lanes keep their place
    /// in the tree. A lane that comes back is the same lane, and the one
    /// that stayed never moved house: its state, its measures, its caret
    /// are where they were.
    ///
    /// A dock that opens and closes beside an editor is this. Written as
    /// an `if` — the split in one arm, the editor alone in the other — the
    /// editor was a different tree in each state (an arm joins the
    /// identity), and every toggle of the dock re-mounted it: fresh state,
    /// every measure made again, every line shaped again.
    pub fn hide_leading(mut self, hidden: bool) -> Self {
        self.hide_a = hidden;
        self
    }

    /// [`Self::hide_leading`], for the trailing lane.
    pub fn hide_trailing(mut self, hidden: bool) -> Self {
        self.hide_b = hidden;
        self
    }
}

impl<T, A, B> View for Split<T, A, B>
where
    T: SeamValue,
    A: View<Arity = Single>,
    B: View<Arity = Single>,
{
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        // the seam is read for the LAYOUT, not for this body: a drag
        // writes it on every pointer move, and a body that read it here
        // re-ran — with every body under it — before each frame
        let binding = self.at.clone();
        let eval: Rc<dyn Fn() -> f64> = Rc::new(move || binding.wrappedValue().amount());
        let seam = crate::bind::seam_at(eval);
        let at = seam.value();
        let mut nodes = NodeList::new();
        // the divider is an ORDINARY child (a themed 1pt strut): it
        // measures, paints and lowers like anything else on every target
        let strut = match self.axis {
            Axis::Horizontal => crate::ext::ViewExt::frame_width(spacer(), 1.0),
            Axis::Vertical => crate::ext::ViewExt::frame_height(spacer(), 1.0),
        };
        let divider = crate::ext::ViewExt::background_color(strut, crate::theme::divider());
        // a hidden lane renders as nothing IN ITS PLACE: the tuple's
        // positions are the identity, so the lane that shows keeps its path
        let hidden = self.hide_a || self.hide_b;
        let a = (!self.hide_a).then(|| self.a.clone());
        let b = (!self.hide_b).then(|| self.b.clone());
        let divider = (!hidden).then_some(divider);
        (a, divider, b).render_into(ctx, &mut nodes);
        let (prints, layouts) = nodes.into_parts();
        out.push(RenderNode::branch(
            if crate::view::print_enabled() {
                // the printed tree says which unit the seam speaks, so
                // a snapshot can never read a share as a number of points
                let seam = match T::UNIT {
                    SeamUnit::Points => format!("at: {at}"),
                    SeamUnit::Fraction => format!("share: {at}"),
                };
                let lanes = match (self.hide_a, self.hide_b) {
                    (false, false) => "",
                    (true, false) => ", leading hidden",
                    (false, true) => ", trailing hidden",
                    (true, true) => ", both hidden",
                };
                match self.axis {
                    Axis::Horizontal => format!("HSplitView({seam}{lanes})"),
                    Axis::Vertical => format!("VSplitView({seam}{lanes})"),
                }
            } else {
                String::new()
            },
            prints,
        ));
        if hidden {
            // the lane that shows stands where the split stood, as it is;
            // no seam is drawn and none is dragged
            let mut layouts = layouts.into_iter();
            match (layouts.next(), layouts.next()) {
                (Some(lane), None) => out.push_layout(lane),
                // both hidden, or a lane of more than one node: a stack of
                // whatever there is keeps the arity the parent was promised
                (first, second) => out.push_layout(LayoutNode::Stack {
                    axis: self.axis,
                    spacing: 0.0,
                    align: CrossAlign::Start,
                    children: first.into_iter().chain(second).collect(),
                    hints: Default::default(),
                    action: None,
                }),
            }
            return;
        }
        match motor::identity::cursor_scope() {
            Some(path) => {
                let binding = self.at.clone();
                crate::reconciler::attribute_split(
                    path.clone(),
                    Rc::new(move |new_at| {
                        // the clamp can pin the seam: a repeated value
                        // must not dirty the world
                        if binding.wrappedValue().amount() != new_at {
                            binding.set(T::of(new_at));
                        }
                    }),
                );
                out.push_layout(LayoutNode::Split {
                    path,
                    axis: self.axis,
                    unit: T::UNIT,
                    at: seam,
                    min_a: self.min_a,
                    min_b: self.min_b,
                    trailing: self.trailing,
                    children: layouts,
                });
            }
            // outside a pass (decorative use): the lanes become a stack
            None => out.push_layout(LayoutNode::Stack {
                axis: self.axis,
                spacing: 0.0,
                align: CrossAlign::Start,
                children: layouts,
                hints: Default::default(),
                action: None,
            }),
        }
    }
}

#[track_caller]
pub fn text_field(placeholder: impl Into<String>, text: Binding<String>) -> TextField {
    TextField {
        site: crate::provenance::here(),
        placeholder: Arc::from(placeholder.into()),
        text,
        multiline: false,
        submit: None,
        submit_on_enter: false,
        yields_on_submit: false,
        bare: false,
        inset: None,
        secret: false,
        editing: None,
        nav_intercept: None,
        paste_image: None,
        focus: None,
        keyboard: crate::text_input::KeyboardType::Text,
        summon: None,
        autocomplete: None,
    }
}

/// `TextEditor("Placeholder", text: $binding)` — the same field, of
/// MANY lines. It takes the height the parent gives it (`.frame_height`
/// then sizes the BOX), wraps by word inside that width so a long line
/// never widens the column, and scrolls down when the text outgrows the
/// box — the height never chases the content.
///
/// Enter inserts a break here, and only here: a one-line field lets the
/// stroke through to the app's bindings, so a chord like `⌘↵` keeps
/// meaning what the app says it means. `.on_submit` takes that chord
/// for the box itself, and only where the app asked for it.
#[track_caller]
pub fn text_editor(placeholder: impl Into<String>, text: Binding<String>) -> TextField {
    TextField {
        site: crate::provenance::here(),
        placeholder: Arc::from(placeholder.into()),
        text,
        multiline: true,
        submit: None,
        submit_on_enter: false,
        yields_on_submit: false,
        bare: false,
        inset: None,
        secret: false,
        editing: None,
        nav_intercept: None,
        paste_image: None,
        focus: None,
        keyboard: crate::text_input::KeyboardType::Text,
        summon: None,
        autocomplete: None,
    }
}

/// `Spacer()`
#[derive(Clone, Copy)]
pub struct Spacer {
    site: crate::provenance::Site,
}

impl Default for Spacer {
    fn default() -> Self {
        Self {
            site: crate::provenance::Site::Named("spacer"),
        }
    }
}

impl View for Spacer {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::Spacer,
            None,
        );
    }
}

impl Spacer {
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, _ctx: &Context, out: &mut NodeList) {
        out.push(RenderNode::leaf(crate::view::print_label("Spacer")));
        out.push_layout(LayoutNode::Spacer);
    }
}

#[track_caller]
pub fn spacer() -> Spacer {
    Spacer {
        site: crate::provenance::here(),
    }
}

/// `Rectangle()`
#[derive(Clone, Copy)]
pub struct Rectangle {
    site: crate::provenance::Site,
}

impl Default for Rectangle {
    fn default() -> Self {
        Self {
            site: crate::provenance::Site::Named("rectangle"),
        }
    }
}

impl View for Rectangle {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::Rectangle,
            None,
        );
    }
}

impl Rectangle {
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, _ctx: &Context, out: &mut NodeList) {
        out.push(RenderNode::leaf(crate::view::print_label("Rectangle")));
        out.push_layout(LayoutNode::Rectangle);
    }
}

#[track_caller]
pub fn rectangle() -> Rectangle {
    Rectangle {
        site: crate::provenance::here(),
    }
}

/// An ellipse that fills its proposed width and height independently.
/// Its ink inherits `.foreground_color(…)`; without one it uses `Color::FILL`.
#[derive(Clone, Copy)]
pub struct Ellipse {
    site: crate::provenance::Site,
}

impl Default for Ellipse {
    fn default() -> Self {
        Self {
            site: crate::provenance::Site::Named("ellipse"),
        }
    }
}

impl View for Ellipse {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        out.push(RenderNode::leaf(crate::view::print_label("Ellipse")));
        out.push_layout(LayoutNode::Ellipse);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::Ellipse,
            None,
        );
    }
}

/// A filled ellipse; a square frame produces a circle.
#[track_caller]
pub fn ellipse() -> Ellipse {
    Ellipse {
        site: crate::provenance::here(),
    }
}

/// `EmptyView` — renders nothing.
#[derive(Clone, Copy, Default)]
pub struct EmptyView;

impl View for EmptyView {
    type Arity = Single;

    fn render_into(&self, _ctx: &Context, out: &mut NodeList) {
        out.push(RenderNode::leaf(""));
    }
}

pub fn empty() -> EmptyView {
    EmptyView
}

/// `Image(uiImage: …)` — holds the formatted description, like the engine.
/// The layout node carries NO source: it measures the classic rigid
/// 40×40 and paints the outline box (print parity holds byte for byte).
#[derive(Clone)]
pub struct ImageUiImage(pub String);

impl View for ImageUiImage {
    type Arity = Single;

    fn render_into(&self, _ctx: &Context, out: &mut NodeList) {
        out.push(RenderNode::leaf(crate::view::print_line(|| {
            format!("Image ({})", self.0)
        })));
        out.push_layout(LayoutNode::Image {
            source: None,
            resizable: false,
            fit: None,
        });
    }
}

pub fn image_ui<T: Debug>(image: T) -> ImageUiImage {
    ImageUiImage(format!("{image:?}"))
}

/// An image with real pixels. The platform decodes and resamples; the
/// layout owns geometry. Draws at the intrinsic size (1 pixel = 1
/// point) until `.resizable()` lets it negotiate — then
/// `.aspect_ratio(ContentMode::Fit)` contains and `Fill` covers with a
/// built-in clip. A feed (`&ImageFeed`) is an image too: the GPU scales
/// its newest frame into the box.
///
/// ```ignore
/// image(ImageSource::from_bytes(LOGO)).resizable().aspect_ratio(ContentMode::Fit)
/// image(file_icon(path)).resizable().frame(16.0, 16.0)
/// image(&camera).resizable().aspect_ratio(ContentMode::Fill)
/// ```
#[derive(Clone)]
pub struct Image {
    /// What the image shows.
    pub source: crate::image_engine::ImageSource,
    site: crate::provenance::Site,
}

impl View for Image {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::Image,
            None,
        );
    }
}

impl Image {
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, _ctx: &Context, out: &mut NodeList) {
        out.push(RenderNode::leaf(crate::view::print_line(|| {
            format!("Image ({:?})", self.source)
        })));
        out.push_layout(LayoutNode::Image {
            source: Some(self.source.clone()),
            resizable: false,
            fit: None,
        });
    }
}

#[track_caller]
pub fn image(source: impl Into<crate::image_engine::ImageSource>) -> Image {
    Image {
        source: source.into(),
        site: crate::provenance::here(),
    }
}

/// A vector glyph. Sizes with the INHERITED font, the way a character
/// would, and takes the inherited ink — `.foreground_color` and the
/// hover/press inks reach it with no icon-specific API. For an exact
/// box, the file-icon idiom: `.resizable().frame(w, h)`.
///
/// ```ignore
/// icon(symbol::CHEVRON_RIGHT)
/// icon(symbol::SEARCH).font(Font::Title)
/// icon(symbol::FOLDER).resizable().frame(24.0, 24.0)
/// ```
#[derive(Clone)]
pub struct Icon {
    symbol: crate::icon::Symbol,
    forced: bool,
    turn: crate::angle::Angle,
    site: crate::provenance::Site,
}

impl Icon {
    /// One ink over the whole drawing — the palette the glyph carries
    /// is spent, and the inherited ink covers every stroke.
    ///
    /// A drawing may name its own colours (a language mark that is the
    /// same orange in any theme), and on a shelf of file types that is
    /// the point. A monochrome BAR is the other reading: there the ink
    /// is the state — dim while the panel sleeps, accent while it is
    /// open — and a slot that borrows a file-type glyph so the set
    /// grows without new art needs the drawing to answer the ink like
    /// every other slot on the bar.
    ///
    /// A glyph that declares no tint of its own paints the same either
    /// way: this can only take away.
    pub fn monochrome(mut self) -> Self {
        self.forced = true;
        self
    }

    /// The glyph turned about its centre — CSS's `rotate()`, clockwise.
    ///
    /// ```ignore
    /// // the disclosure of a row: right while closed, down while open
    /// icon(symbol::CHEVRON_RIGHT).rotation(Angle::degrees(if open { 90.0 } else { 0.0 }))
    /// ```
    ///
    /// The house turns the DRAWING before it rasterizes it, so a turned
    /// glyph is as sharp as an upright one, at any angle. The box does
    /// not turn: a glyph's square is the same square at every angle, so
    /// a chevron that opens moves nothing around it. For a loader, read
    /// the phase of a `.looping(…)` box and paint through
    /// [`Painter::icon_turned`](crate::custom::Painter::icon_turned).
    pub fn rotation(mut self, angle: crate::angle::Angle) -> Self {
        self.turn = angle;
        self
    }
}

impl View for Icon {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::Icon,
            None,
        );
    }
}

impl Icon {
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, _ctx: &Context, out: &mut NodeList) {
        out.push(RenderNode::leaf(crate::view::print_line(|| {
            if self.turn.is_zero() {
                format!("Icon ({})", self.symbol.name)
            } else {
                format!(
                    "Icon ({}, rotation: {}°)",
                    self.symbol.name,
                    self.turn.as_degrees()
                )
            }
        })));
        out.push_layout(LayoutNode::Icon {
            symbol: self.symbol,
            resizable: false,
            forced: self.forced,
            turn: if self.turn.is_zero() {
                0.0
            } else {
                self.turn.as_radians() as f32
            },
        });
    }
}

use crate::ext::ViewExt as _;

/// One column of a [`table`]: its header, its width and the edge its
/// content reads from.
#[derive(Clone)]
pub struct TableColumn {
    pub title: Arc<str>,
    /// Points, or `None` for the lane that takes the slack.
    pub width: Option<f64>,
    /// Which edge the cell reads from — leading for a name, trailing
    /// for a number, whose decimal point is the reason the column is a
    /// column.
    pub align: Alignment,
}

impl TableColumn {
    /// The edge this column's cells read from. A number column says
    /// `Trailing`, and every value in it ends on the same x.
    #[must_use]
    pub fn aligned(mut self, align: Alignment) -> Self {
        self.align = align;
        self
    }
}

/// A table column of an exact width, reading from the leading edge.
pub fn column(title: impl Into<Arc<str>>, width: f64) -> TableColumn {
    TableColumn {
        title: title.into(),
        width: Some(width),
        align: Alignment::Leading,
    }
}

/// The column that takes the SLACK — what is left of the pane after the
/// fixed ones. A table that has one does not scroll sideways: the slack
/// is exactly what a travelling axis does not have.
pub fn column_flex(title: impl Into<Arc<str>>) -> TableColumn {
    TableColumn {
        title: title.into(),
        width: None,
        align: Alignment::Leading,
    }
}

/// The row band of a [`table`] — one shared height keeps the virtual
/// window honest and the sheet scannable. `.row_height(…)` moves it.
const TABLE_ROW_H: f64 = 26.0;
const TABLE_CELL_PAD: f64 = 8.0;

/// A table: columns across, virtual rows down, and the ROW as the unit
/// — `cell(row, column)` fills a lane, and `.row(…)` dresses the band
/// the lanes sit in.
///
/// The header stays put vertically and slides with its columns
/// horizontally, because it lives inside the sideways region and
/// outside the vertical one. Rows come by INDEX: ten thousand exist, a
/// screenful materializes.
///
/// ```ignore
/// table(
///     vec![column("Name", 220.0), column("Size", 80.0).aligned(Alignment::Trailing)],
///     files.len(),
///     |row| files[row].id.clone(),
///     move |row, col| text(files[row].field(col)),
/// )
/// .row_height(32.0)
/// .row(move |row, band| {
///     band.background_color(if selected(row) { theme::selection() } else { Color::CLEAR })
///         .background_hovered(theme::hover())
///         .on_click(move || open(row))
/// })
/// ```
///
/// The band the wrapper receives is the WHOLE row — as wide as the
/// table and exactly `row_height` tall — so an ink painted on it is one
/// unbroken band. Painting per cell is what stripes it: every lane is
/// framed and padded on its own, and the padding is a gap the ink never
/// covers.
///
/// What v1 leaves out, on purpose: the COLUMNS all materialize (the
/// rows are the axis that reaches ten thousand; a sheet of very many
/// columns can wait), and sorting is the app's — reorder your rows,
/// the table draws what it is given.
pub fn table<I, F, R>(columns: Vec<TableColumn>, count: usize, id: I, cell: F) -> Table<I, F>
where
    I: Fn(usize) -> String + Clone + 'static,
    F: Fn(usize, usize) -> R + Clone + 'static,
    R: View<Arity = Single>,
{
    Table {
        columns: Rc::new(columns),
        count,
        id,
        cell,
        row_h: TABLE_ROW_H,
        header_h: TABLE_ROW_H,
        edge: 0.0,
        divider: None,
        row: None,
        header: None,
    }
}

/// The band of one row, or the header strip, as the app receives it:
/// the whole width of the table, the exact height of the row.
type Band = Rc<dyn Fn(usize, Erased) -> Erased>;
type Strip = Rc<dyn Fn(Erased) -> Erased>;

/// The table built by [`table`].
#[derive(Clone)]
pub struct Table<I, F> {
    columns: Rc<Vec<TableColumn>>,
    count: usize,
    id: I,
    cell: F,
    row_h: f64,
    header_h: f64,
    edge: f64,
    divider: Option<Color>,
    row: Option<Band>,
    header: Option<Strip>,
}

impl<I, F> Table<I, F> {
    /// The band every row occupies, hairline included. One number for
    /// the whole table: the virtual window counts rows by it, and a row
    /// that measured something else would walk the viewport off by its
    /// own difference, once per row.
    #[must_use]
    pub fn row_height(mut self, height: f64) -> Self {
        self.row_h = height;
        self
    }

    /// The header strip, which is not the row band said again — a
    /// table of 32pt rows under a 28pt strip is an ordinary table.
    /// Without this it follows the rows.
    #[must_use]
    pub fn header_height(mut self, height: f64) -> Self {
        self.header_h = height;
        self
    }

    /// The inset between the table's own edges and its first and last
    /// lane. It rides INSIDE the band, so the ink an app paints still
    /// reaches both edges of the table.
    #[must_use]
    pub fn edge_inset(mut self, inset: f64) -> Self {
        self.edge = inset;
        self
    }

    /// The rule under every row, drawn INSIDE the band: a row stays
    /// exactly `row_height` tall, so fifty rows below it do not each
    /// drift a point.
    #[must_use]
    pub fn row_divider(mut self, color: Color) -> Self {
        self.divider = Some(color);
        self
    }

    /// Dress the band of row `index`: the selection ink, the hover
    /// wash, an accent bar over its leading edge, and ONE click for the
    /// whole row.
    ///
    /// This is what a table has that a list of cells does not. The band
    /// arrives whole — full width, exact height — so a background is a
    /// band and not a row of stripes, and a click is one closure and
    /// not one per column.
    #[must_use]
    pub fn row<V>(mut self, wrap: impl Fn(usize, Erased) -> V + 'static) -> Self
    where
        V: View<Arity = Single>,
    {
        self.row = Some(Rc::new(move |index, band| erased(wrap(index, band))));
        self
    }

    /// Dress the header strip — its own ink and size, its background,
    /// the rule under it. The strip arrives as the bare lanes, so a
    /// `.font_size(10).bold().foreground_color(…)` on it reaches every
    /// header cell by inheritance and none of the rows.
    ///
    /// Without it the strip wears the theme's panel and border, which
    /// is what a table drawn by nobody in particular should look like.
    #[must_use]
    pub fn header<V>(mut self, wrap: impl Fn(Erased) -> V + 'static) -> Self
    where
        V: View<Arity = Single>,
    {
        self.header = Some(Rc::new(move |strip| erased(wrap(strip))));
        self
    }
}

impl<I, F, R> Table<I, F>
where
    I: Fn(usize) -> String + Clone + 'static,
    F: Fn(usize, usize) -> R + Clone + 'static,
    R: View<Arity = Single>,
{
    /// A lane: the exact box of its column, the content on the edge the
    /// column reads from, clipped to what it was given. A value too wide
    /// for its lane ends where the lane does; it never pushes the next
    /// one along.
    fn lane<C: View<Arity = Single>>(
        column: &TableColumn,
        height: f64,
        content: C,
    ) -> impl View<Arity = Single> + use<C, I, F, R> {
        let content = content
            .padding_edge(motor::views::Edge::Leading, TABLE_CELL_PAD)
            .padding_edge(motor::views::Edge::Trailing, TABLE_CELL_PAD);
        match column.width {
            Some(width) => {
                Either::First(content.frame_aligned(width, height, column.align).clipped())
            }
            // the lane that takes the slack: ∞ is FILL what was proposed,
            // and a table that has one never travels sideways
            None => Either::Second(
                content
                    .frame_max(f64::INFINITY, height, column.align)
                    .frame_height(height)
                    .clipped(),
            ),
        }
    }

    /// The lanes of one row, dressed as a band: full width, exact
    /// height, the rule inside it.
    fn band<C: View<Arity = Single>>(
        &self,
        cells: C,
    ) -> impl View<Arity = Single> + use<C, I, F, R> {
        let body_h = self.row_h - self.divider.map_or(0.0, |_| 1.0);
        let body = cells
            .padding_edge(motor::views::Edge::Leading, self.edge)
            .padding_edge(motor::views::Edge::Trailing, self.edge)
            // fill the width, pin the height: the ceiling gives back
            // what a short row does not use, and the band must not
            .frame_max(f64::INFINITY, body_h, Alignment::Leading)
            .frame_height(body_h);
        let divider = self.divider.map(|color| {
            spacer()
                .frame_max(f64::INFINITY, 1.0, Alignment::Center)
                .background_color(color)
        });
        crate::vstack!(body, divider)
            .spacing(0.0)
            .frame_height(self.row_h)
    }

    fn compose(&self) -> impl View<Arity = Single> + use<I, F, R> {
        let theme = crate::theme::current();
        let columns = Rc::clone(&self.columns);
        let header_h = self.header_h;
        let strip = for_each(
            (*self.columns).clone(),
            |column: &TableColumn| column.title.to_string(),
            move |column: &TableColumn| Self::lane(column, header_h, text(column.title.clone())),
        )
        .horizontal()
        .spacing(0.0)
        .padding_edge(motor::views::Edge::Leading, self.edge)
        .padding_edge(motor::views::Edge::Trailing, self.edge)
        .frame_max(f64::INFINITY, header_h, Alignment::Leading)
        .frame_height(header_h);
        let header = match &self.header {
            Some(wrap) => Either::First(wrap(erased(strip))),
            None => Either::Second(
                strip
                    .bold()
                    .background_color(theme.panel)
                    .border(theme.border, 1.0),
            ),
        };

        let body = {
            let cell = self.cell.clone();
            let columns = Rc::clone(&columns);
            // the shape rides into every row of the window: the widths,
            // the heights and the two wrappers, all behind an Rc
            let table = self.clone();
            virtual_list(self.count, self.id.clone(), move |row| {
                let cell = cell.clone();
                let columns = Rc::clone(&columns);
                let height = table.row_h;
                let cells = for_each(
                    (0..columns.len()).collect::<Vec<_>>(),
                    |col| col.to_string(),
                    move |col| Self::lane(&columns[*col], height, cell(row, *col)),
                )
                .horizontal()
                .spacing(0.0);
                let band = table.band(cells);
                match &table.row {
                    Some(wrap) => Either::First(wrap(row, erased(band))),
                    None => Either::Second(band),
                }
            })
            .row_height(self.row_h)
        };

        let sheet = crate::vstack!(header, body).spacing(0.0);
        if self.columns.iter().all(|column| column.width.is_some()) {
            // every lane is a number: the row can be wider than the
            // pane, and the wheel travels through it
            Either::First(scroll(sheet).horizontal())
        } else {
            // a lane takes the slack, so there is no slack to travel
            // through — the table spans its pane and stays there
            Either::Second(sheet)
        }
    }
}

impl<I, F, R> View for Table<I, F>
where
    I: Fn(usize) -> String + Clone + 'static,
    F: Fn(usize, usize) -> R + Clone + 'static,
    R: View<Arity = Single>,
{
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        self.compose().render_into(ctx, out);
    }
}

/// A scroll region of one's own — a vertical viewport by default. The
/// lists already scroll themselves; this is for everything else that
/// overflows: `.horizontal()` goes sideways (an editor without wrap, a
/// terminal line), `.both_axes()` travels freely (a spreadsheet).
/// On the other axis, the child's flexibility reaches the enclosing stack:
/// a horizontal region around a vertical list fills the available height,
/// while one around a single fixed-height line keeps that line's height.
#[derive(Clone)]
pub struct ScrollView<C> {
    content: C,
    axes: crate::layout::ScrollAxes,
    hug: bool,
    fill: bool,
    indicators: crate::layout::ScrollIndicators,
    offset: Option<Binding<crate::layout::Point>>,
    site: crate::provenance::Site,
}

impl<C> ScrollView<C> {
    /// Sideways only.
    pub fn horizontal(mut self) -> Self {
        self.axes = crate::layout::ScrollAxes::Horizontal;
        self
    }

    /// Both ways.
    pub fn both_axes(mut self) -> Self {
        self.axes = crate::layout::ScrollAxes::Both;
        self
    }

    /// The content is at least as big as the REGION on the axes it travels,
    /// however little of it there is.
    ///
    /// A travelling axis is proposed nothing — that is what lets the content
    /// answer its own extent and hand the region the thumb, the wheel and the
    /// travel. The cost is glass that belongs to nobody: a document shorter
    /// than the panel ends, and the space below its last line is not the
    /// document's, so a press there reaches no one. Every editor puts the
    /// caret at the end of the file for that press, and the same is true
    /// sideways of the widest line.
    ///
    /// The content still SCROLLS on what it actually holds — this grows the
    /// lane it is placed in, not what it answered, exactly as a split's lane
    /// is not its child's answer.
    ///
    /// The content is PLACED in that lane, so a frame around it holds
    /// its child by its own alignment — `.leading` centres a short page
    /// vertically, as SwiftUI's `.frame(minHeight:)` does. A page that
    /// reads from the top says so: `.frame_max(∞, ∞, Alignment::TopLeading)`.
    pub fn fill_viewport(mut self) -> Self {
        self.fill = true;
        self
    }

    /// When the region shows its thumb ([`ScrollIndicators`]).
    ///
    /// `Visible` is every region's default. `Hidden` is the overlay
    /// scrollbar — a thumb that appears while the wheel or a finger moves
    /// the region, or while it is held, and is gone at rest. `Never`
    /// takes it away, for a strip that scrolls only when the window is too
    /// narrow for it. Travel is the same in all three.
    ///
    /// ```ignore
    /// scroll(product_rail()).horizontal().scroll_indicators(ScrollIndicators::Never)
    /// ```
    ///
    /// [`ScrollIndicators`]: crate::layout::ScrollIndicators
    pub fn scroll_indicators(mut self, indicators: crate::layout::ScrollIndicators) -> Self {
        self.indicators = indicators;
        self
    }

    /// The region's offset, in the app's own hands.
    ///
    /// `.reveal`/`.scroll_target` answer *"bring this into view by the
    /// shortest distance"*, which is the right contract for a caret
    /// following the keyboard and the only one there was. It cannot say
    /// *"put this line in the MIDDLE"*, and two ordinary things need
    /// exactly that: the anchors that name a POSITION for the cursor's
    /// line in the window, and a page that moves the cursor N lines and
    /// rolls the same distance, so the line ends at the height it
    /// started at.
    ///
    /// The wheel stays sovereign. It writes the region as it always
    /// did, and the binding is told where it landed — so the app reads
    /// a true offset without listening for anything. When the app
    /// WRITES, the region goes there on the next layout, clamped to the
    /// travel it has; a value past the end comes back to the binding
    /// already clamped, so the app's state and the region never
    /// disagree.
    ///
    /// ```ignore
    /// scroll(lines).offset(self.at.binding())
    /// // put the caret's line in the middle of the window
    /// self.at.set(Point { x: 0.0, y: caret_top - viewport / 2.0 })
    /// ```
    ///
    /// The cost is that every turn of the wheel writes app state, which
    /// re-runs the body that reads it — a region only pays it by asking
    /// for this.
    pub fn offset(mut self, offset: Binding<crate::layout::Point>) -> Self {
        self.offset = Some(offset);
        self
    }

    /// Take at most what the content needs.
    ///
    /// A region normally answers what it was OFFERED on its scrolling axis —
    /// that is what lets one fill a panel, and it is the right default. A
    /// surface that must be as tall as its document *up to a cap* wants the
    /// other rule: without this, wrapping the region in a `.frame_max(…)`
    /// gives a box that is always exactly the cap, with three lines of text
    /// in it and a lot of air.
    ///
    /// The region still travels, still gets its bar, and still keeps whatever
    /// it does not use — the stack's waterfall re-splits the surplus.
    pub fn hugging(mut self) -> Self {
        self.hug = true;
        self
    }
}

impl<C: View> View for ScrollView<C> {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::Scroll,
            None,
        );
    }
}

impl<C: View> ScrollView<C> {
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, ctx: &Context, out: &mut NodeList) {
        let mut inner = NodeList::new();
        self.content.render_into(ctx, &mut inner);
        let (prints, layouts) = inner.into_parts();
        out.push(RenderNode::branch(
            if crate::view::print_enabled() {
                "ScrollView".to_string()
            } else {
                String::new()
            },
            prints,
        ));
        let path = motor::identity::cursor_scope();
        // the binding's value rides the node the way a seam's `at`
        // does, and the writer that sends a move back is retained
        // beside it — the region is placed long after the body ran
        let commanded = self.offset.as_ref().map(|offset| offset.wrappedValue());
        if let (Some(path), Some(offset)) = (path.clone(), self.offset.clone()) {
            crate::reconciler::attribute_scroll(
                path,
                Rc::new(move |landed| {
                    // a clamp can pin the region: a repeated value must
                    // not dirty the world
                    if offset.wrappedValue() != landed {
                        offset.set(landed);
                    }
                }),
            );
        }
        let region = LayoutNode::Scroll {
            path,
            target: None,
            axes: self.axes,
            commanded,
            fill: self.fill,
            indicators: self.indicators,
            child: Box::new(wrap_layout(layouts)),
        };
        out.push_layout(if self.hug {
            LayoutNode::Hug {
                axis: if self.axes.vertical() {
                    Axis::Vertical
                } else {
                    Axis::Horizontal
                },
                child: Box::new(region),
            }
        } else {
            region
        });
    }
}

#[track_caller]
pub fn scroll<C: View>(content: C) -> ScrollView<C> {
    ScrollView {
        content,
        axes: crate::layout::ScrollAxes::Vertical,
        hug: false,
        fill: false,
        indicators: crate::layout::ScrollIndicators::Visible,
        offset: None,
        site: crate::provenance::here(),
    }
}

/// What a drag carries: the typed value, erased for the wire between
/// source and target, and the label the cursor wears on the way.
#[derive(Clone)]
pub struct DragPayload {
    pub value: Rc<dyn std::any::Any>,
    pub label: Arc<str>,
}

impl std::fmt::Debug for DragPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DragPayload({})", self.label)
    }
}

/// A typed drag: the value any `.on_drop(|v: &T| …)` of the same type
/// accepts, and the label that follows the pointer.
pub fn drag<T: 'static>(value: T, label: impl Into<Arc<str>>) -> DragPayload {
    DragPayload {
        value: Rc::new(value),
        label: label.into(),
    }
}

/// One entry of a context menu: a labelled action, or the quiet line
/// between groups.
#[derive(Clone)]
pub enum MenuItem {
    Action {
        label: std::sync::Arc<str>,
        action: std::rc::Rc<dyn Fn()>,
    },
    Divider,
}

impl std::fmt::Debug for MenuItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MenuItem::Action { label, .. } => write!(f, "MenuItem({label})"),
            MenuItem::Divider => f.write_str("MenuItem(—)"),
        }
    }
}

/// A labelled menu entry. The action runs when the row is picked —
/// the menu closes first, so state written here lays out clean.
pub fn menu_item(label: impl Into<std::sync::Arc<str>>, action: impl Fn() + 'static) -> MenuItem {
    MenuItem::Action {
        label: label.into(),
        action: std::rc::Rc::new(action),
    }
}

/// The line between groups.
pub fn menu_divider() -> MenuItem {
    MenuItem::Divider
}

#[track_caller]
pub fn icon(symbol: crate::icon::Symbol) -> Icon {
    Icon {
        symbol,
        forced: false,
        turn: crate::angle::Angle::ZERO,
        site: crate::provenance::here(),
    }
}

// MARK: - Containers

pub use motor::views::Alignment;

/// Cross-axis alignment of a `VStack` — only what makes sense
/// for columns. (`vstack` with `.bottom` is not a representable state.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HorizontalAlignment {
    Leading,
    Center,
    Trailing,
}

impl HorizontalAlignment {
    fn print(&self) -> &'static str {
        match self {
            HorizontalAlignment::Leading => ".leading",
            HorizontalAlignment::Center => ".center",
            HorizontalAlignment::Trailing => ".trailing",
        }
    }

    fn cross(&self) -> CrossAlign {
        match self {
            HorizontalAlignment::Leading => CrossAlign::Start,
            HorizontalAlignment::Center => CrossAlign::Center,
            HorizontalAlignment::Trailing => CrossAlign::End,
        }
    }
}

/// Cross-axis alignment of an `HStack`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerticalAlignment {
    Top,
    Center,
    Bottom,
    /// Text sits on a shared first baseline; a box with no text below
    /// aligns by its bottom edge.
    Baseline,
}

impl VerticalAlignment {
    fn print(&self) -> &'static str {
        match self {
            VerticalAlignment::Top => ".top",
            VerticalAlignment::Center => ".center",
            VerticalAlignment::Bottom => ".bottom",
            VerticalAlignment::Baseline => ".firstTextBaseline",
        }
    }

    fn cross(&self) -> CrossAlign {
        match self {
            VerticalAlignment::Top => CrossAlign::Start,
            VerticalAlignment::Center => CrossAlign::Center,
            VerticalAlignment::Bottom => CrossAlign::End,
            VerticalAlignment::Baseline => CrossAlign::Baseline,
        }
    }
}

fn stack_line(kind: &str, alignment: &str, spacing: Option<f64>) -> String {
    match spacing {
        Some(spacing) => format!("{kind} (alignment: {alignment}, spacing: {spacing})"),
        None => format!("{kind} (alignment: {alignment})"),
    }
}

/// The HORIZONTAL edge of an `Alignment`, in layout terms: `.leading`,
/// `.topLeading` and `.bottomLeading` all hug the leading side.
pub(crate) fn cross_align(alignment: Alignment) -> CrossAlign {
    match alignment {
        Alignment::Leading | Alignment::TopLeading | Alignment::BottomLeading => CrossAlign::Start,
        Alignment::Center | Alignment::Top | Alignment::Bottom => CrossAlign::Center,
        Alignment::Trailing | Alignment::TopTrailing | Alignment::BottomTrailing => CrossAlign::End,
    }
}

/// The VERTICAL edge of an `Alignment`, in layout terms. The middle row
/// (`.leading`, `.center`, `.trailing`) centres, as in SwiftUI — which
/// is what every alignment meant before it had a vertical edge to name.
pub(crate) fn vertical_align(alignment: Alignment) -> CrossAlign {
    match alignment {
        Alignment::TopLeading | Alignment::Top | Alignment::TopTrailing => CrossAlign::Start,
        Alignment::Leading | Alignment::Center | Alignment::Trailing => CrossAlign::Center,
        Alignment::BottomLeading | Alignment::Bottom | Alignment::BottomTrailing => CrossAlign::End,
    }
}

struct StackPresentation<'a> {
    kind: &'a str,
    alignment: &'a str,
    spacing: Option<f64>,
    axis: Option<Axis>,
    align: CrossAlign,
    /// The vertical edge of a ZStack; a row or column has none to name.
    vertical: CrossAlign,
}

fn render_stack<C: View>(
    children: &C,
    ctx: &Context,
    out: &mut NodeList,
    presentation: StackPresentation<'_>,
) {
    let StackPresentation {
        kind,
        alignment,
        spacing,
        axis,
        align,
        vertical,
    } = presentation;
    let mut nodes = NodeList::new();
    children.render_into(ctx, &mut nodes);
    let (prints, layouts) = nodes.into_parts();
    out.push(RenderNode::branch(
        if crate::view::print_enabled() {
            stack_line(kind, alignment, spacing)
        } else {
            String::new()
        },
        prints,
    ));
    out.push_layout(match axis {
        Some(axis) => LayoutNode::Stack {
            axis,
            spacing: spacing.unwrap_or(0.0),
            align,
            children: layouts,
            hints: Default::default(),
            action: None,
        },
        // ZStack: all children in the same frame
        None => LayoutNode::Layered {
            align,
            vertical,
            modal: false,
            children: layouts,
        },
    });
}

/// `VStack { … }` — children first; alignment and spacing in methods,
/// with Swift's defaults (center, automatic spacing).
#[derive(Clone)]
pub struct VStack<C> {
    alignment: HorizontalAlignment,
    spacing: Option<f64>,
    children: C,
    site: crate::provenance::Site,
}

impl<C: View> View for VStack<C> {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::VStack,
            None,
        );
    }
}

impl<C: View> VStack<C> {
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, ctx: &Context, out: &mut NodeList) {
        render_stack(
            &self.children,
            ctx,
            out,
            StackPresentation {
                kind: "VStack",
                alignment: self.alignment.print(),
                spacing: self.spacing,
                axis: Some(Axis::Vertical),
                align: self.alignment.cross(),
                vertical: CrossAlign::Center,
            },
        );
    }
}

impl<C> VStack<C> {
    /// `VStack(alignment: .leading)`
    pub fn alignment(mut self, alignment: HorizontalAlignment) -> Self {
        self.alignment = alignment;
        self
    }

    /// `VStack(spacing: 8)`
    pub fn spacing(mut self, spacing: f64) -> Self {
        self.spacing = Some(spacing);
        self
    }
}

/// `VStack { … }`
#[track_caller]
pub fn vstack<C: View>(children: C) -> VStack<C> {
    VStack {
        alignment: HorizontalAlignment::Center,
        spacing: None,
        children,
        site: crate::provenance::here(),
    }
}

/// `HStack { … }`
#[derive(Clone)]
pub struct HStack<C> {
    alignment: VerticalAlignment,
    spacing: Option<f64>,
    /// `Some(line_spacing)` when the row wraps.
    wrap: Option<Option<f64>>,
    children: C,
    site: crate::provenance::Site,
}

impl<C: View> View for HStack<C> {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::HStack,
            None,
        );
    }
}

impl<C: View> HStack<C> {
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, ctx: &Context, out: &mut NodeList) {
        let Some(line_spacing) = self.wrap else {
            return render_stack(
                &self.children,
                ctx,
                out,
                StackPresentation {
                    kind: "HStack",
                    alignment: self.alignment.print(),
                    spacing: self.spacing,
                    axis: Some(Axis::Horizontal),
                    align: self.alignment.cross(),
                    vertical: CrossAlign::Center,
                },
            );
        };
        let mut nodes = NodeList::new();
        self.children.render_into(ctx, &mut nodes);
        let (prints, layouts) = nodes.into_parts();
        out.push(RenderNode::branch(
            if crate::view::print_enabled() {
                stack_line("HStack.wrapping", self.alignment.print(), self.spacing)
            } else {
                String::new()
            },
            prints,
        ));
        let spacing = self.spacing.unwrap_or(0.0);
        out.push_layout(LayoutNode::Flow {
            spacing,
            line_spacing: line_spacing.unwrap_or(spacing),
            align: self.alignment.cross(),
            children: layouts,
        });
    }
}

impl<C> HStack<C> {
    /// `HStack(alignment: .top)`
    pub fn alignment(mut self, alignment: VerticalAlignment) -> Self {
        self.alignment = alignment;
        self
    }

    /// `HStack(spacing: 8)`
    pub fn spacing(mut self, spacing: f64) -> Self {
        self.spacing = Some(spacing);
        self
    }

    /// The row WRAPS: a child that would pass the width the row is
    /// offered starts the next line — the `flex flex-wrap` of a row of
    /// chips in a rail. The lines stand `spacing` apart, like the chips,
    /// until [`HStack::line_spacing`] says otherwise; each child sits in
    /// its line's height by the row's alignment.
    ///
    /// The wrap is the CONTENT's: where a line ends depends on how wide
    /// each chip is, so the chips of a narrow rail read at a glance
    /// instead of by a push of a scrolled strip. A child wider than the
    /// whole row takes a line of its own at that width, so a long label
    /// wraps inside it.
    pub fn wrapping(mut self) -> Self {
        self.wrap = Some(self.wrap.flatten());
        self
    }

    /// The gap between the lines of a [`HStack::wrapping`] row.
    pub fn line_spacing(mut self, line_spacing: f64) -> Self {
        self.wrap = Some(Some(line_spacing));
        self
    }
}

/// `HStack { … }`
#[track_caller]
pub fn hstack<C: View>(children: C) -> HStack<C> {
    HStack {
        alignment: VerticalAlignment::Center,
        spacing: None,
        wrap: None,
        children,
        site: crate::provenance::here(),
    }
}

/// `ZStack { … }` — depth aligns on both axes, so here it is the
/// full `Alignment`.
#[derive(Clone)]
pub struct ZStack<C> {
    alignment: Alignment,
    children: C,
    site: crate::provenance::Site,
}

impl<C: View> View for ZStack<C> {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::ZStack,
            None,
        );
    }
}

impl<C: View> ZStack<C> {
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, ctx: &Context, out: &mut NodeList) {
        let alignment = self.alignment.to_string();
        render_stack(
            &self.children,
            ctx,
            out,
            StackPresentation {
                kind: "ZStack",
                alignment: &alignment,
                spacing: None,
                axis: None,
                align: cross_align(self.alignment),
                vertical: vertical_align(self.alignment),
            },
        );
    }
}

impl<C> ZStack<C> {
    /// `ZStack(alignment: .leading)` — the children hug that horizontal
    /// edge and stay centered vertically; `.topLeading` holds them in the
    /// corner, the way a page's content reads from its top.
    pub fn alignment(mut self, alignment: Alignment) -> Self {
        self.alignment = alignment;
        self
    }
}

/// `ZStack { … }`
#[track_caller]
pub fn zstack<C: View>(children: C) -> ZStack<C> {
    ZStack {
        alignment: Alignment::Center,
        children,
        site: crate::provenance::here(),
    }
}

/// Equal-width columns with sparse row-major placement and optional child spans.
#[derive(Clone)]
pub struct Grid<C> {
    columns: usize,
    spacing: f64,
    row_spacing: Option<f64>,
    alignment: Alignment,
    children: C,
    site: crate::provenance::Site,
}

impl<C> Grid<C> {
    /// Number of equal columns, clamped to 1..=65535. The default is two.
    pub fn columns(mut self, columns: usize) -> Self {
        self.columns = columns.clamp(1, u16::MAX as usize);
        self
    }
    /// Horizontal gap and the default vertical gap, in points.
    pub fn spacing(mut self, spacing: f64) -> Self {
        self.spacing = spacing;
        self
    }
    /// Vertical gap, overriding the shared spacing.
    pub fn row_spacing(mut self, spacing: f64) -> Self {
        self.row_spacing = Some(spacing);
        self
    }
    /// Alignment within each cell. The middle row (`.leading`, `.center`,
    /// `.trailing`) centres a short child in a tall row; `.topLeading`
    /// and its siblings hold it against the row's top or bottom.
    pub fn alignment(mut self, alignment: Alignment) -> Self {
        self.alignment = alignment;
        self
    }
}

impl<C: View> View for Grid<C> {
    type Arity = Single;
    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        let mut nodes = NodeList::new();
        self.children.render_into(ctx, &mut nodes);
        let (prints, children) = nodes.into_parts();
        out.push(RenderNode::branch(
            if crate::view::print_enabled() {
                format!(
                    "Grid (columns: {}, spacing: {}, rowSpacing: {}, alignment: {})",
                    self.columns,
                    self.spacing,
                    self.row_spacing.unwrap_or(self.spacing),
                    self.alignment
                )
            } else {
                String::new()
            },
            prints,
        ));
        out.push_layout(LayoutNode::Grid {
            columns: self.columns,
            spacing: self.spacing,
            row_spacing: self.row_spacing.unwrap_or(self.spacing),
            align: cross_align(self.alignment),
            vertical: vertical_align(self.alignment),
            children,
        });
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::Grid,
            None,
        );
    }
}

/// An equal-column grid; `grid!` supplies the tuple of children.
#[track_caller]
pub fn grid<C: View>(children: C) -> Grid<C> {
    Grid {
        columns: 2,
        spacing: 0.0,
        row_spacing: None,
        alignment: Alignment::Center,
        children,
        site: crate::provenance::here(),
    }
}

/// Alternative spelling, associated namespace: `Stack::vertical((…))`.
///
/// Under side-by-side evaluation with `vstack((…))` — same view underneath,
/// only the name changes. One of the two becomes canonical before release;
/// the loser leaves.
pub struct Stack;

impl Stack {
    /// `vstack((…))` by another name.
    #[track_caller]
    pub fn vertical<C: View>(children: C) -> VStack<C> {
        vstack(children)
    }

    /// `hstack((…))` by another name.
    #[track_caller]
    pub fn horizontal<C: View>(children: C) -> HStack<C> {
        hstack(children)
    }

    /// `zstack((…))` by another name.
    #[track_caller]
    pub fn layered<C: View>(children: C) -> ZStack<C> {
        zstack(children)
    }
}

/// `TupleView(…)` — the container that PRINTS its own node (the implicit
/// block of a `@ViewBuilder` with several views; raw tuples flatten into the
/// parent's children, no node of their own). Having its own node, it accepts
/// modifiers — it is the `Group` for decorating several at once.
#[derive(Clone)]
pub struct TupleView<C> {
    children: C,
    site: crate::provenance::Site,
}

impl<C: View> View for TupleView<C> {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::Tuple,
            None,
        );
    }
}

impl<C: View> TupleView<C> {
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, ctx: &Context, out: &mut NodeList) {
        let mut children = NodeList::new();
        self.children.render_into(ctx, &mut children);
        let (prints, layouts) = children.into_parts();
        out.push(RenderNode::branch(
            crate::view::print_label("TupleView"),
            prints,
        ));
        out.push_layout(wrap_layout(layouts));
    }
}

#[track_caller]
pub fn tuple<C: View>(children: C) -> TupleView<C> {
    TupleView {
        children,
        site: crate::provenance::here(),
    }
}

/// `List(collection, id: \.keyPath) { item in … }`
#[derive(Clone)]
pub struct List<T, I, F> {
    items: Vec<T>,
    id: I,
    row: F,
    site: crate::provenance::Site,
}

impl<T, I, F, R> View for List<T, I, F>
where
    T: Clone + 'static,
    I: Fn(&T) -> String + Clone + 'static,
    F: Fn(&T) -> R + Clone + 'static,
    R: View,
{
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::List,
            None,
        );
    }
}

impl<T, I, F, R> List<T, I, F>
where
    T: Clone + 'static,
    I: Fn(&T) -> String + Clone + 'static,
    F: Fn(&T) -> R + Clone + 'static,
    R: View,
{
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, ctx: &Context, out: &mut NodeList) {
        debug_assert_unique_ids("list", self.items.iter().map(&self.id));
        let scope = motor::identity::cursor_scope();
        let mut row_layouts = Vec::new();
        let rows = self
            .items
            .iter()
            .map(|item| {
                let id = (self.id)(item);
                // one bracketed key per row, built once — the identity
                // frame and the boundary path share its bytes (the byte
                // shapes "[id]" and "scope/[id]" are a public contract)
                let mut key = String::with_capacity(id.len() + 2);
                key.push('[');
                key.push_str(&id);
                key.push(']');
                // the row is addressable GEOMETRY: a boundary node under
                // the row's identity records its frame — tests reach it,
                // and `.scroll_target(id)` finds the rect to reveal
                let path = scope.as_ref().map(|scope| {
                    let mut path = String::with_capacity(scope.len() + key.len() + 1);
                    path.push_str(scope);
                    path.push('/');
                    path.push_str(&key);
                    path
                });
                // The item's key is the row's identity: the closure runs with
                // the cursor already inside it, so state built here follows the
                // item — reordering does not shuffle, removing unmounts.
                let _frame = motor::identity::enter(key);
                let mut row = NodeList::new();
                (self.row)(item).render_into(ctx, &mut row);
                let (prints, layouts) = row.into_parts();
                let row_layout = match path {
                    Some(path) => LayoutNode::Boundary {
                        path: path.into(),
                        children: vec![wrap_layout(layouts)],
                        quiet: Default::default(),
                    },
                    None => wrap_layout(layouts),
                };
                row_layouts.push(row_layout);
                RenderNode::branch(
                    if crate::view::print_enabled() {
                        format!("Row (id: {id})")
                    } else {
                        String::new()
                    },
                    prints,
                )
            })
            .collect();
        out.push(RenderNode::branch(
            if crate::view::print_enabled() {
                format!("List ({})", self.items.len())
            } else {
                String::new()
            },
            rows,
        ));
        // List is a scroll region by nature: the rows stack and the
        // overflow stays inside; structural identity addresses the
        // retained offset (a remounted list restores the position)
        out.push_layout(LayoutNode::Scroll {
            target: None,
            commanded: None,
            axes: crate::layout::ScrollAxes::Vertical,
            fill: false,
            indicators: crate::layout::ScrollIndicators::Visible,
            path: motor::identity::cursor_scope(),
            child: Box::new(LayoutNode::Stack {
                axis: Axis::Vertical,
                spacing: 0.0,
                align: CrossAlign::Start,
                children: row_layouts,
                hints: Default::default(),
                action: None,
            }),
        });
    }
}

#[track_caller]
pub fn list<T, I, F, R>(items: Vec<T>, id: I, row: F) -> List<T, I, F>
where
    T: Clone + 'static,
    I: Fn(&T) -> String + Clone + 'static,
    F: Fn(&T) -> R + Clone + 'static,
    R: View,
{
    List {
        items,
        id,
        row,
        site: crate::provenance::here(),
    }
}

/// Rows materialized on the first frame, before any geometry is known —
/// generous enough to cover any plausible viewport at uniform heights;
/// the window-miss pass corrects the rare shortfall.
const FIRST_WINDOW: usize = 256;

/// The tail a following list materializes on its first frame, in points
/// of its known heights: a tall screen and the buffer above it. Counted
/// in points rather than rows because a list whose rows vary has no
/// honest row count for a screen; the window-miss pass corrects the rare
/// shortfall, as it does [`FIRST_WINDOW`]'s.
const FIRST_TAIL: f64 = 4096.0;

/// A virtualized list: `count` rows of ONE uniform height, and only the
/// visible window (plus one viewport of buffer on each side) exists.
/// Closures take the row INDEX — no collection is cloned into the view.
///
/// LAZY semantics, named and deliberate: a row outside the window is
/// not entered, so its identity dies in the normal sweep and its state
/// is born again when it scrolls back in (`onAppear` fires again) —
/// the industry contract for virtualized rows. State that must survive
/// scrolling lives ABOVE the list. The dense [`list`] keeps full
/// retention; choose by need.
#[derive(Clone)]
pub struct VirtualList<I, F> {
    count: usize,
    id: I,
    row: F,
    site: crate::provenance::Site,
    reveal: Option<usize>,
    heights: Option<std::rc::Rc<dyn Fn(usize) -> f64>>,
    declared_extent: Option<f64>,
    /// Rows measure themselves; the estimate stands for a row not yet seen.
    measured: Option<f64>,
    /// The tail's binding: the list keeps to its end while it reads true.
    follow: Option<Binding<bool>>,
    /// The ordinal of row zero in the list's own history.
    first_row: usize,
}

impl<I, F> VirtualList<I, F> {
    /// Scrolls just enough to show this row INDEX, materializing it
    /// even when it sits far outside the window (the pin) — the
    /// virtualized sibling of `.scroll_target(id)`, by index because
    /// the list never walks all ids. The wheel stays sovereign in
    /// between; under `.animated`, the reveal flies.
    pub fn reveal(mut self, index: usize) -> Self {
        self.reveal = Some(index);
        self
    }

    /// Every row's own height, by index — the closure is the
    /// AUTHORITY: offsets, the scrollbar and the window math all come
    /// from it (a row that measures taller than its slot overlaps the
    /// next). Keep it cheap and deterministic; it runs once per row
    /// per layout. Without it, rows stay uniform at the measured
    /// height of the first one.
    pub fn row_height_with(mut self, height: impl Fn(usize) -> f64 + 'static) -> Self {
        self.heights = Some(std::rc::Rc::new(height));
        self
    }

    /// The rows MEASURE THEMSELVES: each is counted at the height it
    /// came out the last time it was on the glass, and `estimate` stands
    /// for a row never seen yet. A column of prose bubbles, expanded tool
    /// cards and diffs has no height anyone can declare — and a plain
    /// scroll over it lays every entry out on every frame.
    ///
    /// A row on the glass is measured on every layout, so a row that
    /// grows — a reply streaming in — is counted at its new height in the
    /// frame it grew, without being asked. A row ABOVE the glass that
    /// comes out different from what it was counted at moves the scroll
    /// by the difference, so what the reader is looking at stays put.
    pub fn measured_rows(mut self, estimate: f64) -> Self {
        self.measured = Some(estimate);
        self
    }

    /// The list keeps to its END while `following` reads true — a
    /// transcript that follows its tail as it grows — and says where the
    /// reader is: it writes false when the reader scrolls away from the
    /// end and true when they come back to it. Setting it true takes the
    /// list back to the end, which is the "jump to the latest" pill.
    pub fn follow_tail(mut self, following: Binding<bool>) -> Self {
        self.follow = Some(following);
        self
    }

    /// Row zero is the list's `ordinal`-th row: how many rows have left
    /// its head since it began. A transcript that keeps a bounded window
    /// drops its oldest rows as new ones arrive, and every index moves up
    /// by what it dropped — told so here, a list whose rows measure
    /// themselves lets the dropped rows' heights go with them instead of
    /// lending them to the rows that moved into their places, and the
    /// scroll takes their sum: the rows the reader is looking at stay
    /// where they are, and a tail being followed keeps being followed.
    /// An ordinal that goes BACK is a list that started over.
    pub fn first_row(mut self, ordinal: usize) -> Self {
        self.first_row = ordinal;
        self
    }

    /// One declared height for every row — the uniform twin of
    /// [`VirtualList::row_height_with`], and the same authority: the
    /// window math reads it before any measured geometry. The flow
    /// lowering NEEDS one of the two (the browser owns layout there,
    /// so a measured extent never exists); the pixel targets take it
    /// as a welcome shortcut.
    pub fn row_height(mut self, extent: f64) -> Self {
        self.declared_extent = Some(extent);
        self
    }
}

impl<I, F> VirtualList<I, F> {
    /// The extent the window math counts rows by. A MEASURED row wins:
    /// the placement lays the rows out by what they measured, so a
    /// window counting by any other number drifts one row's difference
    /// per row and walks off the viewport. The declaration is the
    /// answer only where nothing measures — the browser's own flow,
    /// which publishes a zero extent and leaves the app the authority.
    fn window_extent(&self, measured: f64) -> f64 {
        match measured > 0.0 {
            true => measured,
            false => self.declared_extent.unwrap_or(0.0),
        }
    }
}

impl<I, F, R> View for VirtualList<I, F>
where
    I: Fn(usize) -> String + Clone + 'static,
    F: Fn(usize) -> R + Clone + 'static,
    R: View,
{
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::VirtualList,
            None,
        );
    }
}

impl<I, F, R> VirtualList<I, F>
where
    I: Fn(usize) -> String + Clone + 'static,
    F: Fn(usize) -> R + Clone + 'static,
    R: View,
{
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, ctx: &Context, out: &mut NodeList) {
        let scope = motor::identity::cursor_scope();
        // the window comes from LAST frame's retained geometry (offset,
        // viewport, measured row height) — one frame of lag masked by
        // the buffer; a miss re-runs this body in the same frame
        let snapshot = crate::viewport::region(scope.as_deref());
        // rows that measure themselves count by what they measured: the
        // cache is the list's own, kept across frames — its starts are the
        // window's below and the measure's, and its heights become the
        // closure the flow lowering reads
        let cache = match (self.measured, scope.as_deref()) {
            (Some(estimate), Some(path)) => {
                let cache = crate::viewport::row_cache(path);
                cache.set_estimate(estimate);
                cache.rebase(self.first_row);
                *cache.follow.borrow_mut() = self.follow.clone();
                Some(cache)
            }
            _ => None,
        };
        // read once: the first frame's window is the tail's while it holds
        let following = self.follow.as_ref().is_some_and(Binding::wrappedValue);
        let heights: Option<std::rc::Rc<dyn Fn(usize) -> f64>> = match &cache {
            Some(cache) => {
                let cache = std::rc::Rc::clone(cache);
                Some(std::rc::Rc::new(move |index| cache.height(index)))
            }
            None => self.heights.clone(),
        };
        // the LOCAL authority speaks first: a heights closure gives
        // exact prefix sums, a declared extent gives the uniform math.
        // Measured geometry (last frame's snapshot) only fills in when
        // the app declared nothing — which the flow lowering cannot
        // accept, because there the browser owns layout and a measured
        // extent never exists.
        let local_offsets = match (&cache, &heights) {
            // rows that measure themselves: the starts the cache keeps,
            // which only a changed row makes add up again
            (Some(cache), _) => Some(cache.offsets(self.count)),
            (None, Some(rows)) => {
                let mut acc = 0.0;
                let mut offsets = Vec::with_capacity(self.count + 1);
                offsets.push(0.0);
                for index in 0..self.count {
                    acc += rows(index);
                    offsets.push(acc);
                }
                crate::stats::note_rows_summed(self.count);
                Some(std::rc::Rc::new(offsets))
            }
            (None, None) => None,
        };
        // last frame's offsets, when they still describe THIS count —
        // a count that changed falls back and heals by miss
        let offsets = local_offsets.or_else(|| {
            snapshot.as_ref().and_then(|snap| {
                snap.offsets
                    .as_ref()
                    .filter(|offsets| offsets.len() == self.count + 1)
                    .cloned()
            })
        });
        let (first, last) = match (&snapshot, &offsets) {
            // variable heights: the band in px, rows by binary search,
            // one viewport of buffer on each side
            (Some(snap), Some(offsets)) if self.count > 0 => {
                let total = *offsets.last().expect("offsets carry the total");
                let offset = snap.offset_y.clamp(0.0, (total - snap.viewport).max(0.0));
                let first_edge = (offset - snap.viewport).max(0.0);
                let last_edge = offset + 2.0 * snap.viewport;
                let first = offsets
                    .partition_point(|start| *start <= first_edge)
                    .saturating_sub(1)
                    .min(self.count - 1);
                let last = offsets
                    .partition_point(|start| *start < last_edge)
                    .saturating_sub(1)
                    .min(self.count - 1);
                (first, last)
            }
            (Some(snap), None) if self.window_extent(snap.row_extent) > 0.0 && self.count > 0 => {
                let extent = self.window_extent(snap.row_extent);
                let rows_in_view = (snap.viewport / extent).ceil().max(1.0) as usize + 1;
                // the retained offset clamps HERE the way place will
                // clamp it — a count that just shrank must not leave
                // the window math pointing at rows that no longer exist
                let travel = (extent * self.count as f64 - snap.viewport).max(0.0);
                let offset = snap.offset_y.clamp(0.0, travel);
                let top = (offset / extent).floor().max(0.0) as usize;
                let first = top.saturating_sub(rows_in_view).min(self.count - 1);
                let last = (top + 2 * rows_in_view).min(self.count - 1);
                (first, last)
            }
            // a list that follows its tail OPENS at its tail: before any
            // geometry the glass is headed for the end, so the rows worth
            // building are the last ones — the head's first window would
            // be built, measured and thrown away in the same frame
            (None, _) if following && self.count > 0 => match &offsets {
                Some(offsets) => {
                    let total = *offsets.last().expect("offsets carry the total");
                    let first_edge = (total - FIRST_TAIL).max(0.0);
                    let first = offsets
                        .partition_point(|start| *start <= first_edge)
                        .saturating_sub(1)
                        .min(self.count - 1);
                    (first, self.count - 1)
                }
                None => (self.count.saturating_sub(FIRST_WINDOW), self.count - 1),
            },
            _ => (0, self.count.min(FIRST_WINDOW).saturating_sub(1)),
        };
        // an EMPTY list has no window: `first..=last` is (0, 0) there,
        // and asking for row zero is asking the app for a row it does
        // not have — the shape of every list that waits for data
        if self.count > 0 {
            debug_assert_unique_ids("virtual_list", (first..=last).map(&self.id));
        }
        // the pin: a PENDING reveal exists even far outside the window —
        // WITH its own buffered band, so when the follow-up scrolls to
        // it the fresh viewport is already covered (one body, no extra
        // invalidation round). A reveal the runtime already APPLIED is
        // settled history: it never replaces the window — the wheel
        // that scrolled away stays sovereign.
        let reveal = self
            .reveal
            .filter(|index| self.count > 0 && *index < self.count);
        let reveal_id = reveal.map(|index| (self.id)(index));
        let jump_pending = match (&reveal_id, &snapshot) {
            (Some(id), Some(snap)) => snap.applied.as_deref() != Some(id.as_str()),
            (Some(_), None) => true,
            _ => false,
        };
        let pin = reveal
            .filter(|_| jump_pending)
            .filter(|index| *index < first || *index > last);
        let pin_band = pin.map(|index| match (&snapshot, &offsets) {
            // variable heights: the buffer is a viewport of px around
            // the pinned row's own edges
            (Some(snap), Some(offsets)) => {
                let first_edge = (offsets[index] - snap.viewport).max(0.0);
                let last_edge = offsets[index + 1] + snap.viewport;
                let first = offsets
                    .partition_point(|start| *start <= first_edge)
                    .saturating_sub(1)
                    .min(self.count - 1);
                let last = offsets
                    .partition_point(|start| *start < last_edge)
                    .saturating_sub(1)
                    .min(self.count - 1);
                (first, last)
            }
            (Some(snap), None) if self.window_extent(snap.row_extent) > 0.0 => {
                let extent = self.window_extent(snap.row_extent);
                let buffer = (snap.viewport / extent).ceil().max(1.0) as usize + 1;
                (
                    index.saturating_sub(buffer),
                    (index + buffer).min(self.count - 1),
                )
            }
            _ => (index.saturating_sub(1), (index + 1).min(self.count - 1)),
        });
        // a far pin REPLACES the stale window: the offset is about to
        // leave it anyway, so materializing it would be pure waste —
        // the frame in flight is never presented (the follow-up layout
        // is), and the fresh viewport lands covered
        let (first, last) = match pin_band {
            Some(band) => band,
            None => (first, last),
        };

        let mut children = Vec::new();
        let mut prints = Vec::new();
        if self.count > 0 {
            for index in first..=last {
                let id = (self.id)(index);
                // the same byte contract as the dense list: "[id]" is
                // the identity frame, "scope/[id]" the boundary path
                let mut key = String::with_capacity(id.len() + 2);
                key.push('[');
                key.push_str(&id);
                key.push(']');
                let path = scope.as_ref().map(|scope| {
                    let mut path = String::with_capacity(scope.len() + key.len() + 1);
                    path.push_str(scope);
                    path.push('/');
                    path.push_str(&key);
                    path
                });
                let _frame = motor::identity::enter(key);
                let mut row = NodeList::new();
                (self.row)(index).render_into(ctx, &mut row);
                let (row_prints, layouts) = row.into_parts();
                let row_layout = match path {
                    Some(path) => LayoutNode::Boundary {
                        path: path.into(),
                        children: vec![wrap_layout(layouts)],
                        quiet: Default::default(),
                    },
                    None => wrap_layout(layouts),
                };
                children.push((index, row_layout));
                prints.push(RenderNode::branch(
                    if crate::view::print_enabled() {
                        format!("Row (id: {id})")
                    } else {
                        String::new()
                    },
                    row_prints,
                ));
            }
        }
        out.push(RenderNode::branch(
            if crate::view::print_enabled() {
                format!("VirtualList ({} of {})", children.len(), self.count)
            } else {
                String::new()
            },
            prints,
        ));
        out.push_layout(LayoutNode::Scroll {
            target: reveal_id.map(|id| crate::layout::ScrollTarget { id, anchor: None }),
            commanded: None,
            axes: crate::layout::ScrollAxes::Vertical,
            fill: false,
            indicators: crate::layout::ScrollIndicators::Visible,
            path: motor::identity::cursor_scope(),
            child: Box::new(LayoutNode::VirtualStack {
                row_extent: self
                    .declared_extent
                    .or(snapshot.map(|snap| snap.row_extent))
                    .unwrap_or(0.0),
                count: self.count,
                children,
                heights: heights.map(crate::layout::RowHeights),
                measured: cache,
            }),
        });
    }
}

/// The virtualized sibling of [`list`]: `virtual_list(count, id, row)`
/// with closures by INDEX. See [`VirtualList`] for the lazy contract.
#[track_caller]
pub fn virtual_list<I, F, R>(count: usize, id: I, row: F) -> VirtualList<I, F>
where
    I: Fn(usize) -> String + Clone + 'static,
    F: Fn(usize) -> R + Clone + 'static,
    R: View,
{
    VirtualList {
        count,
        id,
        row,
        site: crate::provenance::here(),
        reveal: None,
        heights: None,
        declared_extent: None,
        measured: None,
        follow: None,
        first_row: 0,
    }
}

/// `ForEach(collection, id: \.keyPath) { item in … }` — the `id` is the
/// identity contract: it is what will let state and animation follow the item
/// (reorder, insert in the middle) instead of the position. The headless
/// runtime only enforces the verifiable part today: unique ids.
///
/// The collection lays itself out: a column by default,
/// [`horizontal`](ForEach::horizontal) for a strip of tabs or chips,
/// with the [`spacing`](ForEach::spacing) of a stack. Cross alignment
/// follows the axis — leading down a column, centered along a row.
/// Where a `for_each` takes its items from.
///
/// A `Vec` is read by the BODY that builds the list: the body re-runs
/// when the items change, and every row with it. A `State` of items is
/// read by the LIST itself: the list is a boundary of its own, the body
/// above it never hears about a change, and a row renders ONCE per key
/// — a new key runs its row, a key that left takes its row along, a
/// key that moved moves — the shape the keyed benchmarks are made of,
/// and the one a table of a thousand rows wants.
///
/// A row rendered once per key reads what it shows through its own
/// state: the item's fields that may move ride a `State` of their own,
/// as a row of a signal framework does.
pub trait ItemSource: Clone + 'static {
    type Item: Clone + 'static;
    /// Does the list read for itself?
    const BOUND: bool;
    /// The items now.
    fn with_items<R>(&self, read: impl FnOnce(&[Self::Item]) -> R) -> R;
}

impl<T: Clone + 'static> ItemSource for Vec<T> {
    type Item = T;
    const BOUND: bool = false;

    fn with_items<R>(&self, read: impl FnOnce(&[T]) -> R) -> R {
        read(self)
    }
}

impl<T: Clone + 'static> ItemSource for motor::state::State<Rc<Vec<T>>> {
    type Item = T;
    const BOUND: bool = true;

    fn with_items<R>(&self, read: impl FnOnce(&[T]) -> R) -> R {
        let items = self.get();
        read(&items)
    }
}

impl<T: Clone + 'static> ItemSource for motor::state::State<Vec<T>> {
    type Item = T;
    const BOUND: bool = true;

    fn with_items<R>(&self, read: impl FnOnce(&[T]) -> R) -> R {
        let items = self.get();
        read(&items)
    }
}

#[derive(Clone)]
pub struct ForEach<S, I, F> {
    items: S,
    id: I,
    row: F,
    axis: Axis,
    spacing: Option<f64>,
    align: Option<CrossAlign>,
    /// Is each row built once per key ([`ForEach::once_per_key`])?
    once_per_key: bool,
}

impl<S, I, F, R> View for ForEach<S, I, F>
where
    S: ItemSource,
    I: Fn(&S::Item) -> String + Clone + 'static,
    F: Fn(&S::Item) -> R + Clone + 'static,
    R: View,
{
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        if S::BOUND {
            // the LIST reads its items: a boundary of its own, whose
            // rows render once per key
            Keyed(self.clone()).render_into(ctx, out);
            return;
        }
        self.items
            .with_items(|items| self.render_rows(items, ctx, out, None));
    }
}

impl<S, I, F, R> ForEach<S, I, F>
where
    S: ItemSource,
    I: Fn(&S::Item) -> String + Clone + 'static,
    F: Fn(&S::Item) -> R + Clone + 'static,
    R: View,
{
    fn is_plain_column(&self) -> bool {
        self.axis == Axis::Vertical && self.spacing.is_none() && self.align.is_none()
    }

    fn render_rows(
        &self,
        items: &[S::Item],
        ctx: &Context,
        out: &mut NodeList,
        last: Option<&LastRun>,
    ) {
        debug_assert_unique_ids("for_each", items.iter().map(&self.id));
        let mut rows = NodeList::new();
        rows.reserve_layout(items.len());
        self.each_row(items, ctx, &mut rows, last.map(|last| (last, true)));
        let (prints, layouts) = rows.into_parts();
        out.push(RenderNode::branch(
            crate::view::print_line(|| {
                for_each_line(items.len(), self.axis, self.spacing, self.align)
            }),
            prints,
        ));
        out.push_layout(LayoutNode::Stack {
            axis: self.axis,
            spacing: self.spacing.unwrap_or(0.0),
            // a column reads leading, a strip reads centered — the same
            // defaults the stacks carry, until the caller says otherwise
            align: self.align.unwrap_or(match self.axis {
                Axis::Vertical => CrossAlign::Start,
                Axis::Horizontal => CrossAlign::Center,
            }),
            children: layouts,
            hints: Default::default(),
            action: None,
        });
    }

    /// Every row into `out`, in order. With the list's last run in hand
    /// (`last`, and whether its rows stood in a stack of their own), a
    /// row that run built as one boundary under the same key is kept
    /// whole — no closure, no step into its scope, no decision: the node
    /// the last run made goes out again. Every other row is built.
    fn each_row(
        &self,
        items: &[S::Item],
        ctx: &Context,
        out: &mut NodeList,
        last: Option<(&LastRun, bool)>,
    ) {
        // a last run with no row to keep is no last run at all
        let rows = last.map_or(&[][..], |(last, nested)| last.rows(nested));
        let (Some((last, nested)), false) = (last, rows.is_empty()) else {
            for item in items {
                let _frame = motor::identity::enter_key(&(self.id)(item));
                (self.row)(item).render_into(ctx, out);
            }
            return;
        };
        let keys: Vec<String> = items.iter().map(&self.id).collect();
        let mut kept = KeptRows::new(last.path(), rows, &keys);
        for (at, (item, key)) in items.iter().zip(&keys).enumerate() {
            if let Some((was, row)) = kept.row(at, key)
                && keep_row(last, nested, was, row, key, out)
            {
                continue;
            }
            let _frame = motor::identity::enter_key(key);
            (self.row)(item).render_into(ctx, out);
        }
    }
}

/// Keeps the last run's row `row`, at `was` in that run, for `key`: the
/// reconciler keeps its boundary as a skip would, and the node — with
/// its line, when the pass prints — goes out again. `false` when the row
/// must be built: it is dirty itself, or its line cannot be told apart.
fn keep_row(
    last: &LastRun,
    nested: bool,
    was: usize,
    row: &LayoutNode,
    key: &str,
    out: &mut NodeList,
) -> bool {
    let LayoutNode::BoundaryRef { path, slot, .. } = row else {
        return false;
    };
    let line = if crate::view::print_enabled() {
        match last.line(nested, was, path) {
            Some(line) => Some(line),
            None => return false,
        }
    } else {
        None
    };
    // `list/[key]`: the scope the step into the row would have opened
    let key_scope = &path[..last.path().len() + key.len() + 3];
    if !crate::reconciler::keep_row(path, slot, key_scope) {
        return false;
    }
    if let Some(line) = line {
        out.push(line.clone());
    }
    out.push_layout(row.clone());
    true
}

/// Is `row` of the last run the row of `key`, one the list may keep
/// whole: one boundary straight under its key — `list/[key]/Name`, the
/// name holding no `/` (a key may)? A row built as anything else — under
/// an arm, a position, an `.id`, inside a wrapper's box — is not, and is
/// built again. Bytes compared in place: every kept row asks once.
fn is_row_of(list: &str, row: &LayoutNode, key: &str) -> bool {
    let LayoutNode::BoundaryRef { path, .. } = row else {
        return false;
    };
    let (path, at, end) = (path.as_bytes(), list.len(), list.len() + 2 + key.len());
    path.len() > end + 2
        && path[at..at + 2] == *b"/["
        && path[end..end + 2] == *b"]/"
        && path[at + 2..end] == *key.as_bytes()
        && !path[end + 2..].contains(&b'/')
        && path[..at] == *list.as_bytes()
}

/// The key a row would be [`is_row_of`], read back from its path — for a
/// row that did not keep its place, indexed by its key. A row found by it
/// is asked [`is_row_of`] before it is kept, so the list's own part of the
/// path is not compared here.
fn key_of<'a>(list: &str, row: &'a LayoutNode) -> Option<&'a str> {
    let LayoutNode::BoundaryRef { path, .. } = row else {
        return None;
    };
    let (scope, _name) = path
        .get(list.len()..)?
        .strip_prefix("/[")?
        .rsplit_once('/')?;
    scope.strip_suffix(']')
}

/// Which row of the last run each key of this run is. The rows that kept
/// their place are found at it — the head of the list, its tail counted
/// from the back, and every row in between that did not move — each
/// asked once; only the rows that did not keep their place are indexed
/// by key, the first time a key is looked for: a swap indexes the two
/// rows that traded places, a row removed or added indexes none.
struct KeptRows<'a> {
    list: &'a str,
    rows: &'a [LayoutNode],
    head: usize,
    /// Where the tail starts, in the last run and in this one.
    old_end: usize,
    new_end: usize,
    /// The places of the middle both runs have, in order, whose row is not
    /// the row of this run's key there: a row there came from elsewhere,
    /// if at all.
    astray: Vec<usize>,
    /// How far the walk has read `astray`: places are asked in order.
    read: usize,
    moved: Option<motor::hash::FxHashMap<&'a str, usize>>,
}

impl<'a> KeptRows<'a> {
    fn new(list: &'a str, rows: &'a [LayoutNode], keys: &[String]) -> Self {
        let shortest = rows.len().min(keys.len());
        let head = (0..shortest)
            .take_while(|&at| is_row_of(list, &rows[at], &keys[at]))
            .count();
        let tail = (0..shortest - head)
            .take_while(|&back| {
                is_row_of(
                    list,
                    &rows[rows.len() - 1 - back],
                    &keys[keys.len() - 1 - back],
                )
            })
            .count();
        let (old_end, new_end) = (rows.len() - tail, keys.len() - tail);
        let astray = (head..old_end.min(new_end))
            .filter(|&at| !is_row_of(list, &rows[at], &keys[at]))
            .collect();
        KeptRows {
            list,
            rows,
            head,
            old_end,
            new_end,
            astray,
            read: 0,
            moved: None,
        }
    }

    /// The last run's row for `key`, at `at` in this run — asked in order
    /// — with its place in that run, when that run built it as a row the
    /// list may keep.
    fn row(&mut self, at: usize, key: &str) -> Option<(usize, &'a LayoutNode)> {
        let was = if at < self.head {
            at
        } else if at >= self.new_end {
            self.old_end + (at - self.new_end)
        } else {
            while self
                .astray
                .get(self.read)
                .is_some_and(|&astray| astray < at)
            {
                self.read += 1;
            }
            if at < self.old_end && self.astray.get(self.read) != Some(&at) {
                at
            } else {
                // a row that moved left its place to another, or stood
                // past the places this run has: only those are indexed
                let (list, rows, astray) = (self.list, self.rows, &self.astray);
                let past = self.new_end.max(self.head)..self.old_end;
                let moved = self.moved.get_or_insert_with(|| {
                    let mut moved = motor::hash::FxHashMap::default();
                    moved.reserve(astray.len() + past.len());
                    for was in astray.iter().copied().chain(past) {
                        if let Some(key) = key_of(list, &rows[was]) {
                            moved.insert(key, was);
                        }
                    }
                    moved
                });
                let was = *moved.get(key)?;
                if !is_row_of(self.list, &self.rows[was], key) {
                    return None;
                }
                was
            }
        };
        Some((was, &self.rows[was]))
    }
}

/// The boundary a list that reads for itself stands behind: its body is
/// the rows, and under it a retained row is kept by its key, however
/// often the list re-runs.
#[derive(Clone)]
struct Keyed<S, I, F>(ForEach<S, I, F>);

impl<S, I, F, R> crate::view::Component for Keyed<S, I, F>
where
    S: ItemSource,
    I: Fn(&S::Item) -> String + Clone + 'static,
    F: Fn(&S::Item) -> R + Clone + 'static,
    R: View,
{
    const KEYED_LIST: bool = true;

    fn body(self) -> impl View {
        KeyedRows(self.0)
    }
}

/// The rows of a keyed list. A plain column renders them straight into
/// the boundary, whose implicit column they stack in — the element the
/// boundary becomes IS the list, so a `tbody` hint lands on it and the
/// rows are its direct children. Any other shape renders the stack the
/// eager list renders.
#[derive(Clone)]
struct KeyedRows<S, I, F>(ForEach<S, I, F>);

impl<S, I, F, R> View for KeyedRows<S, I, F>
where
    S: ItemSource,
    I: Fn(&S::Item) -> String + Clone + 'static,
    F: Fn(&S::Item) -> R + Clone + 'static,
    R: View,
{
    type Arity = crate::view::Many;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let list = &self.0;
        // the run before this one, while the list builds once per key:
        // the rows it kept are the rows it built — when it stood them
        // where this run stands them. A plain column whose one row is a
        // stack looks like a stack of rows, and that row is no row
        let last = list
            .once_per_key
            .then(|| {
                motor::identity::with_current_view_path(|path| {
                    path.and_then(crate::reconciler::last_run)
                })
            })
            .flatten()
            .filter(|last| {
                last.value::<Keyed<S, I, F>>()
                    .is_some_and(|was| was.0.is_plain_column() == list.is_plain_column())
            });
        list.items.with_items(|items| {
            if !list.is_plain_column() {
                list.render_rows(items, ctx, out, last.as_ref());
                return;
            }
            debug_assert_unique_ids("for_each", items.iter().map(&list.id));
            // one row, one node: the boundary's list is sized once
            out.reserve_layout(items.len());
            list.each_row(items, ctx, out, last.as_ref().map(|last| (last, false)));
        });
    }
}

impl<S, I, F> ForEach<S, I, F> {
    /// The items sit side by side instead of stacking down.
    pub fn horizontal(mut self) -> Self {
        self.axis = Axis::Horizontal;
        self
    }

    /// The default, spelled out: the items stack down.
    pub fn vertical(mut self) -> Self {
        self.axis = Axis::Vertical;
        self
    }

    /// `ForEach` inside a `VStack(spacing: 8)` — the gap between items.
    pub fn spacing(mut self, spacing: f64) -> Self {
        self.spacing = Some(spacing);
        self
    }

    /// How each item sits across the run — the `.alignment(…)` an
    /// explicit stack takes, which a generated one never could. Leading
    /// down a column and centered along a strip until this says
    /// otherwise, so a column of headings can center its rows without
    /// wrapping each one in a frame.
    pub fn cross_alignment(mut self, align: CrossAlign) -> Self {
        self.align = Some(align);
        self
    }

    /// Builds each row ONCE PER KEY. A list that reads its items runs
    /// again whenever they change, and the rows it keeps are skipped —
    /// but it calls the row closure for every item again, and what the
    /// closure puts around the row's component (its hints, a class read
    /// off the item, an `on_appear`) is built and run anew, a thousand
    /// times for a swap of two rows. With this, a row whose key the last
    /// run had, and which is not dirty itself, is the row that run built:
    /// its closure is not called, nothing around its component is built
    /// or run again, and the list pays a key for it. What the row shows
    /// moves through its own reads, as it always did; the state its
    /// closure made stays with its key; a row that is dirty runs.
    ///
    /// Ask for it for a closure whose row, for a key, is the one it built
    /// the first time — the component, its props, the modifiers on it —
    /// for as long as the key stays: a closure that reads a state to build
    /// its row reads it once per key here. A row built as anything but one
    /// component behind its key (under an arm, a position or an `.id`,
    /// inside a wrapper's box) is built every time, and so is every row
    /// of a list whose last run filed a registration of its own — a
    /// click or an effect a closure attached outside its row's component,
    /// which a row kept without its closure would lose. Only a list that
    /// reads its items keeps rows: a list of a plain `Vec` is built whole
    /// with its parent.
    pub fn once_per_key(mut self) -> Self {
        self.once_per_key = true;
        self
    }
}

/// The default column prints as it always did; an axis, a spacing, or a
/// cross alignment of its own says so.
fn for_each_line(
    count: usize,
    axis: Axis,
    spacing: Option<f64>,
    align: Option<CrossAlign>,
) -> String {
    let mut line = format!("ForEach ({count}");
    if let Axis::Horizontal = axis {
        line.push_str(", axis: .horizontal");
    }
    if let Some(spacing) = spacing {
        line.push_str(&format!(", spacing: {spacing}"));
    }
    if let Some(align) = align {
        line.push_str(&format!(", alignment: {align:?}"));
    }
    line.push(')');
    line
}

/// Declares a class for the ENCLOSING component's own element — the
/// row flips its `<tr>`'s class from inside, and the parent never
/// re-runs for it. Only the Dom lowering listens; everywhere else
/// this renders nothing at all.
pub fn boundary_class(class: impl Into<String>) -> BoundaryClass {
    BoundaryClass {
        class: crate::bind::ClassSource::Fixed(class.into()),
    }
}

/// The class the enclosing element wears, read by the NODE: the closure
/// runs when the element is placed, what it reads registers on the
/// node, and a write to any of it flips the class alone — no body
/// re-runs, not even the row's.
pub fn boundary_class_with<S: Into<String>>(read: impl Fn() -> S + 'static) -> BoundaryClass {
    BoundaryClass {
        class: crate::bind::ClassSource::Lazy(Rc::new(move || read().into())),
    }
}

/// `boundary_class_with` for the common shape: the class while the flag
/// reads true, nothing while it reads false.
///
/// A class named by a literal stays the literal: the body that makes the
/// binding copies nothing, and the class is spelled only when the flag
/// reads true. A row's body ran once per row of a list, and the copy of
/// "danger" it kept for a selection most rows never see was an
/// allocation each.
pub fn boundary_class_when(
    flag: motor::state::State<bool>,
    class: impl Into<std::borrow::Cow<'static, str>>,
) -> BoundaryClass {
    let class = class.into();
    boundary_class_with(move || {
        if flag.get() {
            String::from(&*class)
        } else {
            String::new()
        }
    })
}

#[derive(Clone)]
pub struct BoundaryClass {
    class: crate::bind::ClassSource,
}

impl View for BoundaryClass {
    type Arity = Single;

    fn render_into(&self, _ctx: &Context, out: &mut NodeList) {
        let class = self.class.place();
        out.push(match (&class, crate::view::print_enabled()) {
            (_, false) => RenderNode::leaf(String::new()),
            (crate::bind::ClassSource::Bound(bound), true) => {
                let bound = Rc::clone(bound);
                RenderNode::live(Rc::new(move || format!("BoundaryClass({:?})", bound.get())))
            }
            (fixed, true) => RenderNode::leaf(format!("BoundaryClass({:?})", fixed.get())),
        });
        out.push_layout(LayoutNode::BoundaryHint { class: Some(class) });
    }
}

pub fn for_each<S, I, F, R>(items: S, id: I, row: F) -> ForEach<S, I, F>
where
    S: ItemSource,
    I: Fn(&S::Item) -> String + Clone + 'static,
    F: Fn(&S::Item) -> R + Clone + 'static,
    R: View,
{
    ForEach {
        items,
        id,
        row,
        axis: Axis::Vertical,
        spacing: None,
        align: None,
        once_per_key: false,
    }
}

fn debug_assert_unique_ids(container: &str, ids: impl Iterator<Item = String>) {
    if cfg!(debug_assertions) {
        let mut seen = HashSet::new();
        for id in ids {
            assert!(
                seen.insert(id.clone()),
                "{container}: duplicate id {id:?} — per-item identity must be unique"
            );
        }
    }
}

/// `Section(header: …) { … }` — and the detail view's
/// `List { Section { … } }`, via [`list_content`].
#[derive(Clone)]
pub struct Section<H, C> {
    header: Option<H>,
    children: C,
    kind: &'static str,
    site: crate::provenance::Site,
}

impl<H: View, C: View> View for Section<H, C> {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mark = out.layout_mark();
        self.render_unsited(ctx, out);
        crate::provenance::seal(
            ctx,
            out,
            mark,
            self.site,
            crate::provenance::NodeKind::Section,
            None,
        );
    }
}

impl<H: View, C: View> Section<H, C> {
    /// The node itself, before its site is sealed over it.
    fn render_unsited(&self, ctx: &Context, out: &mut NodeList) {
        let mut children = NodeList::new();
        if let Some(header) = &self.header {
            let mut header_nodes = NodeList::new();
            header.render_into(ctx, &mut header_nodes);
            let (header_prints, header_layouts) = header_nodes.into_parts();
            children.push(RenderNode::branch(
                crate::view::print_label("Header"),
                header_prints,
            ));
            children.push_layout(wrap_layout(header_layouts));
        }
        self.children.render_into(ctx, &mut children);
        let (prints, layouts) = children.into_parts();
        out.push(RenderNode::branch(
            crate::view::print_line(|| self.kind.to_string()),
            prints,
        ));
        let stacked = LayoutNode::Stack {
            axis: Axis::Vertical,
            spacing: 0.0,
            align: CrossAlign::Start,
            children: layouts,
            hints: Default::default(),
            action: None,
        };
        // the List of sections (list_content) is a scroll region; the plain
        // Section is just the stacking
        out.push_layout(if self.kind == "List" {
            LayoutNode::Scroll {
                target: None,
                commanded: None,
                axes: crate::layout::ScrollAxes::Vertical,
                fill: false,
                indicators: crate::layout::ScrollIndicators::Visible,
                path: motor::identity::cursor_scope(),
                child: Box::new(stacked),
            }
        } else {
            stacked
        });
    }
}

/// `Section(header: …) { … }`
#[track_caller]
pub fn section<H: View, C: View>(header: H, children: C) -> Section<H, C> {
    Section {
        header: Some(header),
        children,
        kind: "Section",
        site: crate::provenance::here(),
    }
}

/// `Section { … }` — no header.
#[track_caller]
pub fn section_plain<C: View>(children: C) -> Section<EmptyView, C> {
    Section {
        header: None,
        children,
        kind: "Section",
        site: crate::provenance::here(),
    }
}

/// `List { Section { … } }` — the List built from sections, no collection.
#[track_caller]
pub fn list_content<C: View>(children: C) -> Section<EmptyView, C> {
    Section {
        header: None,
        children,
        kind: "List",
        site: crate::provenance::here(),
    }
}

// MARK: - Navigation

/// `WindowGroup { … }` (Scene level)
#[derive(Clone)]
pub struct WindowGroup<C> {
    children: C,
}

impl<C: View> View for WindowGroup<C> {
    type Arity = Single;

    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        let mut children = NodeList::new();
        self.children.render_into(ctx, &mut children);
        let (prints, layouts) = children.into_parts();
        out.push(RenderNode::branch(
            crate::view::print_label("WindowGroup"),
            prints,
        ));
        out.push_layout(wrap_layout(layouts));
    }
}

pub fn window_group<C: View>(children: C) -> WindowGroup<C> {
    WindowGroup { children }
}

#[cfg(test)]
mod once_per_key_tests {
    //! A keyed list that builds each row once per key: the rows it keeps
    //! cost no closure, and the frames are the frames of a list that
    //! builds every row.

    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;

    use crate::layout::Size;
    use crate::prelude::*;
    use crate::runtime::Runtime;
    use crate::stats;
    use crate::views::{ForEach, for_each};

    const SIZE: Size = Size {
        width: 400.0,
        height: 300.0,
    };

    #[derive(Clone, Copy)]
    struct Item {
        id: usize,
        label: State<Rc<str>>,
    }

    fn items(ids: &[usize]) -> Vec<Item> {
        ids.iter()
            .map(|&id| Item {
                id,
                label: State::new(Rc::from(format!("item {id}").as_str())),
            })
            .collect()
    }

    thread_local! {
        /// Every handle an `Inner` body made, in the order they ran.
        static INNER: RefCell<Vec<State<usize>>> = const { RefCell::new(Vec::new()) };
        /// Every handle a `Line` body made, in the order they ran.
        static OWN: RefCell<Vec<State<usize>>> = const { RefCell::new(Vec::new()) };
    }

    /// A component inside each row with state of its own, born in its
    /// body: it lives under the row, sheltered by the row's skip.
    #[derive(Clone, Copy)]
    struct Inner;

    impl Component for Inner {
        fn body(self) -> impl View {
            let taps = State::new(0usize);
            INNER.with(|inner| inner.borrow_mut().push(taps));
            text(format!("taps {}", taps.get()))
        }
    }

    #[derive(Clone)]
    struct Line {
        item: Item,
        /// Made by the row's closure: it anchors to the row's key scope.
        mark: State<usize>,
    }

    impl Component for Line {
        fn body(self) -> impl View {
            // state of the row's own, born in its body: it anchors at the
            // row's own scope
            let own = State::new(0usize);
            OWN.with(|made| made.borrow_mut().push(own));
            (
                text(format!(
                    "{} / {} / own {}",
                    self.item.label.get(),
                    self.mark.get(),
                    own.get()
                )),
                Inner,
            )
        }
    }

    /// What the row closure builds.
    #[derive(Clone, Copy, PartialEq)]
    enum Shape {
        /// One component behind its key, its element hinted.
        Plain,
        /// The same, with a key context the list itself files.
        Registers,
        /// The component under an arm of its own.
        Armed,
    }

    #[derive(Clone)]
    struct Page {
        items: State<Rc<Vec<Item>>>,
        once: bool,
        spaced: bool,
        shape: Shape,
        /// How many times the row closure ran.
        built: Rc<Cell<usize>>,
        /// The mark each key's closure made, the last time it ran.
        marks: Rc<RefCell<HashMap<usize, State<usize>>>>,
    }

    impl Component for Page {
        fn body(self) -> impl View {
            let (built, marks) = (self.built.clone(), self.marks.clone());
            let line = move |item: &Item| {
                built.set(built.get() + 1);
                let mark = State::new(item.id * 10);
                marks.borrow_mut().insert(item.id, mark);
                Line { item: *item, mark }
            };
            let (once, spaced) = (self.once, self.spaced);
            let id = |item: &Item| item.id.to_string();
            // each shape its own list: an arm around a row would name the
            // row's scope, and that is the third shape's whole point
            match self.shape {
                Shape::Plain => Either::First(configured(
                    for_each(self.items, id, move |item| line(item).element("tr")),
                    once,
                    spaced,
                )),
                Shape::Registers => Either::Second(Either::First(configured(
                    for_each(self.items, id, move |item| {
                        line(item).element("tr").key_context("line")
                    }),
                    once,
                    spaced,
                ))),
                Shape::Armed => Either::Second(Either::Second(configured(
                    for_each(self.items, id, move |item| {
                        Either::<Line, Line>::First(line(item))
                    }),
                    once,
                    spaced,
                ))),
            }
        }
    }

    fn configured<S, I, F>(list: ForEach<S, I, F>, once: bool, spaced: bool) -> ForEach<S, I, F> {
        let list = if once { list.once_per_key() } else { list };
        if spaced { list.spacing(4.0) } else { list }
    }

    fn page(once: bool, spaced: bool, shape: Shape, ids: &[usize]) -> Page {
        Page {
            items: State::new(Rc::new(items(ids))),
            once,
            spaced,
            shape,
            built: Rc::new(Cell::new(0)),
            marks: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    /// The operations of a keyed table, one per step, on a page's items.
    fn operate(page: &Page, step: usize) {
        let mut now = (*page.items.get()).clone();
        match step {
            0 => now.swap(1, 4),
            1 => {
                now.remove(2);
            }
            2 => now.extend(items(&[7, 8])),
            3 => now.reverse(),
            4 => {
                let moved = now.remove(0);
                now.push(moved);
            }
            5 => {
                // the last row to the front, the two before it gone: a
                // row from past the places this run has, found by key
                let last = now.pop().expect("rows to move");
                now.truncate(now.len() - 2);
                now.insert(0, last);
            }
            6 => now.truncate(2),
            7 => now = items(&[9, 10, 11]),
            _ => now.clear(),
        }
        page.items.set(Rc::new(now));
    }

    const STEPS: usize = 9;

    /// How many rows the closure builds in each frame of the operations:
    /// every item when the list builds every row, the keys that arrive
    /// when it builds once per key.
    const BUILT_EVERY: [usize; STEPS + 1] = [6, 6, 5, 7, 7, 7, 5, 2, 3, 0];
    const BUILT_ONCE: [usize; STEPS + 1] = [6, 0, 0, 2, 0, 0, 0, 0, 3, 0];

    /// The operations on a fresh runtime: every frame's patches with the
    /// bodies it ran and the rows it reused, and how many rows the closure
    /// built in each.
    fn frames(once: bool, spaced: bool, shape: Shape) -> (Vec<String>, Vec<usize>) {
        let page = page(once, spaced, shape, &[1, 2, 3, 4, 5, 6]);
        let runtime = Runtime::new();
        let mut seen = Vec::new();
        let mut built = Vec::new();
        for step in 0..=STEPS {
            if step > 0 {
                operate(&page, step - 1);
            }
            let _ = stats::take();
            let patches = runtime.dom_frame(&page, SIZE);
            let frame = stats::take();
            seen.push(format!(
                "{patches:?} ran {} reused {}",
                frame.entries_indexed, frame.diff_reused
            ));
            built.push(page.built.replace(0));
        }
        (seen, built)
    }

    /// A list that builds once per key shows what a list that builds every
    /// row shows, frame for frame — the same patches, the same bodies run —
    /// through a swap, a removal, an append, a reversal, a row moved to the
    /// end, the last row moved to the front past two that left, a
    /// truncation, a replacement and a clear, as a plain column and as a
    /// spaced one; but its closure runs for the keys that arrive and for
    /// no other.
    #[test]
    fn a_list_built_once_per_key_shows_what_building_every_row_shows() {
        for spaced in [false, true] {
            let (every, built_every) = frames(false, spaced, Shape::Plain);
            let (once, built_once) = frames(true, spaced, Shape::Plain);
            for (at, (was, now)) in every.iter().zip(&once).enumerate() {
                assert_eq!(was, now, "frame {at} (spaced {spaced})");
            }
            assert_eq!(
                built_every, BUILT_EVERY,
                "every item, every frame (spaced {spaced})"
            );
            assert_eq!(
                built_once, BUILT_ONCE,
                "the keys that arrive (spaced {spaced})"
            );
        }
    }

    /// The state a row's closure made anchors at the row's key, and the
    /// state its component's body made at the row's own scope: each lives
    /// while the key stays only because the walk keeps that scope alive,
    /// and a row kept without its closure keeps both as the steps into
    /// them did. The state of a component inside the row lives under the
    /// row's skip. All three are written after their rows were kept, and
    /// all three answer.
    #[test]
    fn the_state_a_kept_row_holds_stays_with_its_key() {
        INNER.with(|inner| inner.borrow_mut().clear());
        OWN.with(|own| own.borrow_mut().clear());
        let page = page(true, false, Shape::Plain, &[1, 2, 3]);
        let runtime = Runtime::new();
        let _ = runtime.dom_frame(&page, SIZE);
        let inner_of_2 = INNER.with(|inner| inner.borrow()[1]);
        let own_of_2 = OWN.with(|own| own.borrow()[1]);
        page.built.set(0);
        for step in [3, 4] {
            operate(&page, step);
            let _ = runtime.dom_frame(&page, SIZE);
        }
        assert_eq!(page.built.get(), 0, "both frames kept every row");
        page.marks.borrow()[&2].set(99);
        own_of_2.set(5);
        inner_of_2.set(7);
        let printed = runtime.render(&page);
        assert!(
            printed.contains("item 2 / 99 / own 5"),
            "the closure's and the row's state answered: {printed}"
        );
        assert!(
            printed.contains("taps 7"),
            "the inner component's state answered: {printed}"
        );
    }

    /// A row whose own read was written in the frame its list runs again
    /// is dirty: it runs, while the rows beside it are kept.
    #[test]
    fn a_kept_row_written_in_the_same_frame_runs() {
        let page = page(true, false, Shape::Plain, &[1, 2, 3, 4]);
        let runtime = Runtime::new();
        let _ = runtime.dom_frame(&page, SIZE);
        page.built.set(0);
        let mut now = (*page.items.get()).clone();
        now.swap(0, 3);
        now[1].label.set(Rc::from("written"));
        page.items.set(Rc::new(now));
        let _ = stats::take();
        let _ = runtime.dom_frame(&page, SIZE);
        assert_eq!(
            stats::take().entries_indexed,
            3,
            "the list, the written row and the component in it ran"
        );
        assert_eq!(
            page.built.get(),
            1,
            "the written row was built, and only it"
        );
        let printed = runtime.render(&page);
        assert!(
            printed.contains("written / 20"),
            "row 2 shows what was written: {printed}"
        );
    }

    /// A row's closure that files a registration with the list — a key
    /// context here — would lose it if its row were kept without it: the
    /// list builds every row, and the context stays declared.
    #[test]
    fn a_list_whose_rows_file_registrations_with_it_builds_every_row() {
        let page = page(true, false, Shape::Registers, &[1, 2, 3]);
        let runtime = Runtime::new();
        let _ = runtime.dom_frame(&page, SIZE);
        page.built.set(0);
        operate(&page, 3);
        let _ = runtime.dom_frame(&page, SIZE);
        assert_eq!(page.built.get(), 3, "every row built again");
        assert!(
            crate::reconciler::context_active("line", None),
            "the rows still declare their context"
        );
    }

    /// A row built as more than one boundary behind its key — here under
    /// an arm — is not a row the list keeps whole: it is built every time,
    /// and shows what it showed.
    #[test]
    fn a_row_behind_more_than_its_key_is_built_every_time() {
        let (every, _) = frames(false, false, Shape::Armed);
        let (once, built) = frames(true, false, Shape::Armed);
        assert_eq!(every, once);
        assert_eq!(built, BUILT_EVERY, "every item, every frame");
    }

    /// The printed tree of a list that builds once per key is the printed
    /// tree of one that builds every row: its kept rows print the lines
    /// the last run printed.
    #[test]
    fn a_printed_list_built_once_per_key_prints_what_building_every_row_prints() {
        let printed = |once: bool| {
            let page = page(once, false, Shape::Plain, &[1, 2, 3, 4, 5, 6]);
            let runtime = Runtime::new();
            let mut lines = vec![runtime.render(&page)];
            let mut built = vec![page.built.replace(0)];
            for step in 0..STEPS {
                operate(&page, step);
                lines.push(runtime.render(&page));
                built.push(page.built.replace(0));
            }
            (lines, built)
        };
        let (every, _) = printed(false);
        let (once, built) = printed(true);
        assert_eq!(every, once);
        assert_eq!(built, BUILT_ONCE, "the printing pass keeps rows too");
    }

    /// The shapes a list takes on [`Reshaped`].
    #[derive(Clone, Copy, PartialEq)]
    enum Stand {
        Column,
        Spaced,
        Strip,
    }

    /// A page whose list changes its shape as a state of the page moves:
    /// a plain column, a spaced one, a strip. Its rows are a stack of one
    /// component each.
    #[derive(Clone)]
    struct Reshaped {
        items: State<Rc<Vec<Item>>>,
        stand: State<Stand>,
        once: bool,
    }

    impl Component for Reshaped {
        fn body(self) -> impl View {
            let row = |item: &Item| {
                vstack(Line {
                    item: *item,
                    mark: State::new(item.id * 10),
                })
            };
            let stand = self.stand.get();
            let list = for_each(self.items, |item| item.id.to_string(), row);
            let list = configured(list, self.once, stand == Stand::Spaced);
            if stand == Stand::Strip {
                list.horizontal()
            } else {
                list
            }
        }
    }

    /// A row that stands in a stack of its own is no row a list keeps
    /// whole: its component sits inside a box the closure builds. A plain
    /// column's one row is such a stack, and the stack a spaced list or a
    /// strip puts its rows in has the same shape — so a list keeps rows
    /// only from a last run of its own shape. Moved from a column to a
    /// spaced column, to a strip and back, with one row and then two, it
    /// shows and prints what a list that builds every row shows and
    /// prints.
    #[test]
    fn a_list_that_changes_its_shape_keeps_no_row_of_the_other_shape() {
        use Stand::*;
        let run = |once: bool| {
            let page = Reshaped {
                items: State::new(Rc::new(items(&[1]))),
                stand: State::new(Column),
                once,
            };
            let (shown, printed) = (Runtime::new(), Runtime::new());
            let mut seen = Vec::new();
            let stands = [
                Column, Spaced, Column, Strip, Column, Column, Spaced, Strip, Column,
            ];
            for (step, stand) in stands.into_iter().enumerate() {
                if step == 5 {
                    page.items.set(Rc::new(items(&[1, 2])));
                }
                page.stand.set(stand);
                seen.push(format!("{:?}", shown.dom_frame(&page, SIZE)));
                seen.push(printed.render(&page));
            }
            seen
        };
        let (every, once) = (run(false), run(true));
        for (at, (was, now)) in every.iter().zip(&once).enumerate() {
            assert_eq!(
                was,
                now,
                "step {} ({})",
                at / 2,
                if at % 2 == 0 { "patches" } else { "print" }
            );
        }
    }

    /// A component inside a kept row whose state was written in the frame
    /// its list runs again is dirty, though its row is not: it runs after
    /// the list, as it would under a list that did not run — in a row that
    /// moved and in a row that kept its place alike.
    #[test]
    fn a_dirty_component_inside_a_kept_row_runs_in_the_frame_its_list_runs() {
        for once in [false, true] {
            INNER.with(|inner| inner.borrow_mut().clear());
            let page = page(once, false, Shape::Plain, &[1, 2, 3, 4, 5, 6]);
            let runtime = Runtime::new();
            let _ = runtime.dom_frame(&page, SIZE);
            let (moved, stayed) = INNER.with(|inner| (inner.borrow()[1], inner.borrow()[2]));
            // rows 2 and 5 trade places, row 3 keeps its own
            operate(&page, 0);
            moved.set(7);
            stayed.set(8);
            let patches = format!("{:?}", runtime.dom_frame(&page, SIZE));
            for taps in ["taps 7", "taps 8"] {
                assert!(
                    patches.contains(taps),
                    "the frame patched {taps:?} (once {once}): {patches}"
                );
            }
            let printed = runtime.render(&page);
            let both = printed.contains("taps 7") && printed.contains("taps 8");
            assert!(both, "the print shows both (once {once}): {printed}");
        }
    }
}
