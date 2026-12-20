//! The ONE-line text editing model — headless by decision.
//!
//! The app owns the STRING (via `Binding<String>`); the framework owns
//! the caret and the selection. The internal indices are BYTE offsets
//! always on a `char` boundary; the IME boundary speaks UTF-16 — the
//! conversion lives here, ONCE, instead of copied into every handmade
//! field. Default horizontal movement and unselected deletion use extended
//! grapheme clusters; explicit native ranges and composition stay scalar-aligned.

pub use crate::text_geometry::CaretAffinity;

/// A field's caret + selection anchor, per identity. `caret` is the
/// active point; `anchor` marks the other side of the selection (None =
/// no selection); `marked` is the live IME composition (underlined, not
/// yet committed). Byte offsets; values outside the text clamp on
/// apply.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct CaretState {
    pub caret: usize,
    /// The logical side whose native position draws the insertion point.
    pub affinity: CaretAffinity,
    pub anchor: Option<usize>,
    pub marked: Option<(usize, usize)>,
}

impl CaretState {
    /// The normalized selection `[start, end)` — `None` = collapsed.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        if anchor == self.caret {
            return None;
        }
        Some((anchor.min(self.caret), anchor.max(self.caret)))
    }
}

/// What keyboard and IME ask of a field. `bool` = extend the selection
/// (shift held). `Read`/`Copy`/`Cut` return text through the output of
/// [`apply`] — the clipboard and platform-synchronization bridge.
#[derive(Clone, PartialEq, Debug)]
pub enum EditCommand {
    Insert(String),
    Backspace,
    Delete,
    Left(bool),
    Right(bool),
    WordLeft(bool),
    WordRight(bool),
    /// Start/end of the current logical line, preserving newline boundaries.
    LineStart(bool),
    LineEnd(bool),
    Home(bool),
    End(bool),
    SelectAll,
    /// The break key. Only a MANY-line field takes it; a one-line one
    /// declines and the app's bindings hear the stroke, so `⌘↵` keeps
    /// meaning what the app says.
    ///
    /// This one and the two below are resolved by the RUNTIME, not
    /// here: a visual line is geometry, and this model is headless.
    Newline,
    Up(bool),
    Down(bool),
    /// The field's OWN key, offered to `.on_submit` before anyone
    /// else: the bare break in a one-line field, `⌘↵` in a field of
    /// many. It is not an edit — the text never moves — so the
    /// model below answers nothing and the field's own closure runs
    /// the app's handler.
    Submit,
    /// Reads the whole text without mutating (IME synchronization uses it).
    Read,
    /// Returns the selection without mutating (`None` = collapsed).
    Copy,
    /// Returns the selection and removes it.
    Cut,
    /// IME composition: replaces the marked range (or the selection) with
    /// the composing text and keeps it MARKED (underlined, not
    /// committed). `caret_utf16` = (location, length) INSIDE the marked
    /// text — the platform's vocabulary.
    SetMarked {
        text: String,
        caret_utf16: (usize, usize),
    },
    /// Ends the composition, committing the marked text as it stands.
    Unmark,
    /// The input system placed the selection: `utf16` = (location,
    /// length) over the WHOLE text, in UTF-16 — the platform's
    /// vocabulary (UIKit's `setSelectedTextRange:`, the range a keyboard
    /// is about to replace). The anchor lands at the start and the caret
    /// at the end; a zero length is a caret alone. Like any move, it
    /// commits a live composition as it stands.
    SetSelection {
        utf16: (usize, usize),
    },
}

/// The previous char boundary (or 0).
pub(crate) fn previous_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    loop {
        if index == 0 {
            return 0;
        }
        index -= 1;
        if text.is_char_boundary(index) {
            return index;
        }
    }
}

/// The next char boundary (or the end).
fn next_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    loop {
        if index >= text.len() {
            return text.len();
        }
        index += 1;
        if text.is_char_boundary(index) {
            return index;
        }
    }
}

pub(crate) fn clamp_to_boundary(text: &str, index: usize) -> usize {
    let index = index.min(text.len());
    if text.is_char_boundary(index) {
        index
    } else {
        previous_boundary(text, index)
    }
}

/// Clamps a retained index against the current text — the stamp uses it.
pub(crate) fn clamp_index(text: &str, index: usize) -> usize {
    clamp_to_boundary(text, index)
}

