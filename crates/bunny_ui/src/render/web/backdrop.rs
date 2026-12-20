//! A page's `backdrop-filter` laid over pixels a presenter already holds: the
//! [`DrawCommand::WebBackdrop`](crate::layout::DrawCommand::WebBackdrop) of a
//! web engine, run with the same byte-exact steps the web profile's
//! [`Command::Backdrop`] runs in a page's own raster.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Area, Backend, Chain, Command, Cpu, Filter, Pixmap, Recorder, Rgba, Rounded, Surface};
use crate::image_engine::ImageSource;
use crate::layout::{
    DisplayList, DrawCommand, ImagePlacement, Point, Rect, Size, WebBackdrop, WebFilter,
};

/// Device pixels `(x0, y0, x1, y1)`, the right and bottom sides excluded.
pub type Window = (i64, i64, i64, i64);

/// The filters in device pixels at `scale`, and how far past what they
/// filter they read: each blur's three sigmas rounded up, plus one.
pub fn chain(filters: &[WebFilter], scale: f64) -> Chain {
    #[allow(
        clippy::cast_possible_truncation,
        reason = "reaches are a few hundred pixels"
    )]
    let margin = filters
        .iter()
        .map(|filter| match filter {
            WebFilter::Blur(sigma) => (sigma * 3.0 * scale).ceil() as i64,
            WebFilter::Matrix(_) | WebFilter::Over(_) => 0,
        })
        .sum::<i64>()
        + 1;
    let filters = filters
        .iter()
        .filter_map(|filter| match filter {
            WebFilter::Blur(sigma) => Some(Filter::Blur(sigma * scale)),
            WebFilter::Matrix(matrix) => Some(Filter::Matrix(*matrix)),
            WebFilter::Over(_) => None,
        })
        .collect();
    Chain { filters, margin }
}

/// The box a page's `rect` covers in device pixels at `scale`.
fn area(rect: Rect, scale: f64) -> Area {
    Area {
        left: rect.origin.x * scale,
        top: rect.origin.y * scale,
        right: (rect.origin.x + rect.size.width) * scale,
        bottom: (rect.origin.y + rect.size.height) * scale,
    }
}

/// `rect` at `scale` with its sides on whole device pixels as Skia rounds a
/// rect's sides: in 64ths, halves up, a rect wider than a sixteenth of a
/// pixel kept at least one pixel wide.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "device coordinates of a page's boxes"
)]
fn snapped(rect: Rect, scale: f64) -> Area {
    let unit = |v: f64| (v * scale * 64.0).round().clamp(-1.0e15, 1.0e15) as i64;
    let round = |raw: i64| (raw + 32).div_euclid(64);
    let side = |at: f64, length: f64| {
        let (at, length) = (unit(at), unit(length));
        let start = round(at);
        let mut size = round(at + length) - start;
        if size == 0 && length.abs() > 4 {
            size = length.signum();
        }
        (start as f64, (start + size) as f64)
    };
    if !(rect.size.width.is_finite() && rect.size.height.is_finite()) {
        return area(rect, scale);
    }
    let (left, right) = side(rect.origin.x, rect.size.width);
    let (top, bottom) = side(rect.origin.y, rect.size.height);
    Area {
        left,
        top,
        right,
        bottom,
    }
}

/// The whole device pixels `backdrop` reads and lays back in a target of
/// `size` device pixels drawn at `scale`; `None` when it shows nowhere.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "device pixels"
)]
pub fn window(backdrop: &WebBackdrop, scale: f64, size: (usize, usize)) -> Option<Window> {
    let reads = area(backdrop.rect, scale);
    let x0 = (reads.left.floor() as i64).max(0);
    let y0 = (reads.top.floor() as i64).max(0);
    let x1 = (reads.right.ceil() as i64).min(size.0 as i64);
    let y1 = (reads.bottom.ceil() as i64).min(size.1 as i64);
    (x0 < x1 && y0 < y1 && reads.left.is_finite() && reads.top.is_finite())
        .then_some((x0, y0, x1, y1))
}

