//! Panes of glass in a `glass_container` that stand side by side are one
//! piece, whatever component each comes from, and every other pane is the
//! pane it was.
#![cfg(feature = "canvas")]

use bunny_ui_core::layout::{Color, DisplayList, DrawCommand, Glass, Size};
use bunny_ui_core::prelude::*;
use bunny_ui_core::raster::{Surface, rasterize};

const SIZE: Size = Size { width: 160.0, height: 100.0 };

fn frame(view: impl View) -> DisplayList {
    Runtime::new().display_frame(&view, SIZE)
}

/// Each pane painted: how many boxes it is fused from, one for a plain one.
fn panes(display: &DisplayList) -> Vec<usize> {
    display
        .iter()
        .filter_map(|command| match command {
            DrawCommand::Backdrop { slab, .. } => Some(slab.as_ref().map_or(1, |slab| slab.panes.len())),
            _ => None,
        })
        .collect()
}

fn pane(width: f64, height: f64, glass: Glass) -> impl View {
    rectangle().foreground_color(Color::rgba(0, 0, 0, 0)).frame(width, height).glass(glass)
}

/// A pane from a component of its own.
#[derive(Clone, Copy)]
struct Tools;

impl View for Tools {
    fn body(self) -> impl View {
        vstack((text("tools"), spacer())).frame(40.0, 60.0).glass(Glass::regular())
    }
}

#[test]
fn panes_of_other_components_fuse_and_only_in_a_container() {
    let docks = || vstack((pane(160.0, 30.0, Glass::regular()), Tools)).spacing(1.0);
    assert_eq!(panes(&frame(docks())), vec![1, 1]);
    let display = frame(glass_container(docks()));
    assert_eq!(panes(&display), vec![2]);
    // the piece is under what its panes hold
    let at = |find: fn(&DrawCommand) -> bool| display.iter().position(find).expect("painted");
    assert!(
        at(|command| matches!(command, DrawCommand::Backdrop { .. }))
            < at(|command| matches!(command, DrawCommand::TextLine { .. }))
    );
}

#[test]
fn a_gap_past_the_spacing_keeps_them_apart() {
    let docks = |gap: f64| {
        hstack((pane(40.0, 40.0, Glass::regular()), pane(40.0, 40.0, Glass::regular()))).spacing(gap)
    };
    assert_eq!(panes(&frame(glass_container(docks(6.0)).spacing(6.0))), vec![2]);
    assert_eq!(panes(&frame(glass_container(docks(7.0)).spacing(6.0))), vec![1, 1]);
}

#[test]
fn what_is_no_neighbour_stays_its_own_pane() {
    let plain = || pane(40.0, 40.0, Glass::regular());
    let beside = |view: Erased| frame(glass_container(hstack((erased(plain()), view)).spacing(0.0)));
    assert_eq!(panes(&beside(erased(plain()))), vec![2]);
    assert_eq!(panes(&beside(erased(pane(40.0, 40.0, Glass::frosted())))), vec![1, 1], "another glass");
    assert_eq!(panes(&beside(erased(plain().opacity(0.5)))), vec![1, 1], "a faded pane");
    assert_eq!(panes(&beside(erased(zstack(plain()).clipped()))), vec![1, 1], "a clipped one");
    // a pill on a bar is laid on it, and the bar still fuses
    let bar = zstack(pane(20.0, 20.0, Glass::regular())).frame(40.0, 40.0).glass(Glass::regular());
    assert_eq!(panes(&beside(erased(bar))), vec![2, 1]);
    // the light a pane carries is no other material
    let lit = pane(40.0, 40.0, Glass::regular().spot(UnitPoint::CENTER, 0.5, 0.3));
    assert_eq!(panes(&beside(erased(lit))), vec![2]);
}

/// Stripes to bend, with the docks over them.
fn scene(seam: GlassSeam, fused: bool) -> Erased {
    let stripes = hstack(
        (0..20)
            .map(|i| {
                rectangle()
                    .foreground_color(if i % 2 == 0 { Color::hex(0x20_4080) } else { Color::hex(0xE0_A040) })
                    .frame(8.0, 100.0)
            })
            .collect::<Vec<_>>(),
    )
    .spacing(0.0);
    let glass = Glass::regular().blur(2.0);
    let docks = vstack((pane(160.0, 30.0, glass), pane(50.0, 68.0, glass))).spacing(2.0).alignment(HorizontalAlignment::Leading);
    let docks = docks.frame_aligned(160.0, 100.0, Alignment::TopLeading);
    let docks = if fused { erased(glass_container(docks).seam(seam)) } else { erased(docks) };
    erased(zstack!(stripes, docks).frame(160.0, 100.0))
}

fn pixels(view: Erased) -> Vec<u8> {
    rasterize(&frame(view), 160, 100, Color::WHITE).to_rgba_bytes()
}

#[test]
fn the_seams_differ_on_the_seam_and_nowhere_else() {
    let smooth = pixels(scene(GlassSeam::smooth(), true));
    let row = |of: &[u8], y: usize| of[(y * 160 + 6) * 4..(y * 160 + 30) * 4].to_vec();
    for seam in [GlassSeam::chamfer(), GlassSeam::step()] {
        let worked = pixels(scene(seam, true));
        assert_ne!(row(&worked, 30), row(&smooth, 30), "{seam:?} works the seam");
        assert_eq!(row(&worked, 15), row(&smooth, 15), "{seam:?} leaves the face");
        assert_eq!(row(&worked, 60), row(&smooth, 60));
    }
    // two panes put an edge there: the fused piece's gap is glass, theirs
    // is the scene
    let apart = pixels(scene(GlassSeam::smooth(), false));
    let bare = [0x20, 0x40, 0x80, 0xFF];
    let gap = (30 * 160 + 3) * 4;
    assert_eq!(apart[gap..gap + 4], bare);
    assert_ne!(smooth[gap..gap + 4], bare);
}

#[test]
fn a_kept_surface_paints_what_a_fresh_one_does() {
    let runtime = Runtime::new();
    let mut kept = Surface::new(160, 100, 1, Color::WHITE);
    for seam in [GlassSeam::chamfer(), GlassSeam::step(), GlassSeam::smooth(), GlassSeam::chamfer().width(20.0)] {
        let display = runtime.display_frame(&scene(seam, true), SIZE);
        let fresh = rasterize(&display, 160, 100, Color::WHITE);
        kept.frame(display, &PixelFont, &RawImages::default());
        assert!(kept.bitmap().pixels() == fresh.pixels(), "{seam:?}");
    }
}