/// Word movement shares the field's double-click character classes.
fn word_boundary(text: &str, index: usize, right: bool) -> usize {
    let mut index = clamp_to_boundary(text, index);
    let mut run = None;
    loop {
        let next = if right {
            next_boundary(text, index)
        } else {
            previous_boundary(text, index)
        };
        if next == index {
            return index;
        }
        let ch = if right {
            text[index..next].chars().next()
        } else {
            text[next..index].chars().next()
        };
        let Some(ch) = ch else { return index };
        let kind = if ch.is_whitespace() {
            0
        } else if ch.is_alphanumeric() || ch == '_' {
            2
        } else {
            1
        };
        if let Some(wanted) = run {
            if wanted != kind {
                return index;
            }
        } else if kind != 0 {
            run = Some(kind);
        }
        index = next;
    }
}

/// What a second click takes: the run of same-kind chars around a byte
/// index. Three kinds, and the one BEHIND the index wins a tie — so a
/// press at the end of a word takes the word, and a press at its start
/// takes it too.
pub(crate) fn word_around(text: &str, index: usize) -> (usize, usize) {
    // words beat punctuation beats blanks: a double click would rather
    // hand you `name` than the comma or the gap beside it
    let kind = |c: char| {
        if c.is_alphanumeric() || c == '_' {
            2
        } else if c.is_whitespace() {
            0
        } else {
            1
        }
    };
    let index = clamp_to_boundary(text, index);
    let behind = text[..index].chars().next_back().map(kind);
    let ahead = text[index..].chars().next().map(kind);
    let want = match (behind, ahead) {
        (Some(behind), Some(ahead)) => behind.max(ahead),
        (Some(behind), None) => behind,
        (None, Some(ahead)) => ahead,
        // an empty field has no word under anything
        (None, None) => return (0, 0),
    };
    let mut start = index;
    for (offset, c) in text[..index].char_indices().rev() {
        if kind(c) != want {
            break;
        }
        start = offset;
    }
    let mut end = index;
    for (offset, c) in text[index..].char_indices() {
        if kind(c) != want {
            break;
        }
        end = index + offset + c.len_utf8();
    }
    (start, end)
}

/// Boundaries exposed to the crate (the layout's ellipsis walks them).
pub(crate) fn boundary_after(text: &str, index: usize) -> usize {
    next_boundary(text, index)
}

pub(crate) fn boundary_before(text: &str, index: usize) -> usize {
    previous_boundary(text, index)
}

/// The caret, the anchor and a live composition, held inside `text`: the
/// app may have swapped the string from outside since they were set.
pub(crate) fn clamp_state(text: &str, state: &mut CaretState) {
    state.caret = clamp_to_boundary(text, state.caret);
    if let Some(anchor) = state.anchor {
        state.anchor = Some(clamp_to_boundary(text, anchor));
    }
    if let Some((start, end)) = state.marked {
        let start = clamp_to_boundary(text, start);
        let end = clamp_to_boundary(text, end);
        state.marked = (start < end).then_some((start, end));
    }
}

