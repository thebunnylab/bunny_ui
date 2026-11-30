//! `View` — the typed tree.
//!
//! There is no `AnyView` here: each view is a generic value (`VStack<C>` with
//! tuple children, `Button<L, F>` with the action in a field), dispatch is
//! static end to end and no `Rc` is born during render. Erasure
//! exists only at the borders of real dynamism — [`Erased`] (sheets,
//! `ViewModifier`), the effect queue and the per-site slots.
//!
//! `render_into` appends nodes to a [`NodeList`] (a tuple appends several,
//! `EmptyView`/`None` none) — the flattening SwiftUI's `@ViewBuilder`
//! does in codegen. The `NodeList` is opaque on purpose: the output
//! format is engine detail, and will change when it stops being headless.
//!
//! [`Erased`]: crate::erased::Erased

use motor::state::Context;
#[doc(hidden)]
pub use motor::state::Context as RenderContext;
use motor::view::RenderNode;

/// Zero, one or many views: what a container takes as its children. Every
/// [`View`] is a group of one; a tuple and a `Vec` of views are groups,
/// and so is the output of `for_each`.
///
/// A group has no node of its own, so it takes no modifier:
/// `(a, b).padding()` does not compile. Put the group in a stack, or in
/// [`tuple`], and the modifier goes on that.
///
/// Do not implement `Views` by hand: the render contract is internal and
/// changes together with the engine.
///
/// [`tuple`]: crate::views::tuple
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a view, nor a group of views",
    label = "a view or a group of views is expected here",
    note = "put many children in one tuple: `vstack((a, b, c))` — a tuple holds up to 12; nest tuples for more"
)]
pub trait Views: Clone + 'static {
    /// Appends this group's nodes to `out` (a tuple appends several,
    /// `EmptyView` and `None` append nothing that prints).
    #[doc(hidden)]
    fn render_into(&self, ctx: &Context, out: &mut NodeList);
}

/// SwiftUI's `View`: exactly one view. Your own views implement it with
/// `body`; the built-in views are views too.
///
/// ```ignore
/// #[derive(Clone, Copy)]
/// struct Counter {
///     count: State<i32>,
/// }
///
/// impl View for Counter {
///     fn body(self) -> impl View {
///         button(text!("Count: {}", self.count), move || self.count.add(1))
///     }
/// }
/// ```
///
/// (`var body: some View` → `fn body(self) -> impl View` —
/// return-position `impl Trait` in trait, stable since Rust 1.75. The
/// concrete type of the whole tree is known at compile time.)
///
/// The body takes `self` BY VALUE on purpose: closures capture the
/// fields they use (Rust 2021 disjoint capture) — `move ||
/// self.count.add(1)` just works, without the `let this = *self` the
/// `&self` form demanded. Views are cheap values (`State` is Copy); the
/// runtime clones before calling.
///
/// A body returns ONE view. To return several, put them in a stack. A
/// view takes modifiers; a group ([`Views`]) does not.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not one view",
    label = "exactly one view is expected here",
    note = "a tuple or a `Vec` is a group of views: put it in a stack — `vstack((a, b))`",
    note = "your own type becomes a view with `impl View for …` and its `fn body`"
)]
pub trait View: Clone + 'static {
    fn body(self) -> impl View;

    /// The framework's own keyed list stands behind a boundary whose
    /// rows are kept by key when it re-runs. Only that list says so.
    #[doc(hidden)]
    const KEYED_LIST: bool = false;

    /// What the boundary of this view renders: its body. The framework's
    /// keyed list answers a group here, for its rows are the boundary's
    /// own children.
    #[doc(hidden)]
    fn body_views(self) -> impl Views {
        self.body()
    }

    /// Appends this view's one node to `out`. A view with a `body` gets
    /// its boundary here; a built-in view writes its own node.
    #[doc(hidden)]
    fn render_node(&self, ctx: &Context, out: &mut NodeList) {
        render_component(self, ctx, out)
    }
}

/// Every view is a group of one.
impl<V: View> Views for V {
    #[inline]
    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        self.render_node(ctx, out)
    }
}

/// The body of a built-in view: it has none, and nothing calls it.
#[doc(hidden)]
#[derive(Clone)]
pub enum Never {}

impl View for Never {
    fn body(self) -> impl View {
        self
    }

    fn render_node(&self, _ctx: &Context, _out: &mut NodeList) {
        match *self {}
    }
}

/// What a built-in view answers for its body.
#[doc(hidden)]
pub fn never() -> Never {
    unreachable!("a built-in view renders its own node: its body is never called")
}

/// Writes the body of a built-in view inside its `impl View`.
#[doc(hidden)]
#[macro_export]
macro_rules! __no_body {
    () => {
        fn body(self) -> impl $crate::view::View {
            $crate::view::never()
        }
    };
}

