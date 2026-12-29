//! The theme — semantic tokens resolved at RUNTIME.
//!
//! The vocabulary is a flat struct of named tokens (discoverable, typed)
//! with one global accessor per token: `theme::accent()` at the call
//! site, no context at all — that is how hundreds of reads per frame
//! stay ergonomic. The store is a thread-local `Cell` (the world is
//! single-thread by design): swapping the theme is an `install(...)` —
//! the global VERSION bumps and the next pass rebuilds the retention
//! (tokens read in body get recorded into the retained scene; the
//! rebuild is a price paid ONCE per swap, not per frame).
//!
//! Reading rule: BUILT-IN chrome (Button, Field, scrollbar) reads the
//! token at PLACEMENT (place) — a retheme repaints without re-running
//! body; the app reads wherever it wants
//! (`.foreground_color(theme::accent())` in body is the common case,
//! and the version covers the invalidation).

use std::cell::Cell;

use crate::layout::{Color, Px};

macro_rules! theme_tokens {
    ($($(#[$doc:meta])* $name:ident),+ $(,)?) => {
        /// A theme's token set — the colors flat, the geometry in
        /// groups; `Copy`, open to grow along with the chrome. Write a
        /// variant as an update of a shipped one —
        /// `Theme { accent, ..Theme::light() }` — so a token added later
        /// does not break it.
        #[derive(Clone, Copy, PartialEq, Debug)]
        pub struct Theme {
            $($(#[$doc])* pub $name: Color,)+
            /// The determinate progress bar's geometry (its colors are
            /// `divider` for the track and `accent` for the fill).
            pub progress: ProgressBar,
        }

        $(
            $(#[$doc])*
            pub fn $name() -> Color {
                THEME.with(|theme| theme.get().$name)
            }
        )+

        impl Theme {
            /// Every COLOR token's name, in the struct's order — the
            /// geometry groups are not on this list.
            pub const NAMES: &'static [&'static str] = &[$(stringify!($name)),+];

            /// The color tokens by name — what a theme is on a wire.
            pub fn tokens(&self) -> Vec<(&'static str, Color)> {
                vec![$((stringify!($name), self.$name)),+]
            }

            /// Sets the token `name` names; `false` for a name this theme
            /// does not have.
            pub fn set_token(&mut self, name: &str, color: Color) -> bool {
                match name {
                    $(stringify!($name) => { self.$name = color; true })+
                    _ => false,
                }
            }
        }
    };
}

theme_tokens! {
    /// The window's floor.
    canvas,
    /// Raised surface (panels, cards).
    panel,
    /// Primary text.
    fg,
    /// Secondary text (metadata, paths).
    fg_secondary,
    /// Faint text (badges, empty states).
    fg_faint,
    /// Field placeholder text.
    placeholder,
    /// The brand color — focus, links, match highlights.
    accent,
    /// Surface border.
    border,
    /// Internal divider line.
    divider,
    /// Row background under the pointer.
    row_hover,
    /// Pressed/active row background.
    row_pressed,
    /// Text selection veil.
    selection,
    /// Focused field border.
    focus,
    /// The caret.
    caret,
    /// Control background (button).
    control,
    /// Control background under hover.
    control_hovered,
    /// Pressed control background.
    control_pressed,
    /// The text field well.
    field,
    /// Field border at rest.
    field_border,
    /// The scrollbar thumb.
    scrollbar,
    /// The veil behind overlays.
    backdrop,
}

/// The determinate progress bar: how tall its track stands and how
/// round its ends are. The fill shares both, so a full bar is the track
/// painted over.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ProgressBar {
    /// The track's height, and the fill's.
    pub height: Px,
    /// The corner radius of the track and of the fill.
    pub radius: Px,
}

impl ProgressBar {
    /// The classic bar: the slider's own 4-point rail with round ends.
    pub const CLASSIC: ProgressBar = ProgressBar { height: 4.0, radius: 2.0 };
}

/// How a context menu is shaped: the platform's own drawing of one. Not a
/// color — the colors stay the theme's — but the panel's corners, the
/// rows' height, how far the highlight sits in from the panel's sides and
/// whether the panel is a material over what it covers.
///
/// A platform adapter reports its own at startup
/// ([`observe_menu_look`]); an app may pick another with
/// [`set_menu_look`]. Headless scenes keep [`MenuLook::CLASSIC`].
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct MenuLook {
    /// The panel's corner radius.
    pub radius: Px,
    /// A row's height.
    pub row_height: Px,
    /// The room a divider takes, its hairline in the middle.
    pub divider_height: Px,
    /// The room above the first row and below the last.
    pub padding: Px,
    /// How far the highlight sits in from the panel's sides.
    pub inset: Px,
    /// How far the words sit in from the highlight's sides.
    pub text_inset: Px,
    /// The highlight's corner radius.
    pub highlight_radius: Px,
    /// The least width of the panel.
    pub min_width: Px,
    /// The panel's halo.
    pub shadow: Px,
    /// The highlight is the accent with white words (macOS), or the
    /// theme's quiet row hover under the same words.
    pub accent_highlight: bool,
    /// The panel's material over what it covers, veiled in the theme's
    /// panel color at `veil` opacity; `None` paints the panel solid.
    pub material: Option<MenuMaterial>,
}

/// The material a menu panel is made of.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct MenuMaterial {
    /// The blur over what the panel covers.
    pub blur: Px,
    /// How much it lifts the colors it blurs.
    pub saturation: f64,
    /// How much of the panel color veils it, in the light appearance and
    /// in the dark one.
    pub veil: (u8, u8),
    /// The liquid glass's lens and rim at the edges, or a flat pane.
    pub lens: bool,
}

impl MenuLook {
    /// The framework's own menu: a small solid card of flush rows.
    pub const CLASSIC: MenuLook = MenuLook {
        radius: 7.0,
        row_height: 24.0,
        divider_height: 9.0,
        padding: 5.0,
        inset: 0.0,
        text_inset: 10.0,
        highlight_radius: 4.0,
        min_width: 160.0,
        shadow: 18.0,
        accent_highlight: true,
        material: None,
    };

    /// macOS: liquid glass, round corners, the accent pill inset.
    pub const MACOS: MenuLook = MenuLook {
        radius: 12.0,
        row_height: 24.0,
        divider_height: 11.0,
        padding: 5.0,
        inset: 5.0,
        text_inset: 9.0,
        highlight_radius: 7.0,
        min_width: 180.0,
        shadow: 22.0,
        accent_highlight: true,
        material: Some(MenuMaterial {
            blur: 30.0,
            saturation: 1.9,
            veil: (0xB8, 0xD0),
            lens: true,
        }),
    };

    /// Windows 11: an acrylic pane, taller rows, a quiet highlight.
    pub const WINDOWS: MenuLook = MenuLook {
        radius: 8.0,
        row_height: 30.0,
        divider_height: 9.0,
        padding: 4.0,
        inset: 4.0,
        text_inset: 12.0,
        highlight_radius: 4.0,
        min_width: 200.0,
        shadow: 24.0,
        accent_highlight: false,
        material: Some(MenuMaterial {
            blur: 30.0,
            saturation: 1.25,
            veil: (0xD8, 0xE0),
            lens: false,
        }),
    };

    /// Linux (GNOME's popover menus): a solid card, roomy rows, a quiet
    /// highlight.
    pub const LINUX: MenuLook = MenuLook {
        radius: 12.0,
        row_height: 30.0,
        divider_height: 13.0,
        padding: 6.0,
        inset: 6.0,
        text_inset: 12.0,
        highlight_radius: 6.0,
        min_width: 180.0,
        shadow: 18.0,
        accent_highlight: false,
        material: None,
    };
}

impl Default for Theme {
    /// The light theme, spelled once — installing a palette should not
    /// mean writing all twenty-one tokens to reach the shipped ones.
    fn default() -> Theme {
        Theme::light()
    }
}

impl Theme {
    /// The light one-pencil theme — the values the framework always used
    /// (the test defaults depend on this equality).
    pub const fn light() -> Theme {
        Theme {
            canvas: Color::hex(0xF2F3F7),
            panel: Color::WHITE,
            // the house's exact BLACK: the default text ink IS this token
            // (the headless goldens count on the equality)
            fg: Color::BLACK,
            fg_secondary: Color::hex(0x8A94A6),
            fg_faint: Color::hex(0xB3BAC7),
            placeholder: Color::hex(0x9AA2B1),
            accent: Color::hex(0x3B82F6),
            border: Color::hex_a(0x64748B55),
            divider: Color::hex_a(0x64748B2E),
            row_hover: Color::hex_a(0x3B82F617),
            row_pressed: Color::hex_a(0x3B82F62E),
            selection: Color::hex_a(0x3B82F640),
            focus: Color::hex(0x3B82F6),
            caret: Color::BLACK,
            control: Color::hex(0xDDE1E9),
            control_hovered: Color::hex(0xE7EAF1),
            control_pressed: Color::hex(0xC7CCD8),
            field: Color::WHITE,
            field_border: Color::OUTLINE,
            scrollbar: Color::rgba(0, 0, 0, 90),
            backdrop: Color::hex_a(0x0F172A55),
            progress: ProgressBar::CLASSIC,
        }
    }

    /// The dark side of the same pencil.
    pub const fn dark() -> Theme {
        Theme {
            canvas: Color::hex(0x101014),
            panel: Color::hex(0x18181D),
            fg: Color::hex(0xEDEDF2),
            fg_secondary: Color::hex(0x9B9BA8),
            fg_faint: Color::hex(0x55555F),
            placeholder: Color::hex(0x6A6A76),
            accent: Color::hex(0x4C8DFF),
            border: Color::hex_a(0xFFFFFF14),
            divider: Color::hex_a(0xFFFFFF0D),
            row_hover: Color::hex_a(0x4C8DFF17),
            row_pressed: Color::hex_a(0x4C8DFF2E),
            selection: Color::hex_a(0x4C8DFF40),
            focus: Color::hex(0x4C8DFF),
            caret: Color::hex(0xEDEDF2),
            control: Color::hex(0x26262E),
            control_hovered: Color::hex(0x2F2F38),
            control_pressed: Color::hex(0x1E1E24),
            field: Color::hex(0x1E1E24),
            field_border: Color::hex_a(0xFFFFFF1A),
            scrollbar: Color::hex_a(0xFFFFFF2E),
            backdrop: Color::hex_a(0x00000066),
            progress: ProgressBar::CLASSIC,
        }
    }
}

impl Theme {
    /// Whether this is a dark palette: its canvas is nearer black than
    /// white. What a material that follows the scheme asks — the palette
    /// is the application's, and need not be the system's appearance.
    #[must_use]
    pub const fn is_dark(&self) -> bool {
        let canvas = self.canvas;
        let luma = 299 * canvas.r as u32 + 587 * canvas.g as u32 + 114 * canvas.b as u32;
        luma < 128_000
    }
}

thread_local! {
    static THEME: Cell<Theme> = const { Cell::new(Theme::light()) };
    /// The app palette, installed explicitly or supplied by the system —
    /// put back by `restore_installed` after a scene
    /// that rendered under a quiet theme of its own.
    static INSTALLED: Cell<Theme> = const { Cell::new(Theme::light()) };
    static VERSION: Cell<u64> = const { Cell::new(0) };
    static APPEARANCE: Cell<Option<Appearance>> = const { Cell::new(None) };
    static SOURCE: Cell<Source> = const { Cell::new(Source::System) };
    static MENU_LOOK: Cell<MenuLook> = const { Cell::new(MenuLook::CLASSIC) };
    /// Whether the app picked the menu look, which the platform's then
    /// leaves alone.
    static MENU_CHOSEN: Cell<bool> = const { Cell::new(false) };
}

/// How this thread's context menus are shaped.
pub fn menu_look() -> MenuLook {
    MENU_LOOK.with(Cell::get)
}

/// Picks how context menus are shaped, over what the platform reported.
/// The version bumps so every runtime draws its open menu again.
pub fn set_menu_look(look: MenuLook) {
    MENU_CHOSEN.with(|chosen| chosen.set(true));
    replace_menu_look(look);
}

fn replace_menu_look(look: MenuLook) {
    if MENU_LOOK.with(|current| current.replace(look)) != look {
        VERSION.with(|version| version.set(version.get() + 1));
    }
}

/// Supplies the platform's own menu shape from a platform adapter on the
/// UI thread, at startup.
#[doc(hidden)]
pub fn observe_menu_look(look: MenuLook) {
    if !MENU_CHOSEN.with(Cell::get) {
        replace_menu_look(look);
    }
}

/// The native application's preferred color scheme.
///
/// This observation is independent of the palette installed by the application.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appearance {
    /// Light native appearance.
    Light,
    /// Dark native appearance.
    Dark,
}

impl Appearance {
    /// Converts a platform's explicitly reported dark-mode preference.
    #[must_use]
    pub const fn from_dark(dark: bool) -> Self {
        if dark { Self::Dark } else { Self::Light }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    System,
    Custom,
}

fn system_theme() -> Theme {
    match system_appearance() {
        Some(Appearance::Dark) => Theme::dark(),
        Some(Appearance::Light) | None => Theme::light(),
    }
}

/// The latest native appearance, or `None` when unavailable or unspecified.
///
/// Read in a component body to derive application colors. A changed native
/// observation invalidates every runtime's retained body, including when a
/// custom palette is installed. This is thread-local, like the theme itself.
/// macOS and Windows report live changes; Linux currently reports at startup.
/// Shells without an appearance adapter leave the value unavailable.
pub fn system_appearance() -> Option<Appearance> {
    APPEARANCE.with(Cell::get)
}

/// Follows native appearance again after a custom [`install`].
///
/// This is the initial policy. Unknown/no preference uses the light built-in
/// palette. A later native observation updates the tokens automatically.
pub fn follow_system() {
    SOURCE.with(|source| source.set(Source::System));
    replace(system_theme());
}

/// Supplies a native observation from a platform adapter on the UI thread.
/// Duplicate reports are inert; a changed report invalidates every runtime
/// without replacing application-owned tokens.
#[doc(hidden)]
pub fn observe_system_appearance(appearance: Option<Appearance>) {
    if APPEARANCE.with(|current| current.replace(appearance)) == appearance {
        return;
    }
    if SOURCE.with(Cell::get) == Source::System {
        let theme = system_theme();
        THEME.with(|current| current.set(theme));
        INSTALLED.with(|installed| installed.set(theme));
    }
    VERSION.with(|version| version.set(version.get() + 1));
}

/// Swaps the whole theme and selects application-owned tokens.
///
/// Native observations remain available but never overwrite this palette. Call
/// [`follow_system`] to resume automatic tokens. The version bumps so every
/// runtime rebuilds its retained output on the next pass.
pub fn install(theme: Theme) {
    SOURCE.with(|source| source.set(Source::Custom));
    replace(theme);
}

fn replace(theme: Theme) {
    THEME.with(|current| current.set(theme));
    INSTALLED.with(|installed| installed.set(theme));
    VERSION.with(|version| version.set(version.get() + 1));
}

/// Sets the thread's tokens WITHOUT bumping the version — for a runtime
/// that renders under a theme of its own (`Runtime::theme`): two scenes
/// alternating light and dark on one thread each enter their theme
/// before their pass, and neither rebuilds the other's retention, since
/// the version every runtime compares never moves. The tokens a body
/// read stay baked into that scene — which is exactly right, because
/// that scene always renders under the same theme.
pub fn set_quiet(theme: Theme) {
    THEME.with(|current| current.set(theme));
}

/// Puts the installed theme back — what a runtime WITHOUT a theme of
/// its own enters with, so a scene that set a quiet theme never leaks
/// into the app's next pass.
pub fn restore_installed() {
    THEME.with(|current| current.set(INSTALLED.with(|installed| installed.get())));
}

/// The app palette, whatever a scene set quietly since.
pub fn installed() -> Theme {
    INSTALLED.with(|installed| installed.get())
}

/// The current snapshot — for hot loops that read many tokens.
pub fn current() -> Theme {
    THEME.with(|theme| theme.get())
}

/// The palette and native-appearance version; retained output compares it.
pub fn version() -> u64 {
    VERSION.with(|version| version.get())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_swaps_tokens_and_bumps_the_version() {
        let before = version();
        install(Theme::dark());
        assert_eq!(accent(), Theme::dark().accent);
        assert_eq!(version(), before + 1);
        install(Theme::light());
        assert_eq!(accent(), Theme::light().accent);
        assert_eq!(version(), before + 2);
    }

    #[test]
    fn the_default_theme_is_the_light_one() {
        assert_eq!(Theme::default(), Theme::light());
    }

    /// A palette is dark by its canvas, whatever the system prefers.
    #[test]
    fn a_palette_is_dark_by_its_canvas() {
        assert!(!Theme::light().is_dark());
        assert!(Theme::dark().is_dark());
        let night = Theme { canvas: Color::hex(0x0B1020), ..Theme::light() };
        assert!(night.is_dark(), "a light palette on a dark canvas is a dark one");
        let paper = Theme { canvas: Color::hex(0xFAF7F0), ..Theme::dark() };
        assert!(!paper.is_dark());
    }

    #[test]
    fn tokens_go_out_by_name_and_come_back_by_name() {
        let light = Theme::light();
        let tokens = light.tokens();
        assert_eq!(tokens.len(), Theme::NAMES.len());
        assert_eq!(tokens[0], ("canvas", light.canvas));
        let mut rebuilt = Theme::dark();
        for (name, color) in &tokens {
            assert!(rebuilt.set_token(name, *color));
        }
        assert_eq!(rebuilt, light);
        assert!(!rebuilt.set_token("no_such_token", Color::BLACK));
    }

    #[test]
    fn a_quiet_theme_moves_the_tokens_but_not_the_version_and_restores_to_the_installed_one() {
        install(Theme::light());
        let version = version();
        set_quiet(Theme::dark());
        assert_eq!(accent(), Theme::dark().accent);
        assert_eq!(super::version(), version, "a quiet theme rebuilds nothing");
        assert_eq!(installed(), Theme::light());
        restore_installed();
        assert_eq!(accent(), Theme::light().accent);
        assert_eq!(super::version(), version);
    }
}