/// Applies a command to the (text, caret) pair — the ONLY mutation door.
/// State outside the text (the app swapped the string from outside)
/// clamps here. The output is the text `Read`/`Copy`/`Cut` extract.
pub fn apply(text: &mut String, state: &mut CaretState, command: EditCommand) -> Option<String> {
    clamp_state(text, state);
    match &command {
        EditCommand::Read
        | EditCommand::Copy
        | EditCommand::Unmark
        | EditCommand::Submit
        | EditCommand::Newline
        | EditCommand::Up(_)
        | EditCommand::Down(_) => (),
        EditCommand::Insert(_)
        | EditCommand::Right(_)
        | EditCommand::WordRight(_)
        | EditCommand::LineEnd(_)
        | EditCommand::End(_)
        | EditCommand::SelectAll
        | EditCommand::SetMarked { .. } => state.affinity = CaretAffinity::Upstream,
        _ => state.affinity = CaretAffinity::Downstream,
    }

    // any command that is not composition or reading ends the live
    // composition (commits it as it stands) before acting — except
    // Insert, which is the composition's COMMIT
    if state.marked.is_some()
        && !matches!(
            command,
            EditCommand::Read
                | EditCommand::Copy
                | EditCommand::Insert(_)
                | EditCommand::SetMarked { .. }
        )
    {
        state.marked = None;
    }

    // editing over a selection removes the selection first
    let remove_selection = |text: &mut String, state: &mut CaretState| {
        if let Some((start, end)) = state.selection() {
            text.replace_range(start..end, "");
            state.caret = start;
            state.anchor = None;
            true
        } else {
            state.anchor = None;
            false
        }
    };

    // movement: with shift, the anchor arms at the current point and
    // stays; without shift, a live selection collapses to the move's edge
    let moved = |state: &mut CaretState, select: bool, target: usize, collapse: usize| {
        if select {
            if state.anchor.is_none() {
                state.anchor = Some(state.caret);
            }
            state.caret = target;
        } else if state.selection().is_some() {
            state.caret = collapse;
            state.anchor = None;
        } else {
            state.caret = target;
            state.anchor = None;
        }
    };

    match command {
        EditCommand::Insert(insertion) => {
            // the composition's commit: the final text replaces the marked one
            if let Some((start, end)) = state.marked.take() {
                text.replace_range(start..end, &insertion);
                state.caret = start + insertion.len();
                state.anchor = None;
            } else {
                remove_selection(text, state);
                text.insert_str(state.caret, &insertion);
                state.caret += insertion.len();
            }
        }
        EditCommand::SetMarked {
            text: composition,
            caret_utf16,
        } => {
            let (start, end) = state
                .marked
                .or(state.selection())
                .unwrap_or((state.caret, state.caret));
            text.replace_range(start..end, &composition);
            state.anchor = None;
            if composition.is_empty() {
                // an emptied composition = canceled
                state.marked = None;
                state.caret = start;
            } else {
                state.marked = Some((start, start + composition.len()));
                let (location, length) = caret_utf16;
                state.caret = start + utf16_to_byte(&composition, location + length);
            }
        }
        EditCommand::Unmark => {
            // the clamp/commit up top already cleaned it; nothing more to do
        }
        EditCommand::Read => return Some(text.clone()),
        EditCommand::Copy => {
            return state
                .selection()
                .map(|(start, end)| text[start..end].to_string());
        }
        EditCommand::Cut => {
            let cut = state
                .selection()
                .map(|(start, end)| text[start..end].to_string());
            if cut.is_some() {
                remove_selection(text, state);
            }
            return cut;
        }
        EditCommand::Backspace => {
            if !remove_selection(text, state) && state.caret > 0 {
                let start = crate::grapheme::previous(text, state.caret);
                let end = crate::grapheme::ceil(text, state.caret);
                text.replace_range(start..end, "");
                state.caret = start;
            }
        }
        EditCommand::Delete => {
            if !remove_selection(text, state) && state.caret < text.len() {
                let start = crate::grapheme::floor(text, state.caret);
                let end = crate::grapheme::next(text, state.caret);
                text.replace_range(start..end, "");
                state.caret = start;
            }
        }
        EditCommand::Left(select) => {
            let target = crate::grapheme::previous(text, state.caret);
            let collapse = state.selection().map(|(start, _)| start).unwrap_or(target);
            moved(state, select, target, collapse);
        }
        EditCommand::Right(select) => {
            let target = crate::grapheme::next(text, state.caret);
            let collapse = state.selection().map(|(_, end)| end).unwrap_or(target);
            moved(state, select, target, collapse);
        }
        EditCommand::WordLeft(select) => {
            let target = word_boundary(text, state.caret, false);
            moved(state, select, target, target);
        }
        EditCommand::WordRight(select) => {
            let target = word_boundary(text, state.caret, true);
            moved(state, select, target, target);
        }
        EditCommand::LineStart(select) => {
            let target = text[..state.caret].rfind('\n').map_or(0, |at| at + 1);
            moved(state, select, target, target);
        }
        EditCommand::LineEnd(select) => {
            let target = text[state.caret..]
                .find('\n')
                .map_or(text.len(), |at| state.caret + at);
            moved(state, select, target, target);
        }
        EditCommand::Home(select) => moved(state, select, 0, 0),
        EditCommand::End(select) => {
            let end = text.len();
            moved(state, select, end, end);
        }
        EditCommand::SelectAll => {
            state.anchor = Some(0);
            state.caret = text.len();
        }
        EditCommand::SetSelection {
            utf16: (location, length),
        } => {
            // an offset past the end, or one inside a surrogate pair,
            // lands on the boundary the conversion finds — never outside
            // the text, never inside a character
            let start = utf16_to_byte(text, location);
            let end = utf16_to_byte(text, location.saturating_add(length)).max(start);
            state.anchor = (end > start).then_some(start);
            state.caret = end;
        }
        // the runtime answered these before the command got here: they
        // need the wrap, and the wrap is not in this file
        EditCommand::Newline | EditCommand::Up(_) | EditCommand::Down(_) => {}
        // not an edit at all: the field's closure ran the app's
        // handler and never called down here
        EditCommand::Submit => {}
    }
    None
}

