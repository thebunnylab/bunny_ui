//! Glass in textures of what it reads answers the bytes it answers in
//! textures of the window's size.

use super::{Color, DisplayList, OffscreenGpu, Size};
use bunny_ui::image_engine::{ImageFeed, RawImages};
use bunny_ui::layout::{Corners, DrawCommand, Glass, GlassPaint, ImagePlacement, Point, Rect};
use bunny_ui::text_engine::PixelFont;

fn at(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { origin: Point { x, y }, size: Size { width: w, height: h } }
}

fn fill(rect: Rect, color: Color, radius: f64) -> DrawCommand {
    DrawCommand::FillRect { rect, color, corner_radius: Corners::all(radius) }
}

fn pane(rect: Rect, glass: Glass) -> DrawCommand {
    let glass: GlassPaint = glass.resolve(rect);
    DrawCommand::Backdrop { rect, glass, corner_radius: Corners::all(14.0) }
}

/// Stripes over all of a window, `under` on them, a bar of glass at the
/// top, a card of glass that reads the bar's end, and words on both.
fn window(width: f64, height: f64, under: &[DrawCommand], card: Rect) -> DisplayList {
    let mut commands = Vec::new();
    for row in 0..(height / 9.0) as i32 + 1 {
        let color = Color::rgb((row * 37 % 256) as u8, (row * 101 % 256) as u8, (row * 59 % 256) as u8);
        commands.push(fill(at(0.0, f64::from(row) * 9.0, width, 9.0), color, 0.0));
    }
    for column in 0..(width / 31.0) as i32 {
        commands.push(fill(at(f64::from(column) * 31.0, 0.0, 7.0, height), Color::rgba(200, 40, 90, 160), 3.0));
    }
    commands.extend_from_slice(under);
    commands.push(pane(at(10.0, 6.0, width - 700.0, 44.0), Glass::regular().chromatic(0.3)));
    commands.push(fill(at(30.0, 20.0, 80.0, 8.0), Color::WHITE, 4.0));
    commands.push(pane(card, Glass::frosted()));
    commands.push(fill(at(card.origin.x + 12.0, card.origin.y + 12.0, 60.0, 6.0), Color::BLACK, 3.0));
    DisplayList::from(commands)
}

#[test]
fn a_part_of_the_glass_answers_what_the_whole_does() {
    for (size, scale) in [((2401usize, 1803usize), 1usize), ((2560, 1800), 2), ((2602, 1398), 2)] {
        let (width, height) = ((size.0 / scale) as f64, (size.1 / scale) as f64);
        let (mut whole, mut part) = (OffscreenGpu::new(size.0, size.1).unwrap(), OffscreenGpu::new(size.0, size.1).unwrap());
        part.parted = true;
        let images = RawImages::default();
        let card = at(width - 260.0, 20.0, 180.0, 90.0);
        let dark = Color::rgb(3, 9, 20);
        let far = fill(at(40.0, height - 60.0, 50.0, 40.0), dark, 0.0);
        let near = fill(at(60.0, 40.0, 50.0, 40.0), dark, 9.0);
        let shade = DrawCommand::Shadow { rect: at(90.0, 30.0, 60.0, 30.0), radius: 12.0, color: dark, corner_radius: Corners::all(6.0) };
        // what each frame shows, and how many of its two pyramids it builds:
        // the card's too where it reads the bar
        let frames = [
            (window(width, height, &[], card), 2..=2),
            (window(width, height, &[], card), 0..=0),
            (window(width, height, &[far.clone()], card), 0..=0),
            (window(width, height, &[far.clone(), near.clone()], card), 1..=2),
            (window(width, height, &[far.clone(), near, shade], card), 1..=2),
            (window(width, height, &[], card), 1..=2),
            // past all the bar reads
            (window(width, height, &[fill(at(width - 60.0, 30.0, 9.0, 9.0), dark, 0.0)], card), 1..=1),
            (window(width, height, &[], at(card.origin.x - 40.0, 30.0, 180.0, 90.0)), 1..=2),
            (window(width, height, &[], at(card.origin.x - 90.0, 34.0, 230.0, 160.0)), 1..=2),
            (window(width, height, &[far], at(card.origin.x - 90.0, 34.0, 230.0, 160.0)), 0..=0),
        ];
        for (nth, (list, builds)) in frames.iter().enumerate() {
            whole.present_wait(list, scale, Color::CANVAS, &PixelFont, &images);
            part.present_wait(list, scale, Color::CANVAS, &PixelFont, &images);
            assert!(whole.part.is_none() && part.part.is_some(), "{size:?}, frame {nth}: each by its own way");
            let held = part.part.as_ref().expect("a part holds what they read");
            assert!(whole.read_rgba() == part.read_rgba(), "{size:?}, frame {nth}: another picture");
            assert!(builds.contains(&held.stale), "{size:?}, frame {nth}: {} built", held.stale);
            assert!(held.bytes() * 4 < size.0 * size.1 * 4 * 5, "less than three quarters: {}", held.bytes());
        }
    }
}

/// New bytes of a live picture under a pane are seen through it, and the
/// same ones again build nothing.
#[test]
fn a_feed_under_glass_is_seen_through_it() {
    let feed = ImageFeed::new();
    let images = RawImages::default();
    let (mut whole, mut part) = (OffscreenGpu::new(2400, 1800).unwrap(), OffscreenGpu::new(2400, 1800).unwrap());
    part.parted = true;
    let card = at(940.0, 20.0, 180.0, 90.0);
    let list = |feed: &ImageFeed| {
        let picture = DrawCommand::Image {
            rect: at(100.0, 10.0, 90.0, 60.0),
            source: feed.source(),
            placement: ImagePlacement::default(),
        };
        window(1200.0, 900.0, &[picture], card)
    };
    for (color, builds) in [([255, 0, 0, 255], 2), ([0, 255, 0, 255], 1), ([0, 0, 255, 255], 1)] {
        feed.push((30, 20), [color, [9, 9, 9, 255]].concat().repeat(300));
        for builds in [builds, 0] {
            for gpu in [&mut whole, &mut part] {
                gpu.present_wait(&list(&feed), 2, Color::CANVAS, &PixelFont, &images);
            }
            assert!(whole.read_rgba() == part.read_rgba(), "{color:?}");
            assert_eq!(part.part.as_ref().unwrap().stale, builds, "{color:?}");
        }
    }
}
