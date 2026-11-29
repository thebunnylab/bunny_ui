#![cfg(all(feature = "shell", feature = "preview", not(target_arch = "wasm32")))]
#![forbid(unsafe_code)]

use bunny_ui::prelude::*;

fn home() -> impl View {
    text("Mounted")
}

fn main() {
    bunny_ui::mount_with_config(home, bunny_ui::AppConfig::new().size(320.0, 240.0));
}

bunny_ui::__bunny_mount_exports!(main);

#[test]
fn the_generated_preview_builds_the_configured_root() {
    let entry = bunny_ui::__private::hot::preview::preview_entry("app").unwrap();
    let preview = (entry.make)();
    assert_eq!(
        preview.traits.size,
        bunny_ui::preview::Sizing::Fixed(Size { width: 320.0, height: 240.0 }),
    );
    assert!(Runtime::new().render_stable(&preview.root).contains("Mounted"));
}

#[test]
fn a_failed_capture_does_not_block_the_next_one() {
    let result = std::panic::catch_unwind(|| bunny_ui::__private::capture_mount(|| {}));
    assert!(result.is_err());

    let (root, _) = bunny_ui::__private::capture_mount(|| bunny_ui::mount(home));
    assert!(Runtime::new().render_stable(&root).contains("Mounted"));
}