// MARK: - The mask (a field that must not show what it holds)

/// What a secret field draws in place of every character it holds.
pub const BULLET: char = '\u{2022}';

/// The masked twin of `text`: one [`BULLET`] per CHARACTER.
///
/// Same character count, deliberately — the caret, the selection and
/// the click all speak in characters, so a caret at the third character
/// is at the third bullet, whatever the original characters cost in
/// bytes. What differs is the byte length, and that is what
/// [`masked_index`] and [`unmasked_index`] are for.
pub fn masked(text: &str) -> String {
    let mut mask = String::with_capacity(text.chars().count() * BULLET.len_utf8());
    for _ in text.chars() {
        mask.push(BULLET);
    }
    mask
}

/// Where `byte` of `text` lands in [`masked`] of it.
pub fn masked_index(text: &str, byte: usize) -> usize {
    let byte = clamp_to_boundary(text, byte);
    text[..byte].chars().count() * BULLET.len_utf8()
}

/// The way back: where `byte` of [`masked`] of `text` lands in `text`.
pub fn unmasked_index(text: &str, byte: usize) -> usize {
    let characters = byte / BULLET.len_utf8();
    text.char_indices()
        .nth(characters)
        .map_or(text.len(), |(index, _)| index)
}

// MARK: - The UTF-16 boundary (IME and platforms speak UTF-16; we speak bytes)

pub fn utf16_to_byte(text: &str, utf16: usize) -> usize {
    let mut count = 0;
    for (byte_index, ch) in text.char_indices() {
        if count >= utf16 {
            return byte_index;
        }
        count += ch.len_utf16();
    }
    text.len()
}

pub fn byte_to_utf16(text: &str, byte: usize) -> usize {
    // Counted, not decoded: a UTF-8 prefix has as many chars as bytes
    // minus continuation bytes, and a char takes two UTF-16 units exactly
    // when its encoding takes four bytes (a lead byte 0xF0..=0xF7). Two
    // byte scans the compiler vectorizes, where decoding every char
    // walked a 30 000-line document twice per keystroke for the IME.
    utf16_len(&text.as_bytes()[..clamp_to_boundary(text, byte)])
}

/// A field's text as lent: the shared allocation, and the version of the
/// binding's value it was made from, when the binding names one.
pub(crate) struct Lent {
    pub text: std::sync::Arc<str>,
    pub version: Option<(u64, u64)>,
    /// The field's own edits since this text was lent: every byte before
    /// this one is as the text has it — set only while that holds.
    pub kept_before: Option<usize>,
    /// The text this one was edited from, and the bytes they share: a
    /// count made over the old one carries over up to there.
    pub from: Option<(std::sync::Arc<str>, usize)>,
}

/// A field's text as one shared allocation: the one lent last, while the
/// binding's version stands (no compare at all) or while the value still
/// holds the same text (compared — nothing to pay when the length moved, a
/// fast byte compare when it did not); else a fresh one, kept for the next.
pub(crate) fn lend_text(
    lent: &std::cell::RefCell<Option<Lent>>,
    value: &str,
    version: Option<(u64, u64)>,
) -> std::sync::Arc<str> {
    let mut lent = lent.borrow_mut();
    if let Some(kept) = lent.as_mut() {
        if version.is_some() && kept.version == version {
            return kept.text.clone();
        }
        if *kept.text == *value {
            kept.version = version;
            kept.kept_before = None;
            return kept.text.clone();
        }
    }
    if let Some(old) = lent.as_ref() {
        crate::reconciler::note_replaced_text(old.text.len());
    }
    let fresh: std::sync::Arc<str> = std::sync::Arc::from(value);
    // what the field's own edits left of the old text travels with the new
    let from = lent
        .take()
        .and_then(|old| old.kept_before.map(|before| (old.text, before)));
    *lent = Some(Lent {
        text: fresh.clone(),
        version,
        kept_before: None,
        from,
    });
    fresh
}

/// UTF-16 units in whole UTF-8 bytes, in one pass: a lead or ASCII byte
/// is one unit, a four-byte lead one more, a continuation none. Counted in
/// blocks whose total fits a byte — UTF-8 never holds more units than
/// bytes, and a block cut through a character gains at most one — so the
/// compiler adds sixteen bytes at a time instead of widening each one to
/// a word.
pub(crate) fn utf16_len(bytes: &[u8]) -> usize {
    bytes
        .chunks(UTF16_BLOCK)
        .map(|block| {
            block.iter().fold(0u8, |sum, &b| {
                sum.wrapping_add(u8::from(b & 0xC0 != 0x80) + u8::from(b >= 0xF0))
            }) as usize
        })
        .sum()
}