/// Writes the `impl View` of a draft that `#[derive(Component)]` made: the
/// draft renders as the view it is a draft of, with no node and no scope
/// of its own.
#[doc(hidden)]
#[macro_export]
macro_rules! __draft_view {
    ($view:ty, $draft:ident => $made:expr) => {
        const KEYED_LIST: bool = <$view as $crate::view::View>::KEYED_LIST;

        fn body(self) -> impl $crate::view::View {
            $crate::view::never()
        }

        fn render_node(&self, ctx: &$crate::view::RenderContext, out: &mut $crate::view::NodeList) {
            let $draft = self;
            $crate::view::View::render_node(&$made, ctx, out)
        }
    };
}

/// The render output — opaque outside the crate (mutators are `pub(crate)`):
/// a view written outside gives its `body`, never its own nodes.
///
/// Carries the TWO outputs of the single body-eval per pass: the printed
/// tree (`RenderNode`) and the layout tree ([`LayoutNode`]) — evaluating the
/// body twice would duplicate identity anchors, so print and layout come
/// out together.
///
/// [`LayoutNode`]: crate::layout::LayoutNode
#[derive(Default)]
pub struct NodeList {
    nodes: Vec<RenderNode>,
    layout: Vec<crate::layout::LayoutNode>,
    /// How many layout nodes the list was told to expect before its
    /// first one arrived ([`NodeList::expect_layout`]) — zero when no
    /// one said.
    expected: usize,
}

