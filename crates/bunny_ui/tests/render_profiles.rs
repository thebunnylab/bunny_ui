#![cfg(all(feature = "canvas", feature = "web-renderer"))]

use bunny_ui_core::layout::{Color, Point, Rect, Size};
use bunny_ui_core::prelude::*;
use bunny_ui_core::render::{native, web};
use web::Backend;

fn native_scene() -> Vec<u32> {
    let view = bunny_ui_core::custom::canvas(|_, painter| {
        let rect = Rect {
            origin: Point { x: 12.0, y: 12.0 },
            size: Size {
                width: 24.0,
                height: 20.0,
            },
        };
        painter.shadow(rect, 6.0, Color::rgba(40, 50, 60, 130), 7.0);
        painter.fill_rounded(rect, Color::rgba(60, 120, 210, 190), 7.0);
    });
    let scene = Runtime::new().display_frame(
        &view,
        Size {
            width: 48.0,
            height: 44.0,
        },
    );
    native::rasterize(&scene, 48, 44, Color::rgba(255, 255, 255, 255))
        .pixels()
        .to_vec()
}

#[test]
fn web_drawing_cannot_change_native_corners_or_shadows() {
    let before = native_scene();
    let shape = web::Rounded::new(
        web::Area {
            left: 12.0,
            top: 12.0,
            right: 36.0,
            bottom: 32.0,
        },
        [(7.0, 7.0); 4],
    );
    let mut recording = web::Recorder::new(web::Surface::Plain {
        width: 48,
        height: 44,
    });
    recording.push(web::Command::Fill {
        area: web::Area {
            left: 0.0,
            top: 0.0,
            right: 48.0,
            bottom: 44.0,
        },
        color: web::Rgba::WHITE,
    });
    recording.push(web::Command::Shadow(
        web::BoxShadow {
            element: shape,
            cast: web::Cast::Outer {
                shape,
                square: false,
            },
            sigma: 3.0,
            color: web::Rgba::new(40, 50, 60, 130),
        }
        .into(),
    ));
    recording.push(web::Command::FillRounded {
        shape,
        color: web::Rgba::new(60, 120, 210, 190),
    });
    let stream = recording.finish();
    let pixels = web::Cpu::alone().execute(&stream);
    let web_pixels: Vec<_> = pixels
        .pixels
        .iter()
        .map(|p| u32::from_be_bytes([p.r, p.g, p.b, p.a]))
        .collect();
    assert_ne!(
        before, web_pixels,
        "the two profiles have distinct paint rules"
    );
    assert_eq!(before, native_scene());
    assert_eq!(
        web::compare(
            &mut web::Cpu::alone(),
            &mut web::Lowering::new(web::Cpu::alone()),
            &[stream]
        ),
        Ok(())
    );
}