/// A block of [`utf16_len`]: its count is at most its length plus one.
const UTF16_BLOCK: usize = 240;

/// The UTF-16 span of `start..end` after the offset of `start` — a
/// selection measured from where it begins, not from the text's start.
pub fn utf16_span(text: &str, start: usize, end: usize) -> (usize, usize) {
    let start = clamp_to_boundary(text, start);
    let end = clamp_to_boundary(text, end.max(start));
    let head = utf16_len(&text.as_bytes()[..start]);
    (head, utf16_len(&text.as_bytes()[start..end]))
}

/// Appearance of the native caret, supplied by the retained editing policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaretShape {
    #[default]
    Bar,
    Block,
    Underline,
}

/// The keys a software keyboard lays out while a field holds it — what the
/// field is FOR, said to the platform: a phone offers an `@` for an address
/// and a number pad for a code. A hardware keyboard has no layout to change
/// and ignores it.
///
/// The web shell says it as the editable's `inputmode`, the iOS shell as the
/// view's `keyboardType`. Android's `NativeActivity` shell raises the one
/// keyboard it can and says nothing of a type.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum KeyboardType {
    /// Letters — what a field gets when it names nothing.
    #[default]
    Text,
    /// An address: `@` and `.` beside the letters.
    Email,
    /// Whole numbers and nothing else — a one-time code, a PIN.
    Digits,
    /// Numbers with the decimal separator.
    Decimal,
    /// A phone number's pad.
    Phone,
    /// A web address: `/` and `.com` within reach.
    Url,
    /// A query: the return key reads as a search.
    Search,
}

/// What a field HOLDS, said to the platform's autofill — a password
/// manager offers a saved credential to a field that says it is the
/// current password, and offers to save one from a field that says it is
/// a new one. Nothing here changes what the field shows or how it edits.
///
/// The element lowering says it as the input's `autocomplete` attribute,
/// in the HTML standard's own tokens ([`Autocomplete::token`]). The macOS
/// and iOS shells say it to their input system as the focused view's
/// content type, which is what Passwords reads to fill the box in place;
/// the other pixel shells own no input system that asks, and say nothing.
/// Asking the system for a saved account before anything is typed is
/// [`crate::autofill::saved_password`].
///
/// ```ignore
/// text_field("", password).secret(true).autocomplete(Autocomplete::CurrentPassword)
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Autocomplete {
    /// The field asks for no suggestion at all — a one-off value, a
    /// search that must not remember.
    Off,
    /// The name an account signs in with.
    Username,
    /// An email address.
    Email,
    /// The password of an existing account — the sign-in box.
    CurrentPassword,
    /// A password being chosen — the sign-up and the change boxes.
    NewPassword,
    /// A code sent out of band, used once.
    OneTimeCode,
    /// A person's full name.
    Name,
    /// A given name.
    GivenName,
    /// A family name.
    FamilyName,
    /// A company or an organization.
    Organization,
    /// A telephone number, country code included.
    Telephone,
    /// A web address.
    Url,
}

impl Autocomplete {
    /// Every value, in wire order: the glue's `AUTOCOMPLETE` table lists
    /// the same tokens in the same places, one past a leading empty slot.
    pub const ALL: [Self; 12] = [
        Self::Off,
        Self::Username,
        Self::Email,
        Self::CurrentPassword,
        Self::NewPassword,
        Self::OneTimeCode,
        Self::Name,
        Self::GivenName,
        Self::FamilyName,
        Self::Organization,
        Self::Telephone,
        Self::Url,
    ];

    /// The HTML standard's autofill token for this value — what the
    /// `autocomplete` attribute reads.
    #[must_use]
    pub const fn token(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Username => "username",
            Self::Email => "email",
            Self::CurrentPassword => "current-password",
            Self::NewPassword => "new-password",
            Self::OneTimeCode => "one-time-code",
            Self::Name => "name",
            Self::GivenName => "given-name",
            Self::FamilyName => "family-name",
            Self::Organization => "organization",
            Self::Telephone => "tel",
            Self::Url => "url",
        }
    }

    /// The value's code on the patch stream — its place in [`Self::ALL`]
    /// plus one. Zero is a field that said nothing.
    pub(crate) const fn code(self) -> u8 {
        match self {
            Self::Off => 1,
            Self::Username => 2,
            Self::Email => 3,
            Self::CurrentPassword => 4,
            Self::NewPassword => 5,
            Self::OneTimeCode => 6,
            Self::Name => 7,
            Self::GivenName => 8,
            Self::FamilyName => 9,
            Self::Organization => 10,
            Self::Telephone => 11,
            Self::Url => 12,
        }
    }
}