thread_local! {
    /// The printed tree turns on and off per pass: printing is for people
    /// (tests, the incremental-vs-full oracle); the FRAME path
    /// (settle/layout/paint) turns it off and the lines are not even
    /// formatted — per-node suffix `format!` was real frame cost.
    static PRINT: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Does the current pass build the printed tree? Hot `format!` sites
/// check before formatting.
pub(crate) fn print_enabled() -> bool {
    PRINT.with(|print| print.get())
}

pub(crate) fn set_print(enabled: bool) {
    PRINT.with(|print| print.set(enabled));
}

/// A print node's label, for a view whose line never changes: on a
/// frame pass it is the empty string, which a `String` holds with no
/// allocation — a label nobody reads was a heap block per view per run.
pub(crate) fn print_label(label: &str) -> &str {
    if print_enabled() { label } else { "" }
}

/// A print node's line, made only when the tree is printed.
pub(crate) fn print_line(line: impl FnOnce() -> String) -> String {
    if print_enabled() { line() } else { String::new() }
}

/// Wraps a node where it stands: the node leaves its slot for `wrap`,
/// and what `wrap` makes takes the slot. A unit node holds the place
/// meanwhile; the list around it never shifts.
pub(crate) fn wrap_in_place(
    slot: &mut crate::layout::LayoutNode,
    wrap: impl FnOnce(crate::layout::LayoutNode) -> crate::layout::LayoutNode,
) {
    let node = std::mem::replace(slot, crate::layout::LayoutNode::Spacer);
    *slot = wrap(node);
}

/// A box of nothing: zero on both axes, no paint, no hit — what a
/// modifier wraps when the view below it has no geometry at all.
fn nothing_node() -> crate::layout::LayoutNode {
    crate::layout::LayoutNode::Stack {
        axis: crate::layout::Axis::Vertical,
        spacing: 0.0,
        align: crate::layout::CrossAlign::Start,
        children: Vec::new(),
        hints: Default::default(),
        action: None,
    }
}

impl NodeList {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push(&mut self, node: RenderNode) {
        // the printed tree is for people: a frame's pass prints nothing,
        // and a line kept for every node of the page was memory nobody
        // read — the retention built without print is rebuilt once when
        // a print is asked for
        if print_enabled() {
            self.nodes.push(node);
        }
    }

    pub(crate) fn push_layout(&mut self, node: crate::layout::LayoutNode) {
        self.room_for_first();
        self.layout.push(node);
    }

    /// Room for `more` layout nodes, made once — a list knows how many
    /// rows it is about to add, and a thousand pushes grew the list ten
    /// times, each growth a copy of every node before it.
    pub(crate) fn reserve_layout(&mut self, more: usize) {
        self.layout.reserve(more);
    }

    /// Says how many layout nodes are about to arrive — a tuple knows
    /// its arity — while the list has none and no room for one. The room
    /// is made when the first node arrives, for exactly that many: a body
    /// of five cells grew from four to eight, two allocations where one
    /// does, and a stack of one child held room for four. A child that
    /// adds nothing (`empty()`) makes no room at all. A count said inside
    /// another (a tuple first in a tuple) keeps the larger.
    pub(crate) fn expect_layout(&mut self, count: usize) {
        if self.layout.capacity() == 0 {
            self.expected = self.expected.max(count);
        }
    }

    /// The room the expected count asks for, made as the first node
    /// arrives. With no count said, the list grows as a list grows.
    fn room_for_first(&mut self) {
        if self.layout.capacity() == 0 && self.expected > 0 {
            self.layout.reserve_exact(self.expected);
        }
    }

    /// Wraps the last layout node (the one from the one view that just
    /// rendered) — the path of the layout modifiers (`.padding()`, frames).
    /// How many layout nodes are in hand — the MARK a modifier takes
    /// before its base renders, so it can tell what the base added
    /// from what a SIBLING left behind.
    pub(crate) fn layout_mark(&self) -> usize {
        self.layout.len()
    }

    /// Wraps what the base contributed since `mark`.
    ///
    /// The base is one view, so it left one node — or NONE at all
    /// (`empty()` has no geometry). The old reading was "wrap the last
    /// node", which in a stack reached PAST the base and stole the
    /// previous sibling's box. Now: nothing added means the modifier
    /// wraps a BOX OF NOTHING, which is how
    /// `empty().frame(w, h).background_color(c)` becomes a real painted
    /// box — SwiftUI's own answer, where the frame IS a view and
    /// `EmptyView` merely fills none of it. Bare `empty()` still
    /// contributes nothing to a stack: only a modifier mints the box.
    ///
    /// The node is wrapped where it stands ([`wrap_in_place`]), never
    /// removed from the list and inserted again: a row's every modifier
    /// does this.
    pub(crate) fn wrap_layout_from(
        &mut self,
        mark: usize,
        wrap: impl FnOnce(crate::layout::LayoutNode) -> crate::layout::LayoutNode,
    ) {
        wrap_in_place(self.base_from(mark), wrap);
    }

    /// The node the base contributed since `mark`, where it stands — or,
    /// when it left none, the box of nothing a modifier wraps, put in its
    /// place ([`NodeList::wrap_layout_from`]). A modifier that folds into
    /// the node itself — a hint or an action it carries, a padding over a
    /// padding — writes it here, and nothing moves.
    pub(crate) fn base_from(&mut self, mark: usize) -> &mut crate::layout::LayoutNode {
        if self.layout.len() <= mark {
            self.room_for_first();
            self.layout.push(nothing_node());
        }
        &mut self.layout[mark]
    }

    /// A retained boundary: enters as a reference (the marked line in the
    /// print, the reference node in the layout) and the final assembly
    /// expands against the reconciler.
    pub(crate) fn push_view_ref(
        &mut self,
        path: &std::rc::Rc<str>,
        slot: Option<std::rc::Rc<crate::reconciler::Slot>>,
    ) {
        // the marked line is what a PRINT expands; a frame's pass prints
        // nothing, and a line for each boundary of the page was a string
        // nobody read
        self.push(RenderNode::leaf(if print_enabled() {
            crate::reconciler::ref_line(path)
        } else {
            String::new()
        }));
        self.push_layout(crate::layout::LayoutNode::BoundaryRef {
            path: std::rc::Rc::clone(path),
            // the slot the decision already found, or the one a body
            // that just ran filed its entry under
            slot: slot.unwrap_or_else(|| crate::reconciler::slot_of(path)),
            hints: crate::layout::ElementHints::default(),
        });
    }

    pub(crate) fn last_mut(&mut self) -> Option<&mut RenderNode> {
        self.nodes.last_mut()
    }

    pub(crate) fn extend(&mut self, other: NodeList) {
        self.nodes.extend(other.nodes);
        self.layout.extend(other.layout);
    }

    pub(crate) fn into_nodes(self) -> Vec<RenderNode> {
        self.nodes
    }

    pub(crate) fn into_parts(self) -> (Vec<RenderNode>, Vec<crate::layout::LayoutNode>) {
        (self.nodes, self.layout)
    }

    pub(crate) fn take_layout(&mut self) -> Vec<crate::layout::LayoutNode> {
        std::mem::take(&mut self.layout)
    }

    /// The path of the root boundary, when the pass produced exactly ONE
    /// boundary at its root.
    pub(crate) fn root_boundary(&self) -> Option<&str> {
        match self.layout.as_slice() {
            [crate::layout::LayoutNode::Boundary { path, .. }] => Some(path),
            // a hinted root is not the bare boundary a stable frame
            // stands in for it — its hints would be lost
            [crate::layout::LayoutNode::BoundaryRef { path, hints, .. }] if hints.is_empty() => {
                Some(&**path)
            }
            _ => None,
        }
    }
}

// MARK: - Rendering a component without stacking its payload
//
// A body takes `self` BY VALUE, so the payload is copied once per
// level. That is the contract and it is fine. What is NOT fine is the
// copy being made in the frame of the RECURSION: a debug build gives
// every local its own slot for the whole function, live or not, so a
// copy named in `render_into` is stack that every descendant of that
// view pays for. A shell with a hundred `State`s and a tree twenty
// deep turns a few kilobytes into megabytes, and the thread runs out
// before a screen is even mounted.
//
// The cure is boring and it is all here: anything holding a copy of
// the payload gets its OWN frame, one that pops before the descent
// begins or opens after it ends. The payload is still copied — it is
// just never copied ON TOP of itself.

/// Runs a component's body from a BORROW.
///
/// The copy the body consumes lives in THIS frame, which pops the
/// moment the body hands its view back — before a single child
/// renders. Written at the call site instead, the same copy would
/// reserve its slot in the caller's frame for the whole subtree.
#[inline(never)]
fn run_body<T: View>(view: &T, ctx: &Context) -> impl Views {
    motor::state::with_environment(ctx, || {
        crate::diagnostics::body(std::any::type_name::<T>(), || view.clone().body_views())
    })
}

/// Files the finished body under its identity, and puts the reference
/// to it in the parent's list — holding the slot the entry was just
/// filed with, which no search has to find again.
///
/// Everything here runs AFTER the descent and needs a slot for nothing
/// during it — including the second copy of the payload, the one the
/// retention keeps so a skipped view can answer from cache.
#[inline(never)]
fn retain_entry<T: View>(
    view: &T,
    ctx: &Context,
    path: &std::rc::Rc<str>,
    retained: bool,
    body: NodeList,
    out: &mut NodeList,
) {
    let (print_children, layout_children) = body.into_parts();
    // the name is the print's, and only a print reads it: a frame's pass
    // keeps none — a retention built without print is rebuilt before
    // anything prints it ([`crate::runtime::Runtime::render`])
    let name = if print_enabled() { short_type_name::<T>() } else { "" };
    let slot = crate::reconciler::finish_entry(
        path,
        retained,
        crate::erased::erased_from(view),
        ctx.clone(),
        RenderNode::branch(print_label(name), print_children),
        crate::layout::LayoutNode::Boundary {
            path: std::rc::Rc::clone(path),
            children: layout_children,
            quiet: Default::default(),
        },
    );
    out.push_view_ref(path, Some(slot));
}

/// The same tail, for a render with no pass around it: nothing is
/// retained, so the two lists go straight out.
///
/// It earns its own frame for a second reason. A debug frame reserves
/// room for the locals of every BRANCH, taken or not, so this one was
/// costing the retained path too — on every level.
#[inline(never)]
fn close_loose<T: View>(body: NodeList, out: &mut NodeList) {
    let (print_children, layout_children) = body.into_parts();
    out.push(RenderNode::branch(print_label(short_type_name::<T>()), print_children));
    out.push_layout(crate::layout::LayoutNode::Boundary {
        path: std::rc::Rc::from(short_type_name::<T>()),
        children: layout_children,
        quiet: Default::default(),
    });
}

/// The boundary of a view with a body: its identity, the decision to run
/// the body or answer from the retention, and the entry it files.
fn render_component<T: View>(this: &T, ctx: &Context, out: &mut NodeList) {
    // The frame covers the body construction AND the descent: every
    // `State::new` fired by the children's constructors anchors to this identity.
    let _frame = motor::identity::enter_view(short_type_name::<T>());

    // The decision is made on the cursor's own path, borrowed: a
    // boundary the page retains hands back the one copy of its path
    // it already holds, and a boundary that is skipped costs no copy
    // at all — a thousand kept rows are a thousand lookups, not a
    // thousand strings.
    enum Road {
        Loose,
        Skip(std::rc::Rc<str>, std::rc::Rc<crate::reconciler::Slot>),
        /// The body runs: the path, and whether the retention held
        /// the boundary — a fresh mount has no last entry to replace.
        Run(std::rc::Rc<str>, bool),
    }
    let road = motor::identity::with_current_view_path(|path| match path {
        None => Road::Loose,
        Some(path) => match crate::reconciler::decide_at(path) {
            (crate::reconciler::Decision::Skip, Some((key, slot))) => Road::Skip(key, slot),
            (_, Some((key, _))) => Road::Run(key, true),
            (_, None) => Road::Run(std::rc::Rc::from(path), false),
        },
    });
    let (path, retained) = match road {
        // No active pass (render outside the Runtime): direct path, no
        // retention — the pre-reconciler behavior.
        Road::Loose => {
            let mut body = NodeList::new();
            run_body(this, ctx).render_into(ctx, &mut body);
            close_loose::<T>(body, out);
            return;
        }
        // A clean, retained boundary, outside any re-running body: the
        // body does NOT run — a reference goes out and the cache answers for it.
        Road::Skip(path, slot) => {
            motor::identity::mark_skipped(&path);
            out.push_view_ref(&path, Some(slot));
            return;
        }
        Road::Run(path, retained) => (path, retained),
    };

    // The body will run: this view's old reads drop (the new set is
    // whatever this body registers) and the effects it pushes
    // belong to the new entry.
    motor::identity::mark_reran(&path);
    motor::identity::begin_view_reads(&path);
    crate::reconciler::begin_entry(&path, T::KEYED_LIST);
    let mut body = NodeList::new();
    run_body(this, ctx).render_into(ctx, &mut body);
    retain_entry(this, ctx, &path, retained, body, out);
}

/// SwiftUI's `_ConditionalContent` — the `if/else` of a `@ViewBuilder`.
/// Each branch is one view, so the `Either` is one view and takes a modifier. For `match` with more arms,
/// use [`OneOf3`]…[`OneOf8`].
///
/// [`OneOf3`]: crate::one_of::OneOf3
/// [`OneOf8`]: crate::one_of::OneOf8
#[derive(Clone)]
pub enum Either<A, B> {
    First(A),
    Second(B),
}

impl<A: View, B: View> View for Either<A, B> {
    crate::__no_body!();

    fn render_node(&self, ctx: &Context, out: &mut NodeList) {
        // The arm joins the identity: switching branches unmounts what the
        // other branch mounted (state of views under the arm dies with it).
        match self {
            Either::First(view) => {
                let _frame = motor::identity::enter("@First");
                view.render_into(ctx, out);
            }
            Either::Second(view) => {
                let _frame = motor::identity::enter("@Second");
                view.render_into(ctx, out);
            }
        }
    }
}

/// SwiftUI's optional-view handling: `country.flag.map { … }` renders the
/// content when the optional has a value, nothing when it doesn't — zero
/// nodes, so the previous sibling's `└─` connector does not shift (the
/// engine's conditional `Vec` left no placeholder either).
///
/// An optional view is ONE view, the way SwiftUI's `Optional` is: a body
/// may answer `self.title.map(text)`, and the view it is shows the title
/// or nothing. A modifier on it does what it does on [`empty`]: with
/// nothing inside, it wraps a box of nothing.
///
/// The view inside is one view, not a group: write
/// `flag.then(|| vstack((a, b)))`, not `flag.then(|| (a, b))`.
///
/// [`empty`]: crate::views::empty
impl<V: View> View for Option<V> {
    crate::__no_body!();

    fn render_node(&self, ctx: &Context, out: &mut NodeList) {
        if let Some(view) = self {
            view.render_node(ctx, out);
        }
    }
}

/// A `Vec` of views flattens into its parent the way a tuple does — the
/// answer to a list whose length the source cannot spell, and to the
/// twelfth tuple running out.
///
/// ```ignore
/// vstack(rows.into_iter().map(card).collect::<Vec<_>>())
/// ```
///
/// Identity is POSITIONAL, exactly as in a tuple: item `i` owns `#i`.
/// That is the honest reading of a bare `Vec` — it carries no names —
/// but it means an insertion in the middle re-associates every state
/// below it with a different item. Where the items have identities of
/// their own (rows of a table, a list that reorders), use
/// [`crate::views::for_each`] and its `id` closure: that is what keeps a
/// row's state, its animation and its caret with the row.
impl<C: Views> Views for Vec<C> {
    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        out.expect_layout(self.len());
        for (position, view) in self.iter().enumerate() {
            let _frame = motor::identity::enter(position_segment(position));
            view.render_into(ctx, out);
        }
    }
}