/// What `backdrop` leaves in `window` (from [`window`]) of a target drawn at
/// `scale` that holds `under` there, premultiplied RGBA rows: the filters'
/// pixels inside the clip, laid over what was there by the clip's coverage at
/// its edges, and what was there everywhere else.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "a window inside the target"
)]
pub fn filtered(backdrop: &WebBackdrop, scale: f64, window: Window, under: &[u8]) -> Vec<u8> {
    let (x0, y0, x1, y1) = window;
    let (width, height) = ((x1 - x0) as u32, (y1 - y0) as u32);
    if under.len() != width as usize * height as usize * 4 {
        return under.to_vec();
    }
    if let [WebFilter::Over(over)] = backdrop.filters.as_slice() {
        let corner = (
            x0 as f64 - backdrop.rect.origin.x * scale,
            y0 as f64 - backdrop.rect.origin.y * scale,
        );
        let drawn = (over.0)(corner, (width, height), scale, under);
        return if drawn.len() == under.len() {
            drawn
        } else {
            under.to_vec()
        };
    }
    let pixels = under
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| Rgba::new(p[0], p[1], p[2], p[3]))
        .collect();
    let mut recorder = Recorder::new(Surface::Plain { width, height });
    recorder.push(Command::Lay {
        pixels: Arc::new(Pixmap {
            width,
            height,
            pixels,
        }),
        left: 0,
        top: 0,
        opacity: 255,
    });
    let (dx, dy) = (x0 as f64, y0 as f64);
    let local = |area: Area| Area {
        left: area.left - dx,
        top: area.top - dy,
        right: area.right - dx,
        bottom: area.bottom - dy,
    };
    let reads = local(area(backdrop.rect, scale)).intersect(recorder.clip());
    let shape = backdrop
        .clip
        .filter(|(_, radii)| radii.iter().any(|&(x, y)| x > 0.0 || y > 0.0));
    if let Some((clip, radii)) = shape {
        let corners = radii.map(|(x, y)| {
            if x <= 0.0 || y <= 0.0 {
                (0.0, 0.0)
            } else {
                (x * scale, y * scale)
            }
        });
        recorder.push(Command::PushRoundedClip(Rounded::new(
            local(snapped(clip, scale)),
            corners,
        )));
    }
    recorder.push(Command::Backdrop {
        area: reads,
        chain: Arc::new(chain(&backdrop.filters, scale)),
    });
    if shape.is_some() {
        recorder.push(Command::PopClip);
    }
    let drawn = Cpu::alone().execute(&recorder.finish());
    drawn
        .pixels
        .iter()
        .flat_map(|pixel| pixel.premultiplied())
        .collect()
}

/// What a presenter's page backdrops read and laid on its last frame, so that
/// a frame whose backdrops read what they read before draws no backdrop again.
#[derive(Default)]
pub struct Resolved {
    kept: Vec<Kept>,
}

struct Kept {
    backdrop: Arc<WebBackdrop>,
    window: Window,
    reads: Vec<DrawCommand>,
    picture: ImageSource,
}

/// A fresh identity for each picture a backdrop lays.
fn picture_key() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed).rotate_left(40) ^ 0x5745_4247_4c41_5353
}