/// An optional editing policy for a native field. The field keeps its binding,
/// layout, selection, IME and scrolling; the policy interprets keyboard input.
/// Retain one policy per document, independently of the rendered view's lifetime.
pub trait EditingStrategy {
    /// The native field gained or lost keyboard focus. Called outside runtime
    /// borrows, including policy replacement and unmount; identity migration
    /// of the same focused policy does not produce a blur/refocus pair.
    fn focus_changed(&self, _focused: bool) {}

    /// Read at paint time, including when a mode change leaves the text unchanged.
    fn caret_shape(&self) -> CaretShape {
        CaretShape::Bar
    }

    /// Whether printable keyboard input should enter the platform's text/IME path.
    fn takes_text(&self) -> bool;

    /// Offer a physical stroke before application key bindings. Return true only
    /// when consumed; declined strokes retain the platform's normal behavior.
    fn key(
        &self,
        stroke: &crate::action::Stroke,
        text: &mut String,
        caret: &mut CaretState,
    ) -> bool;

    /// Apply native text, clipboard and composition commands. The default keeps
    /// the native field's editing semantics; policies may extend this for history.
    fn edit(
        &self,
        text: &mut String,
        caret: &mut CaretState,
        command: EditCommand,
    ) -> Option<String> {
        apply(text, caret, command)
    }
}

/// Does `text` read right to left? Decided by its first LETTER — the
/// first character with a direction of its own — in a script written
/// right to left: Hebrew, Arabic and its extensions, Syriac, Thaana,
/// NKo. Digits and punctuation have no say. A pure run is exact; a
/// mixed line follows its first word, which is the paragraph direction
/// every text system agrees on when nothing else is said.
pub fn reads_right_to_left(text: &str) -> bool {
    text.chars()
        .find(|c| c.is_alphabetic())
        .is_some_and(is_rtl_char)
}

/// Is `c` a letter of a script written right to left?
pub fn is_rtl_char(c: char) -> bool {
    matches!(
        c as u32,
        0x0590..=0x05FF   // Hebrew
            | 0x0600..=0x06FF // Arabic
            | 0x0700..=0x074F // Syriac
            | 0x0750..=0x077F // Arabic Supplement
            | 0x0780..=0x07BF // Thaana
            | 0x07C0..=0x07FF // NKo
            | 0x08A0..=0x08FF // Arabic Extended-A
            | 0xFB1D..=0xFDFF // Hebrew and Arabic presentation forms
            | 0xFE70..=0xFEFF // Arabic presentation forms B
    )
}

#[cfg(test)]
mod tests {
    /// Every value has a token of its own and a code of its own, and
    /// none takes zero — the wire's "said nothing".
    #[test]
    fn an_autofill_value_has_one_token_and_one_code() {
        use super::Autocomplete;
        let mut tokens: Vec<&str> = Autocomplete::ALL
            .iter()
            .map(|value| value.token())
            .collect();
        let mut codes: Vec<u8> = Autocomplete::ALL.iter().map(|value| value.code()).collect();
        assert!(codes.iter().all(|code| *code != 0));
        tokens.sort_unstable();
        tokens.dedup();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(
            (tokens.len(), codes.len()),
            (Autocomplete::ALL.len(), Autocomplete::ALL.len())
        );
        assert_eq!(Autocomplete::CurrentPassword.token(), "current-password");
    }

    #[test]
    fn utf16_offsets_are_counted_as_the_decoder_would_count_them() {
        let text = "ascii, then café, then 日本語, then 🦀🐇, then more";
        let units =
            |from: usize, to: usize| -> usize { text[from..to].chars().map(char::len_utf16).sum() };
        for byte in 0..=text.len() {
            let byte = super::clamp_to_boundary(text, byte);
            assert_eq!(
                super::byte_to_utf16(text, byte),
                units(0, byte),
                "at byte {byte}"
            );
            for end in byte..=text.len() {
                let end = super::clamp_to_boundary(text, end);
                assert_eq!(
                    super::utf16_span(text, byte, end),
                    (units(0, byte), units(byte, end)),
                    "span {byte}..{end}"
                );
            }
        }
    }

