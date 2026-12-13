//! Split at destination reads. Keep intermediate surfaces premultiplied, including
//! when a filter needs a snapshot of just the current bounded layer.
use super::{
    Command, Lowered, Lowerer, Op, Pixmap, Place, Run, Sampled, Sampling, SkiaBlit, Stream,
    Surface, surface_frame, whole,
};
use crate::render::web::draw::{Cpu, canvas::Canvas, plane::Plane, program::STACK_DEPTH};
use std::sync::Arc;

use crate::render::web::draw::{Filter, filters::blur_backdrop, gauss::Gauss};
type Draw = fn(&Lowered) -> Option<Pixmap>;

pub(crate) fn render(cpu: Cpu, stream: &Stream, draw: Draw) -> Option<Pixmap> {
    let surface = stream.surface();
    let mut state = Lowerer {
        place: Place::new(surface.area(), surface.grid()),
        frames: vec![surface_frame(surface)],
        ops: vec![],
    };
    let mut starts = vec![0];
    for command in stream.commands() {
        // Collapse groups from the inside out before a parent's pixel stack
        // would overflow. Opacity is applied exactly once, by the parent.
        let depth = starts.len() - 1;
        if matches!(command, Command::PopLayer(_)) && depth > 0 && depth.is_multiple_of(STACK_DEPTH)
        {
            let start = *starts.last()?;
            let frame = state.frame();
            if frame.is_empty() {
                state.ops.truncate(start);
            } else if state.ops[start..]
                .iter()
                .any(|op| matches!(op, Op::PushLayer(_)))
            {
                let pixels = draw(&Lowered {
                    surface: Surface::Cropped { window: frame },
                    ops: state.ops.split_off(start),
                    raw: true,
                })?;
                state.ops.push(Op::Prepared {
                    image: Arc::new(pixels),
                    replace: true,
                });
            }
        }
        let before = state.ops.len();
        if state.lower(command) {
            match state.frames.len().cmp(&starts.len()) {
                std::cmp::Ordering::Greater => starts.push(state.ops.len()),
                std::cmp::Ordering::Less => {
                    starts.pop();
                }
                std::cmp::Ordering::Equal => {}
            }
            continue;
        }
        // A compound shape can have emitted some sides before declining.
        state.ops.truncate(before);
        let frame = state.frame();
        if frame.is_empty() {
            if matches!(command, Command::PopMasked(_)) {
                state.lower(&Command::PopLayer(0.));
                starts.pop();
            }
            continue;
        }
        if let Command::Fill { area, color } = command {
            let mut runs: Vec<Run> = Vec::new();
            let (left, top) = (frame.left.max(0) as u32, frame.top.max(0) as u32);
            Canvas::fill_coverage(&state.place, *area, |x, y, coverage| {
                let (Some(x), Some(y)) = (x.checked_sub(left), y.checked_sub(top)) else {
                    return;
                };
                if x >= frame.width() || y >= frame.height() {
                    return;
                }
                if let Some(last) = runs
                    .last_mut()
                    .filter(|v| v.y == y && v.x + v.len == x && v.coverage == coverage)
                {
                    last.len += 1;
                } else {
                    runs.push(Run {
                        x,
                        y,
                        len: 1,
                        coverage,
                        blit: SkiaBlit::Run,
                    });
                }
            });
            state.ops.push(Op::Runs {
                color: *color,
                runs: runs.into(),
            });
            continue;
        }
        if let Command::Image {
            image,
            area,
            sampling: Sampling::Placed(tiling),
        } = command
        {
            let target = area.intersect(state.place.clip());
            if target.is_empty() || image.width == 0 || image.height == 0 {
                continue;
            }
            if !state.place.shaped() && whole(target) {
                state.ops.push(Op::Image(Arc::new(Sampled::new(
                    image,
                    *area,
                    target,
                    (*tiling, state.place.base.left),
                ))));
                continue;
            }
        }
        let start = *starts.last()?;
        let mut snapshot = || {
            let ops = state.ops.split_off(start);
            draw(&Lowered {
                surface: Surface::Cropped { window: frame },
                ops,
                raw: true,
            })
        };
        let blank = || Pixmap::new(frame.width(), frame.height());
        // Resampling is independent of the destination. Exact-size smooth images
        // use a different full-coverage write at interior pixels of a shaped clip.
        #[allow(clippy::float_cmp, reason = "matches Canvas::draw_whole")]
        let source = match command {
            Command::Image {
                area,
                image,
                sampling: Sampling::Smooth,
            } => {
                !(whole(*area)
                    && area.right - area.left == f64::from(image.width)
                    && area.bottom - area.top == f64::from(image.height))
            }
            Command::Warp(_) | Command::Project(_) | Command::Image { .. } => true,
            _ => false,
        };
        let pixels = if source { blank() } else { snapshot()? };
        let mut canvas = Canvas::pass(frame, state.place.clone(), pixels);
        match command {
            Command::Backdrop { area, chain } if matches!(&chain.filters[..],[Filter::Blur(sigma)] if Gauss::new(*sigma).is_some()) =>
            {
                let [Filter::Blur(sigma)] = chain.filters[..] else {
                    return None;
                };
                let (weights, bias, factor) = Gauss::new(sigma)?.kernel()?;
                let weights: Arc<[u32]> = weights.into();
                let mut ok = Some(());
                canvas.backdrop_with(*area, |bitmap| {
                    ok = blur_backdrop(bitmap, *area, chain.margin, |mut pixels| {
                        for vertical in [false, true] {
                            let surface = Surface::Plain {
                                width: pixels.width,
                                height: pixels.height,
                            };
                            let op = Op::Convolve {
                                image: Arc::new(pixels),
                                weights: weights.clone(),
                                bias,
                                factor,
                                vertical,
                            };
                            pixels = draw(&Lowered {
                                surface,
                                raw: true,
                                ops: vec![op],
                            })?;
                        }
                        Some(pixels)
                    });
                });
                ok?;
            }
            Command::Warp(w) => Cpu::warp(&mut canvas, w, render(cpu, &w.stream, draw)?),
            Command::Project(p) => Cpu::project(&mut canvas, p, render(cpu, &p.stream, draw)?),
            Command::PopMasked(masks) => {
                if starts.len() == 1 {
                    state.ops.push(Op::Prepared {
                        image: Arc::new(canvas.into_raw()),
                        replace: true,
                    });
                    continue;
                }
                let [left, top, width, height] = masks.window;
                let mut plane = Plane::new(left, top, width, height);
                for (layer, luminance) in &masks.layers {
                    plane.add_under(&render(cpu, layer, draw)?, *luminance);
                }
                let mut masked = Canvas::pass(frame, state.place.clone(), blank());
                masked.push_layer(None);
                masked.apply(&Op::Prepared {
                    image: Arc::new(canvas.into_raw()),
                    replace: true,
                });
                masked.pop_layer_masked(&plane);
                state.ops.push(Op::Prepared {
                    image: Arc::new(masked.into_raw()),
                    replace: true,
                });
                state.lower(&Command::PopLayer(1.0));
                starts.pop();
                continue;
            }
            _ => cpu.run(&mut canvas, command),
        }
        state.ops.push(Op::Prepared {
            image: Arc::new(canvas.into_raw()),
            replace: !source,
        });
    }
    draw(&Lowered {
        surface,
        ops: state.ops,
        raw: false,
    })
}