/// `display` with each page backdrop ([`DrawCommand::WebBackdrop`]) put as
/// the picture it lays, for a presenter that draws pictures but cannot read
/// its own target as it draws: `read` draws a list (the commands before the
/// backdrop that reach its box, clips kept) into the device window
/// `(x0, y0, x1, y1)` of a target of `size` device pixels at `scale`, and
/// answers its premultiplied RGBA rows. `None` when `display` holds no page
/// backdrop, so a scene without one is presented as it always was.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    reason = "device pixels"
)]
pub fn resolve(
    display: &DisplayList,
    scale: usize,
    size: (usize, usize),
    resolved: &mut Resolved,
    mut read: impl FnMut(&DisplayList, Window) -> Vec<u8>,
) -> Option<DisplayList> {
    if !display
        .iter()
        .any(|command| matches!(command, DrawCommand::WebBackdrop(_)))
    {
        return None;
    }
    let factor = scale as f64;
    let mut out: Vec<DrawCommand> = Vec::with_capacity(display.len());
    let mut kept = std::mem::take(&mut resolved.kept).into_iter();
    for command in display.iter() {
        let DrawCommand::WebBackdrop(backdrop) = command else {
            out.push(command.clone());
            continue;
        };
        let Some(window) = window(backdrop, factor, size) else {
            continue;
        };
        let (x0, y0, x1, y1) = window;
        let shows = Rect {
            origin: Point {
                x: x0 as f64 / factor,
                y: y0 as f64 / factor,
            },
            size: Size {
                width: (x1 - x0) as f64 / factor,
                height: (y1 - y0) as f64 / factor,
            },
        };
        let reads: Vec<DrawCommand> = out
            .iter()
            .filter(|command| command.may_reach(shows))
            .cloned()
            .collect();
        let held = kept.next().filter(|held| {
            held.window == window && *held.backdrop == **backdrop && held.reads == reads
        });
        let picture = match held {
            Some(held) => held.picture,
            None => {
                let under = read(&DisplayList::from(reads.clone()), window);
                let (width, height) = ((x1 - x0) as u32, (y1 - y0) as u32);
                if under.len() != width as usize * height as usize * 4 {
                    continue;
                }
                let pixels = filtered(backdrop, factor, window, &under);
                ImageSource::rgba_premultiplied(picture_key(), (width, height), pixels)
            }
        };
        out.push(DrawCommand::Image {
            rect: shows,
            source: picture.clone(),
            placement: ImagePlacement::Pixel,
        });
        resolved.kept.push(Kept {
            backdrop: Arc::clone(backdrop),
            window,
            reads,
            picture,
        });
    }
    Some(DisplayList::from(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect {
            origin: Point { x, y },
            size: Size {
                width: w,
                height: h,
            },
        }
    }

    #[test]
    fn a_spike_blurs_as_skias_three_box_passes_round_it() {
        // sigma 1 device pixel: Skia's window is floor(1 * 3 * sqrt(2 pi) / 4 + 0.5) = 2, so
        // the passes are boxes of 2, 2 and 3, the kernel 1 3 4 3 1 over 12, each axis summed
        // with 6 added and multiplied by round(2^32 / 12) = 357913941, then shifted down 32:
        // across, 255 -> 21 64 85 64 21; down the middle column, 85 -> (85 * 4 + 6) / 12 = 28
        // and 64 -> (64 * 4 + 6) / 12 = 21 beside it
        let side = 21_usize;
        let mut under = vec![0_u8; side * side * 4];
        let middle = (10 * side + 10) * 4;
        under[middle..middle + 4].copy_from_slice(&[255; 4]);
        let backdrop = WebBackdrop {
            rect: rect(0.0, 0.0, 10.5, 10.5),
            clip: None,
            filters: vec![WebFilter::Blur(0.5)],
        };
        let out = filtered(&backdrop, 2.0, (0, 0, 21, 21), &under);
        let at = |x: usize, y: usize| out[(y * side + x) * 4 + 3];
        let fixed = |sum: u64| (((sum + 6) * 357_913_941) >> 32) as u8;
        let across = [fixed(255), fixed(255 * 3), fixed(255 * 4)];
        assert_eq!(across, [21, 64, 85]);
        assert_eq!(at(10, 10), fixed(u64::from(across[2]) * 4));
        assert_eq!(at(10, 10), 28);
        assert_eq!(at(11, 10), fixed(u64::from(across[1]) * 4));
        assert_eq!(at(10, 12), fixed(u64::from(across[2])));
        assert_eq!(at(10, 13), 0, "the kernel reaches two pixels");
    }

    #[test]
    fn a_matrix_runs_on_straight_channels_and_rounds_halves_to_even() {
        // brightness(1.15) on 100: 100 / 255 * 1.15 * 255 = 115, as Skia's matrix stage stores it
        let brightness = [
            1.15, 0.0, 0.0, 0.0, 0.0, 0.0, 1.15, 0.0, 0.0, 0.0, 0.0, 0.0, 1.15, 0.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0f32,
        ];
        let under: Vec<u8> = [100_u8, 200, 250, 255].repeat(16);
        let backdrop = WebBackdrop {
            rect: rect(0.0, 0.0, 4.0, 4.0),
            clip: None,
            filters: vec![WebFilter::Matrix(brightness)],
        };
        let out = filtered(&backdrop, 1.0, (0, 0, 4, 4), &under);
        assert_eq!(&out[..4], &[115, 230, 255, 255], "clamped at one");
    }

    #[test]
    fn the_chain_reads_three_sigmas_a_blur_and_the_matrix_nothing() {
        let filters = [WebFilter::Blur(10.0), WebFilter::Matrix([0.0; 20])];
        let chain = chain(&filters, 2.0);
        assert_eq!(chain.margin, 61);
        assert_eq!(chain.filters[0], Filter::Blur(20.0));
    }

    #[test]
    fn the_window_is_the_whole_pixels_the_box_touches_inside_the_target() {
        let backdrop = WebBackdrop {
            rect: rect(-3.0, 10.25, 50.0, 20.0),
            clip: None,
            filters: vec![],
        };
        assert_eq!(window(&backdrop, 2.0, (80, 100)), Some((0, 20, 80, 61)));
        let away = WebBackdrop {
            rect: rect(100.0, 0.0, 5.0, 5.0),
            ..backdrop
        };
        assert_eq!(window(&away, 2.0, (80, 100)), None);
    }

    #[test]
    fn a_flat_ground_blurs_to_itself_and_a_rounded_clip_keeps_the_corners() {
        // a stripe on a gray ground, blurred inside a rounded box
        let (w, h) = (40_usize, 30_usize);
        let mut under = Vec::new();
        for _y in 0..h {
            for x in 0..w {
                under.extend_from_slice(if x == 20 {
                    &[255, 0, 0, 255]
                } else {
                    &[90, 90, 90, 255]
                });
            }
        }
        let radii = [(5.0, 5.0); 4];
        let backdrop = WebBackdrop {
            rect: rect(0.0, 0.0, 40.0, 30.0),
            clip: Some((rect(0.0, 0.0, 40.0, 30.0), radii)),
            filters: vec![WebFilter::Blur(3.0)],
        };
        let out = filtered(&backdrop, 1.0, (0, 0, 40, 30), &under);
        let at = |x: usize, y: usize| &out[(y * w + x) * 4..(y * w + x) * 4 + 4];
        assert_eq!(at(0, 0), &[90, 90, 90, 255], "outside the corner stays");
        assert_eq!(
            at(3, 15),
            &[90, 90, 90, 255],
            "flat ground far from the stripe"
        );
        assert!(
            at(20, 15)[0] < 255 && at(20, 15)[0] > 90,
            "the stripe spreads"
        );
        assert_eq!(at(19, 15), at(21, 15), "symmetric");
    }

    #[test]
    fn the_steps_are_the_web_profiles_own() {
        // the window's pixels equal a page canvas drawing the same backdrop
        let (w, h) = (24_u32, 16_u32);
        let mut under = Vec::new();
        for y in 0..h {
            for x in 0..w {
                under.extend_from_slice(&[(x * 10) as u8, (y * 15) as u8, 128, 255]);
            }
        }
        let saturate = [
            0.7874, 0.7152, 0.0722, 0.0, 0.0, 0.2126, 1.2848, 0.0722, 0.0, 0.0, 0.2126, 0.7152,
            1.0722, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0f32,
        ];
        let backdrop = WebBackdrop {
            rect: rect(2.5, 1.0, 8.0, 6.0),
            clip: None,
            filters: vec![WebFilter::Blur(1.5), WebFilter::Matrix(saturate)],
        };
        let out = filtered(&backdrop, 2.0, (0, 0, 24, 16), &under);
        let mut page = Recorder::new(Surface::Plain {
            width: w,
            height: h,
        });
        let pixels = under
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| Rgba::new(p[0], p[1], p[2], p[3]))
            .collect();
        page.push(Command::Lay {
            pixels: Arc::new(Pixmap {
                width: w,
                height: h,
                pixels,
            }),
            left: 0,
            top: 0,
            opacity: 255,
        });
        page.push(Command::Backdrop {
            area: Area {
                left: 5.0,
                top: 2.0,
                right: 21.0,
                bottom: 14.0,
            },
            chain: Arc::new(Chain {
                filters: vec![Filter::Blur(3.0), Filter::Matrix(saturate)],
                margin: 10,
            }),
        });
        let expected: Vec<u8> = Cpu::alone()
            .execute(&page.finish())
            .pixels
            .iter()
            .flat_map(|p| p.premultiplied())
            .collect();
        assert_eq!(out, expected);
        assert_ne!(out, under, "the box changed");
        assert_eq!(&out[..4], &under[..4], "outside the box stays");
    }
}