    #[test]
    fn a_long_text_counts_across_its_blocks() {
        // characters of every width cut by every block boundary, and runs
        // of four-byte characters as dense as UTF-8 allows
        let mut text = String::new();
        for i in 0..400 {
            text.push_str(["a", "é", "語", "🦀", "🐇🦀", "ascii run "][i % 6]);
        }
        text.push_str(&"🦀".repeat(300));
        for byte in (0..=text.len()).step_by(7) {
            let byte = super::clamp_to_boundary(&text, byte);
            let units: usize = text[..byte].chars().map(char::len_utf16).sum();
            assert_eq!(super::byte_to_utf16(&text, byte), units, "at byte {byte}");
        }
    }

    use super::*;

    fn state(caret: usize) -> CaretState {
        CaretState {
            affinity: CaretAffinity::Downstream,
            caret,
            anchor: None,
            marked: None,
        }
    }

    #[test]
    fn a_line_reads_the_way_its_first_letter_does() {
        assert!(reads_right_to_left("שלום"));
        assert!(reads_right_to_left("مرحبا world"), "the first word decides");
        assert!(reads_right_to_left("123 שלום"), "digits have no say");
        assert!(reads_right_to_left("(أ)"), "nor does punctuation");
        assert!(!reads_right_to_left("hello مرحبا"));
        assert!(!reads_right_to_left("abc"));
        assert!(!reads_right_to_left(""));
        assert!(!reads_right_to_left("123"));
    }

    #[test]
    fn insert_backspace_and_delete_respect_char_boundaries() {
        let mut text = String::from("caé");
        let mut caret = state(text.len());

        apply(&mut text, &mut caret, EditCommand::Insert("!".into()));
        assert_eq!(text, "caé!");

        apply(&mut text, &mut caret, EditCommand::Backspace);
        apply(&mut text, &mut caret, EditCommand::Backspace);
        assert_eq!(text, "ca", "the é (2 bytes) comes out whole");
        assert_eq!(caret.caret, 2);

        let mut caret = state(0);
        apply(&mut text, &mut caret, EditCommand::Delete);
        assert_eq!(text, "a");
        assert_eq!(caret.caret, 0);
    }

    #[test]
    fn selection_replaces_collapses_and_extends() {
        let mut text = String::from("hello world");
        let mut caret = state(0);

        apply(&mut text, &mut caret, EditCommand::SelectAll);
        assert_eq!(caret.selection(), Some((0, 11)));

        apply(&mut text, &mut caret, EditCommand::Insert("hi".into()));
        assert_eq!(text, "hi", "typing over the selection replaces it");
        assert_eq!(caret.caret, 2);

        // shift+left arms the anchor and extends
        apply(&mut text, &mut caret, EditCommand::Left(true));
        assert_eq!(caret.selection(), Some((1, 2)));
        // left without shift collapses to the left edge
        apply(&mut text, &mut caret, EditCommand::Left(false));
        assert_eq!(caret.caret, 1);
        assert_eq!(caret.selection(), None);

        apply(&mut text, &mut caret, EditCommand::End(true));
        assert_eq!(caret.selection(), Some((1, 2)));
        apply(&mut text, &mut caret, EditCommand::Backspace);
        assert_eq!(text, "h", "backspace eats the selection");
    }

    #[test]
    fn stale_caret_from_an_outside_write_clamps() {
        // the app swapped the string from outside — the retained state
        // clamps instead of blowing up
        let mut text = String::from("ab");
        let mut caret = state(usize::MAX);
        apply(&mut text, &mut caret, EditCommand::Insert("c".into()));
        assert_eq!(text, "abc");
        assert_eq!(caret.caret, 3);
    }

    #[test]
    fn ime_composition_marks_replaces_and_commits() {
        let mut text = String::from("ab");
        let mut state = state(1); // between a and b

        // incremental composition: each SetMarked replaces the marked text
        apply(
            &mut text,
            &mut state,
            EditCommand::SetMarked {
                text: "ｎ".into(),
                caret_utf16: (1, 0),
            },
        );
        assert_eq!(text, "aｎb");
        assert_eq!(state.marked, Some((1, 1 + "ｎ".len())));
        apply(
            &mut text,
            &mut state,
            EditCommand::SetMarked {
                text: "に".into(),
                caret_utf16: (1, 0),
            },
        );
        assert_eq!(text, "aにb");
        assert_eq!(state.marked, Some((1, 1 + "に".len())));

        // the commit: Insert swaps the marked text for the final one
        apply(&mut text, &mut state, EditCommand::Insert("日本".into()));
        assert_eq!(text, "a日本b");
        assert_eq!(state.marked, None);
        assert_eq!(state.caret, 1 + "日本".len());

        // an emptied composition = canceled
        apply(
            &mut text,
            &mut state,
            EditCommand::SetMarked {
                text: "x".into(),
                caret_utf16: (1, 0),
            },
        );
        apply(
            &mut text,
            &mut state,
            EditCommand::SetMarked {
                text: String::new(),
                caret_utf16: (0, 0),
            },
        );
        assert_eq!(text, "a日本b");
        assert_eq!(state.marked, None);

        // movement mid-composition commits it as it stands
        apply(
            &mut text,
            &mut state,
            EditCommand::SetMarked {
                text: "y".into(),
                caret_utf16: (1, 0),
            },
        );
        apply(&mut text, &mut state, EditCommand::Left(false));
        assert_eq!(state.marked, None);
        assert!(text.contains('y'), "committed as it was: {text}");
    }