/// The zero-child tuple is a fragment, just like every non-empty tuple.
/// Blank stack macros retain their container without inventing a child node.
impl Views for () {
    fn render_into(&self, _ctx: &Context, _out: &mut NodeList) {}
}

/// A tuple chunk's children, with an index shared across generated chunks.
/// This is public only because exported stack macros instantiate it downstream.
#[doc(hidden)]
pub trait TupleChildren: Clone + 'static {
    fn render_children(&self, ctx: &Context, out: &mut NodeList, position: &mut usize);
}

/// Two compile-time child chunks, flattened without an extra layout or identity node.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct JoinedChildren<A, B>(A, B);

impl<A, B> JoinedChildren<A, B> {
    pub const fn new(first: A, rest: B) -> Self {
        Self(first, rest)
    }
}

impl<A: TupleChildren, B: TupleChildren> TupleChildren for JoinedChildren<A, B> {
    fn render_children(&self, ctx: &Context, out: &mut NodeList, position: &mut usize) {
        self.0.render_children(ctx, out, position);
        self.1.render_children(ctx, out, position);
    }
}

impl<A: TupleChildren, B: TupleChildren> Views for JoinedChildren<A, B> {
    fn render_into(&self, ctx: &Context, out: &mut NodeList) {
        self.render_children(ctx, out, &mut 0);
    }
}

