//! A page's backdrop ([`DrawCommand::WebBackdrop`]) lands on the GPU as the
//! raster lays it: the same bytes on both roads, over pictures, fills and a
//! clip, at the scale a window draws at.

use std::sync::Arc;

use super::{Color, DisplayList, MTLCreateSystemDefaultDevice, OffscreenGpu, msg_void, sel};
use bunny_ui::image_engine::{ImageSource, RawImages};
use bunny_ui::layout::{
    Corners, DrawCommand, ImagePlacement, Point, Rect, Size, WebBackdrop, WebFilter,
};
use bunny_ui::raster::rasterize_with;
use bunny_ui::text_engine::PixelFont;

fn device_present() -> bool {
    unsafe {
        let device = MTLCreateSystemDefaultDevice();
        if device.is_null() {
            eprintln!("no metal device — skipping");
            return false;
        }
        msg_void(device, sel("release"));
        true
    }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
    Rect { origin: Point { x, y }, size: Size { width, height } }
}

fn scene(backdrops: bool) -> DisplayList {
    // a striped page picture under a glass bar, a fill over part of it, and
    // a second bar under a clip that cuts it
    let (w, h) = (240_u32, 160_u32);
    let page: Vec<u8> = (0..w * h)
        .flat_map(|i| {
            let (x, y) = (i % w, i / w);
            if (x / 12 + y / 9) % 2 == 0 { [230, 40, 90, 255] } else { [20, 120, 220, 255] }
        })
        .collect();
    let saturate = [
        0.7874, 0.7152, 0.0722, 0.0, 0.0, 0.2126, 1.2848, 0.0722, 0.0, 0.0, 0.2126, 0.7152, 1.0722,
        0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0f32,
    ];
    let bar = |area: Rect, radius: f64| {
        DrawCommand::WebBackdrop(Arc::new(WebBackdrop {
            rect: area,
            clip: Some((area, [(radius, radius); 4])),
            filters: vec![WebFilter::Blur(5.0), WebFilter::Matrix(saturate)],
        }))
    };
    let mut commands = vec![
        DrawCommand::Image {
            rect: rect(0.0, 0.0, 120.0, 80.0),
            source: ImageSource::rgba_premultiplied(7, (w, h), page),
            placement: ImagePlacement::Pixel,
        },
        DrawCommand::FillRect {
            rect: rect(60.0, 30.0, 30.0, 40.0),
            color: Color { r: 250, g: 250, b: 240, a: 255 },
            corner_radius: Corners::ZERO,
        },
    ];
    if backdrops {
        commands.push(bar(rect(8.5, 6.0, 100.0, 22.0), 7.5));
    }
    commands.push(DrawCommand::FillRect {
        rect: rect(10.0, 8.0, 40.0, 10.0),
        color: Color { r: 255, g: 255, b: 255, a: 120 },
        corner_radius: Corners::all(4.0),
    });
    commands.push(DrawCommand::PushClip {
        rect: rect(0.0, 40.0, 70.0, 40.0),
        corner_radius: Corners::ZERO,
    });
    if backdrops {
        commands.push(bar(rect(20.0, 50.0, 80.0, 20.0), 0.0));
    }
    commands.push(DrawCommand::PopClip);
    DisplayList::from(commands)
}

#[test]
fn a_page_backdrop_lands_on_the_gpu_as_the_raster_lays_it() {
    if !device_present() {
        return;
    }
    let (width, height) = (240, 160);
    let images = RawImages::default();
    let raster = rasterize_with(&scene(true), width, height, 2, Color::WHITE, &PixelFont, &images);
    let plain = rasterize_with(&scene(false), width, height, 2, Color::WHITE, &PixelFont, &images);
    let Some(mut gpu) = OffscreenGpu::new(width, height) else {
        return;
    };
    gpu.present_wait(&scene(true), 2, Color::WHITE, &PixelFont, &images);
    let drawn = gpu.read_rgba();
    let cpu = raster.to_rgba_bytes();
    assert_ne!(cpu, plain.to_rgba_bytes(), "the backdrops change the frame");
    let differ =
        cpu.as_chunks::<4>().0.iter().zip(drawn.as_chunks::<4>().0).filter(|(a, b)| a != b).count();
    assert_eq!(differ, 0, "pixels where the GPU and the raster part");
    // drawn again with nothing changed, the kept pictures land the same bytes
    gpu.present_wait(&scene(true), 2, Color::WHITE, &PixelFont, &images);
    assert_eq!(gpu.read_rgba(), drawn);
}