    #[test]
    fn the_input_system_places_the_selection_in_utf16() {
        // the crab is two UTF-16 units and four bytes
        let mut text = String::from("a🦀b");
        let mut state = state(0);
        apply(
            &mut text,
            &mut state,
            EditCommand::SetSelection { utf16: (1, 2) },
        );
        assert_eq!(state.selection(), Some((1, 5)));
        assert_eq!(state.caret, 5, "the caret stands at the end");

        // a zero length is a caret alone
        apply(
            &mut text,
            &mut state,
            EditCommand::SetSelection { utf16: (3, 0) },
        );
        assert_eq!((state.selection(), state.caret), (None, 5));

        // inside the surrogate pair: the next character's start, never
        // half a crab
        apply(
            &mut text,
            &mut state,
            EditCommand::SetSelection { utf16: (2, 0) },
        );
        assert_eq!(state.caret, 5);

        // past the end: the end
        apply(
            &mut text,
            &mut state,
            EditCommand::SetSelection { utf16: (9, 9) },
        );
        assert_eq!((state.selection(), state.caret), (None, text.len()));

        // a live composition is committed as it stands, like any move
        apply(
            &mut text,
            &mut state,
            EditCommand::SetMarked {
                text: "ｎ".into(),
                caret_utf16: (1, 0),
            },
        );
        apply(
            &mut text,
            &mut state,
            EditCommand::SetSelection { utf16: (0, 0) },
        );
        assert_eq!((state.marked, text.as_str()), (None, "a🦀bｎ"));

        // and a keyboard's replacement is the selection, then the insert
        apply(
            &mut text,
            &mut state,
            EditCommand::SetSelection { utf16: (1, 2) },
        );
        apply(&mut text, &mut state, EditCommand::Insert("é".into()));
        assert_eq!(text, "aébｎ");
    }

    #[test]
    fn a_second_click_takes_the_run_around_it() {
        let text = "let name = \"caf\u{e9} au lait\";";
        // inside a word, at its start, and at its end: the word
        assert_eq!(
            &text[word_around(text, 6).0..word_around(text, 6).1],
            "name"
        );
        assert_eq!(
            &text[word_around(text, 4).0..word_around(text, 4).1],
            "name"
        );
        assert_eq!(
            &text[word_around(text, 8).0..word_around(text, 8).1],
            "name"
        );
        // a word behind the index beats a blank ahead of it
        let (start, end) = word_around(text, 3);
        assert_eq!(&text[start..end], "let");
        // between blanks, the blanks; on punctuation, the punctuation
        assert_eq!(
            &text[word_around(text, 26).0..word_around(text, 26).1],
            "\";"
        );
        // and the accent comes out whole, never split down the middle
        let (start, end) = word_around(text, 13);
        assert_eq!(&text[start..end], "caf\u{e9}");
        // an empty field has nothing to take
        assert_eq!(word_around("", 0), (0, 0));
    }

    #[test]
    fn the_utf16_border_translates_both_ways() {
        let text = "a🐰b"; // 🐰 = 4 bytes, 2 UTF-16 units
        assert_eq!(byte_to_utf16(text, 0), 0);
        assert_eq!(byte_to_utf16(text, 1), 1);
        assert_eq!(byte_to_utf16(text, 5), 3, "after the rabbit: 1 + 2");
        assert_eq!(utf16_to_byte(text, 1), 1);
        assert_eq!(utf16_to_byte(text, 3), 5);
        assert_eq!(utf16_to_byte(text, 99), text.len());
        // an index in the MIDDLE of the surrogate pair rounds to the
        // NEXT boundary — never splits a char
        assert_eq!(
            utf16_to_byte(text, 2),
            5,
            "middle of the surrogate lands on the next boundary"
        );
    }
}