/// SwiftUI's `TupleView` — the implicit container of a multi-statement
/// `@ViewBuilder` block, flattened into the parent's children.
macro_rules! tuple_view {
    ($($name:ident),+) => {
        #[allow(non_snake_case)]
        impl<$($name: Views),+> TupleChildren for ($($name,)+) {
            fn render_children(&self, ctx: &Context, out: &mut NodeList, position: &mut usize) {
                let ($(ref $name,)+) = *self;
                // The index belongs to the flat child list, even across macro
                // chunks. An empty Option still owns its structural slot.
                const ARITY: usize = [$(stringify!($name)),+].len();
                out.expect_layout(ARITY);
                $(
                    {
                        let _frame = motor::identity::enter(position_segment(*position));
                        $name.render_into(ctx, out);
                        *position += 1;
                    }
                )+
            }
        }

        impl<$($name: Views),+> Views for ($($name,)+) {
            fn render_into(&self, ctx: &Context, out: &mut NodeList) {
                self.render_children(ctx, out, &mut 0);
            }
        }
    };
}

tuple_view!(A);
tuple_view!(A, B);
tuple_view!(A, B, C);
tuple_view!(A, B, C, D);
tuple_view!(A, B, C, D, E);
tuple_view!(A, B, C, D, E, F);
tuple_view!(A, B, C, D, E, F, G);
tuple_view!(A, B, C, D, E, F, G, H);
tuple_view!(A, B, C, D, E, F, G, H, I);
tuple_view!(A, B, C, D, E, F, G, H, I, J);
tuple_view!(A, B, C, D, E, F, G, H, I, J, K);
tuple_view!(A, B, C, D, E, F, G, H, I, J, K, L);

pub(crate) fn short_type_name<T: ?Sized>() -> &'static str {
    let full = std::any::type_name::<T>();
    // generics: `path::DetailRow<bunny_ui::views::Text>` → `DetailRow`
    let base = full.split('<').next().unwrap_or(full);
    // the last `::` ends at the last `:` — a type's path never holds one
    // alone — so a byte search finds it. Every boundary the walk meets
    // names itself here, a thousand kept rows included, and the search
    // for the two-byte pattern built a searcher each time
    base.rfind(':').map_or(base, |at| &base[at + 1..])
}

/// The identity segment of a tuple position — a static word for the
/// positions a body has, so a step down a tuple allocates nothing.
pub(crate) fn position_segment(position: usize) -> std::borrow::Cow<'static, str> {
    const POSITIONS: [&str; 32] = [
        "#0", "#1", "#2", "#3", "#4", "#5", "#6", "#7", "#8", "#9", "#10", "#11", "#12", "#13", "#14",
        "#15", "#16", "#17", "#18", "#19", "#20", "#21", "#22", "#23", "#24", "#25", "#26", "#27",
        "#28", "#29", "#30", "#31",
    ];
    match POSITIONS.get(position) {
        Some(word) => std::borrow::Cow::Borrowed(word),
        None => std::borrow::Cow::Owned(format!("#{position}")),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use motor::state::State;

    use crate::state_ext::StateExt as _;

    use crate::layout::{Proposal, Size};
    use crate::runtime::Runtime;
    use crate::views::{text, vstack};

    use super::*;

    thread_local! {
        static BASE: Cell<usize> = const { Cell::new(0) };
        static DEEPEST: Cell<usize> = const { Cell::new(usize::MAX) };
    }

    /// Where this frame sits. A LOCAL, kept opaque — `&0u8` is a
    /// promoted constant and lives in the binary, never on the stack.
    #[inline(never)]
    fn here() -> usize {
        let anchor = 0u8;
        std::hint::black_box(&anchor) as *const u8 as usize
    }

    #[inline(never)]
    fn mark() {
        let now = here();
        DEEPEST.with(|deepest| deepest.set(deepest.get().min(now)));
    }

    #[derive(Clone, Copy)]
    struct Payload<const N: usize> {
        states: [State<u64>; N],
    }

    impl<const N: usize> Payload<N> {
        fn new() -> Payload<N> {
            Payload { states: [(); N].map(|_| State::new(0u64)) }
        }

        /// A read, so the payload is not weight the compiler may drop.
        fn sum(&self) -> u64 {
            self.states.iter().map(|state| state.get()).sum()
        }
    }

    /// One level of a tree that carries its whole payload BY VALUE —
    /// the shape an app's shell has when every screen hangs off it.
    #[derive(Clone, Copy)]
    struct Level<const N: usize> {
        payload: Payload<N>,
        left: usize,
    }

    impl<const N: usize> View for Level<N> {
        fn body(self) -> impl View {
            mark();
            let deeper =
                (self.left > 0).then(|| Level { payload: self.payload, left: self.left - 1 });
            vstack((text(format!("level {} of {}", self.left, self.payload.sum())), deeper))
        }
    }

    /// Stack bytes ONE level of the recursion costs, for a payload of
    /// `N` states. A stack overflow aborts the process, so the number
    /// is the high-water mark and never "did it survive".
    fn per_level<const N: usize>(depth: usize) -> usize {
        // its own thread: a generous stack, and the identity arenas are
        // thread-local, so a measurement never reads another's world
        std::thread::Builder::new()
            .stack_size(256 * 1024 * 1024)
            .spawn(move || {
                let runtime = Runtime::new();
                let root = Level { payload: Payload::<N>::new(), left: depth };
                let base = here();
                BASE.with(|cell| cell.set(base));
                DEEPEST.with(|cell| cell.set(base));
                let _ = runtime
                    .settled_layout(&root, Proposal::exact(Size { width: 900.0, height: 700.0 }));
                let deepest = DEEPEST.with(|cell| cell.get());
                (base - deepest) / depth
            })
            .expect("a thread for the probe")
            .join()
            .expect("the probe finished")
    }

    /// A tuple says its arity, and the list makes room for exactly that
    /// many as the first node arrives: five cells take five slots, once.
    /// A tuple of one child that adds nothing makes no room at all; a
    /// tuple first inside a tuple keeps the larger count and grows past
    /// it like any list; a `Vec` of views says its length the same way.
    #[test]
    fn a_tuple_makes_room_for_its_arity_when_its_first_node_arrives() {
        let ctx = Context::default();
        let room = |view: &dyn Fn(&mut NodeList)| {
            let mut out = NodeList::new();
            view(&mut out);
            (out.layout.len(), out.layout.capacity())
        };
        assert_eq!(room(&|out| (text("a"), text("b"), text("c"), text("d"), text("e")).render_into(&ctx, out)), (5, 5));
        assert_eq!(room(&|out| (text("a"),).render_into(&ctx, out)), (1, 1));
        assert_eq!(room(&|out| (crate::views::empty(),).render_into(&ctx, out)), (0, 0), "nothing arrived: no room made");
        let (len, capacity) = room(&|out| ((text("a"), text("b")), text("c"), text("d"), text("e")).render_into(&ctx, out));
        assert_eq!(len, 5);
        assert!(capacity >= 5, "a tuple inside a tuple grows past the count it kept: {capacity}");
        assert_eq!(room(&|out| vec![text("a"), text("b"), text("c")].render_into(&ctx, out)), (3, 3));
    }

    /// A modifier that folds into the node its base left writes it where
    /// it stands, and the tree is the one a wrap made: the outer hint wins
    /// a word both say, over a text, a hint, a style or a box of nothing;
    /// paddings add; a style merges into a style that wears nothing of its
    /// own and nests around one that does; a sibling the base did not
    /// leave is never touched.
    #[test]
    fn a_fold_writes_the_node_where_it_stands() {
        use crate::ext::ViewExt as _;
        use crate::layout::{Edges, LayoutNode};
        let ctx = Context::default();
        let tree = |view: &dyn Fn(&mut NodeList)| {
            let mut out = NodeList::new();
            view(&mut out);
            out.take_layout()
        };
        let words = |hints: &crate::layout::ElementHints| {
            let dom_id = hints.address.as_ref().and_then(|address| address.dom_id.as_deref());
            [hints.tag.as_deref(), hints.class.as_deref(), dom_id].map(|word| word.map(str::to_string))
        };
        let said = |words: [Option<&str>; 3]| words.map(|word| word.map(str::to_string));

        let text_hinted = tree(&|out| {
            text("a").element("td").css_class("x").element("th").render_into(&ctx, out)
        });
        let [LayoutNode::Text { hints, .. }] = text_hinted.as_slice() else {
            panic!("one text: {text_hinted:#?}");
        };
        assert_eq!(words(hints), said([Some("th"), Some("x"), None]));

        let nothing = tree(&|out| crate::views::empty().element("td").render_into(&ctx, out));
        let [LayoutNode::Stack { children, hints, .. }] = nothing.as_slice() else {
            panic!("a box of nothing: {nothing:#?}");
        };
        assert!(children.is_empty());
        assert_eq!(words(hints), said([Some("td"), None, None]));

        let hinted = tree(&|out| {
            text("a").frame_width(10.0).element("td").css_class("x").element_id("i").css_class("y").render_into(&ctx, out)
        });
        let [LayoutNode::Hinted { tag, class, dom_id, child, .. }] = hinted.as_slice() else {
            panic!("one hint around the frame: {hinted:#?}");
        };
        assert!(matches!(**child, LayoutNode::Frame { .. }), "{hinted:#?}");
        assert_eq!(
            [tag, class, dom_id].map(|word| word.as_deref().map(str::to_string)),
            said([Some("td"), Some("y"), Some("i")])
        );

        let padded = tree(&|out| {
            text("a")
                .padding_edge(motor::views::Edge::Top, 3.0)
                .padding_edge(motor::views::Edge::Bottom, 5.0)
                .padding_length(1.0)
                .render_into(&ctx, out)
        });
        let [LayoutNode::Padding { edges, child }] = padded.as_slice() else {
            panic!("one padding: {padded:#?}");
        };
        assert_eq!(*edges, Edges { top: 4.0, bottom: 6.0, leading: 1.0, trailing: 1.0 });
        assert!(matches!(**child, LayoutNode::Text { .. }));

        let (ink, paper) = (crate::layout::Color::hex(0x336699), crate::layout::Color::hex(0x112233));
        let styled = tree(&|out| text("a").foreground_color(ink).background_color(paper).render_into(&ctx, out));
        let [LayoutNode::Styled { props, child, .. }] = styled.as_slice() else {
            panic!("one style: {styled:#?}");
        };
        assert_eq!((props.foreground, props.background), (Some(ink), Some(paper)));
        assert!(matches!(**child, LayoutNode::Text { .. }));

        // a style that wears a hint takes the next hint, and nests the
        // next style around it
        let worn = tree(&|out| {
            text("a").background_color(paper).css_class("x").foreground_color(ink).render_into(&ctx, out)
        });
        let [LayoutNode::Styled { props: outer, child, hints: none, .. }] = worn.as_slice() else {
            panic!("a style around a style: {worn:#?}");
        };
        let LayoutNode::Styled { props: inner, hints, .. } = &**child else {
            panic!("a style around a style: {worn:#?}");
        };
        assert!(none.is_empty());
        assert_eq!((outer.foreground, outer.background), (Some(ink), None));
        assert_eq!((inner.foreground, inner.background), (None, Some(paper)));
        assert_eq!(words(hints), said([None, Some("x"), None]));

        let siblings = tree(&|out| (text("a"), text("b").element("td")).render_into(&ctx, out));
        let [LayoutNode::Text { hints: first, .. }, LayoutNode::Text { hints: second, .. }] = siblings.as_slice()
        else {
            panic!("two texts: {siblings:#?}");
        };
        assert!(first.is_empty(), "the sibling before the base is not the base's");
        assert_eq!(words(second), said([Some("td"), None, None]));
    }

    /// How many times a component's payload is re-materialized per
    /// level of the render recursion.
    ///
    /// A body takes `self` BY VALUE, so ONE copy per level is the
    /// contract: the view a body returns holds the children it built,
    /// and those children carry what they were given. Every copy above
    /// that is accident, and accident is what puts a ceiling on how
    /// deep a tree with a fat shell may go — a debug frame reserves
    /// room for every local it declares, live or not, so anything the
    /// recursive frame names is stack that every descendant pays for.
    ///
    /// Measured as a DIFFERENCE between two payload sizes, which
    /// cancels the framework's own fixed cost per level and most of
    /// what the machine and the compiler contribute. The bound sits
    /// between what this pass costs (2.1) and what a single copy
    /// coming back costs (3.2), so it catches one — and it is not a
    /// number to tune: a release build elides the copies and answers
    /// near zero, which passes.
    #[test]
    fn a_payload_is_not_re_materialized_all_the_way_down() {
        const DEPTH: usize = 40;
        let slim = per_level::<50>(DEPTH);
        let fat = per_level::<150>(DEPTH);
        let added = size_of::<Payload<150>>() - size_of::<Payload<50>>();
        let copies = fat.saturating_sub(slim) as f64 / added as f64;
        assert!(
            copies <= 3.0,
            "a payload is copied {copies:.2}× per level \
             (slim {slim} B, fat {fat} B, {added} B of payload apart) — \
             a copy of `self` is being named in the recursive frame again",
        );
    }

    /// A boundary's name is its type's last path segment before the
    /// generics — the identity segment every retained path is spelled
    /// with, so the byte search must name each type as the reading by
    /// `::` always did: plain, generic, nested, a closure, a tuple, a
    /// primitive, a reference and a trait object.
    #[test]
    fn a_boundary_is_named_as_the_path_reading_named_it() {
        fn by_path<T: ?Sized>() -> &'static str {
            let full = std::any::type_name::<T>();
            let base = full.split('<').next().unwrap_or(full);
            base.rsplit("::").next().unwrap_or(base)
        }
        fn check<T: ?Sized>() {
            assert_eq!(short_type_name::<T>(), by_path::<T>(), "{}", std::any::type_name::<T>());
        }
        let closure = || 1u8;
        fn named<T>(_: &T) -> (&'static str, &'static str) {
            (short_type_name::<T>(), by_path::<T>())
        }
        check::<Runtime>();
        check::<State<Vec<Option<String>>>>();
        check::<crate::views::ForEach<Vec<u8>, fn(&u8) -> String, fn(&u8) -> crate::views::Text>>();
        check::<(Runtime, crate::layout::Size)>();
        check::<u64>();
        check::<&'static str>();
        check::<dyn Fn(u8) -> u8>();
        check::<[Size; 3]>();
        let (short, path) = named(&closure);
        assert_eq!(short, path, "a closure");
        assert_eq!(short_type_name::<Runtime>(), "Runtime");
        assert_eq!(short_type_name::<State<Vec<u8>>>(), "State");
    }
}
