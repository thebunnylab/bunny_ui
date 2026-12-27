//! Split at destination reads. Keep intermediate surfaces premultiplied, including
//! when a filter needs a snapshot of just the current bounded layer. The first read moves
//! the rest of the stream to the CPU.
use super::{
    Command, IntRect, Lowered, Lowerer, Op, Pixmap, Place, Run, Sampled, Sampling, SkiaBlit,
    Stream, Surface, surface_frame, whole,
};
use crate::render::web::draw::{Cpu, canvas::Canvas, program::STACK_DEPTH};
use std::cell::Cell;
use std::sync::Arc;

use crate::render::web::draw::{Filter, filters::blur_backdrop, gauss::Gauss};

/// Where the draws of a stream go: to `draw` when they hold work enough to repay its round
/// trip, else to the CPU, which draws the same bytes.
#[derive(Debug)]
pub(crate) struct Route {
    pub(crate) cpu: Cpu,
    pub(crate) draw: fn(&Lowered) -> Option<Pixmap>,
    pub(crate) worth: u64,
    /// How many draws went to `draw`.
    pub(crate) sent: Cell<usize>,
}

impl Route {
    fn draw(&self, lowered: &Lowered) -> Option<Pixmap> {
        if lowered.work() < self.worth {
            return Some(self.cpu.draw_lowered(lowered));
        }
        self.sent.set(self.sent.get() + 1);
        (self.draw)(lowered)
    }
}

pub(crate) fn render(cpu: Cpu, stream: &Stream, route: &Route) -> Option<Pixmap> {
    let surface = stream.surface();
    let mut state = Lowerer {
        place: Place::new(surface.area(), surface.grid()),
        frames: vec![surface_frame(surface)],
        ops: vec![],
    };
    let mut starts = vec![0];
    // Once a command needs a pass over the pixels drawn so far, the rest of the stream is
    // drawn on that pass's canvas: a further pass would only send its pixels back.
    let mut pass: Option<Canvas> = None;
    for command in stream.commands() {
        if let Some(canvas) = pass.as_mut() {
            on_pass(cpu, (&mut state, &mut starts), canvas, command, route)?;
            continue;
        }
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
                let pixels = route.draw(&Lowered {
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
        if let Command::Part {
            part,
            area,
            sampling: Sampling::Placed(tiling),
        } = command
        {
            let target = area.intersect(state.place.clip());
            if target.is_empty() || !part.sound() {
                continue;
            }
            if !state.place.shaped() && whole(target) {
                let place = (*tiling, state.place.base.left);
                let sampled = Sampled::part(part, *area, target, place);
                state.ops.push(Op::Image(Arc::new(sampled)));
                continue;
            }
        }
        let start = *starts.last()?;
        // Smooth resampling, and what is turned, is independent of the destination. Exact-size
        // smooth images use a different full-coverage write at interior pixels of a shaped
        // clip, and a pixel a raster image covers in part keeps of the destination what
        // `bitmap_over` rounds, which laying it from a clear canvas does not give back.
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
            Command::Part { sampling, .. } => matches!(sampling, Sampling::Smooth),
            Command::Warp(_) | Command::Project(_) => true,
            _ => false,
        };
        if source {
            let blank = Pixmap::new(frame.width(), frame.height());
            let mut canvas = Canvas::pass(frame, state.place.clone(), blank);
            run(cpu, &mut canvas, command, route)?;
            state.ops.push(Op::Prepared {
                image: Arc::new(canvas.into_raw()),
                replace: false,
            });
            continue;
        }
        let pixels = snapshot(route, frame, state.ops.split_off(start))?;
        pass = Some(Canvas::pass(frame, state.place.clone(), pixels));
        let canvas = pass.as_mut()?;
        on_pass(cpu, (&mut state, &mut starts), canvas, command, route)?;
    }
    let Some(canvas) = pass else {
        return route.draw(&Lowered {
            surface,
            ops: state.ops,
            raw: false,
        });
    };
    // Streams are balanced; one that is not is left to the CPU executor.
    (starts.len() == 1 && !canvas.layered()).then(|| canvas.finish())
}

/// Runs `command` on the canvas of a stream's pass. When the layer the pass started in ends,
/// the pixels of the layer under it are drawn and put under the canvas first.
fn on_pass(
    cpu: Cpu,
    (state, starts): (&mut Lowerer, &mut Vec<usize>),
    canvas: &mut Canvas,
    command: &Command,
    route: &Route,
) -> Option<()> {
    if matches!(command, Command::PopLayer(_) | Command::PopMasked(_))
        && !canvas.layered()
        && starts.len() > 1
    {
        let level = starts.pop()?;
        let parent = *starts.last()?;
        if !matches!(state.ops.get(level - 1), Some(Op::PushLayer(_))) {
            return None;
        }
        state.frames.pop();
        let mut ops = state.ops.split_off(parent);
        ops.truncate(level - 1 - parent);
        let frame = state.frame();
        canvas.open_under(frame, snapshot(route, frame, ops)?);
    }
    run(cpu, canvas, command, route)
}

/// The premultiplied pixels `ops` draw over `frame`, without a draw when there is nothing to
/// draw or when they are one picture of the frame already.
fn snapshot(route: &Route, frame: IntRect, mut ops: Vec<Op>) -> Option<Pixmap> {
    match ops.as_slice() {
        [] => return Some(Pixmap::new(frame.width(), frame.height())),
        [
            Op::Prepared {
                image,
                replace: true,
            },
        ] if (image.width, image.height) == (frame.width(), frame.height()) => {
            if let Some(Op::Prepared { image, .. }) = ops.pop() {
                return Some(Arc::unwrap_or_clone(image));
            }
        }
        _ => {}
    }
    route.draw(&Lowered {
        surface: Surface::Cropped { window: frame },
        ops,
        raw: true,
    })
}

/// Runs one command that the lowering left to the CPU on a pass canvas. Backdrop blurs are
/// still convolved by the route, and transformed groups are streams of their own.
fn run(cpu: Cpu, canvas: &mut Canvas, command: &Command, route: &Route) -> Option<()> {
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
                        pixels = route.draw(&Lowered {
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
        Command::Warp(w) => Cpu::warp(canvas, w, render(cpu, &w.stream, route)?),
        Command::Project(p) => Cpu::project(canvas, p, render(cpu, &p.stream, route)?),
        _ => cpu.run(canvas, command),
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::render::web::draw::area::Area;
    use crate::render::web::draw::backend::{Backend, difference};
    use crate::render::web::draw::color::Rgba;
    use crate::render::web::draw::command::Recorder;
    use crate::render::web::draw::lowered::lower;
    use crate::render::web::draw::resample::Tiling;
    use crate::render::web::draw::shapes::Rounded;
    use crate::render::web::vector::ChromeTiles;

    thread_local! {
        static DRAWS: Cell<usize> = const { Cell::new(0) };
    }

    fn counted(lowered: &Lowered) -> Option<Pixmap> {
        DRAWS.with(|draws| draws.set(draws.get() + 1));
        Some(Cpu::alone().draw_lowered(lowered))
    }

    fn area(left: f64, top: f64, right: f64, bottom: f64) -> Area {
        Area {
            left,
            top,
            right,
            bottom,
        }
    }

    fn rounded(at: f64) -> Command {
        Command::FillRounded {
            shape: Rounded::new(
                area(at, at * 0.5, at + 30.25, at * 0.5 + 21.5),
                [(6.5, 4.0); 4],
            ),
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "small"
            )]
            color: Rgba::new(200, at as u8, 40, 90 + at as u8),
        }
    }

    /// Draws `stream` through the passes, checking it against the CPU executor and that the
    /// lowering alone could not draw it; the draws it took.
    fn draws(stream: &Stream) -> usize {
        assert!(lower(stream).is_err());
        DRAWS.with(|draws| draws.set(0));
        let route = Route {
            cpu: Cpu::alone(),
            draw: counted,
            worth: 0,
            sent: Cell::new(0),
        };
        let drawn = render(Cpu::alone(), stream, &route).expect("drawn");
        assert_eq!(route.sent.get(), DRAWS.with(Cell::get));
        assert_eq!(difference(&Cpu::alone().execute(stream), &drawn), Ok(()));
        DRAWS.with(Cell::get)
    }

    #[test]
    fn rounded_fills_under_a_rounded_clip_take_one_snapshot() {
        let mut recorder = Recorder::new(Surface::Page {
            width: 120,
            height: 90,
            tiles: ChromeTiles::SOFTWARE,
        });
        recorder.push(Command::Fill {
            area: area(0.0, 0.0, 120.0, 90.0),
            color: Rgba::new(240, 240, 230, 255),
        });
        recorder.push(Command::PushRoundedClip(Rounded::new(
            area(4.5, 3.25, 113.0, 84.5),
            [(14.0, 9.0); 4],
        )));
        for at in 0..40 {
            recorder.push(rounded(f64::from(at) * 2.25));
            recorder.push(Command::Fill {
                area: area(10.0, f64::from(at), 60.5, f64::from(at) + 1.5),
                color: Rgba::new(10, 20, 30, 128),
            });
        }
        recorder.push(Command::PushLayer);
        recorder.push(rounded(7.0));
        recorder.push(Command::PopLayer(0.6));
        recorder.push(Command::PopClip);
        assert_eq!(draws(&recorder.finish()), 1);
    }

    #[test]
    fn a_pass_inside_layers_draws_each_layer_under_it_once() {
        let mut recorder = Recorder::new(Surface::Cropped {
            window: IntRect::new(10, 6, 110, 86),
        });
        recorder.push(Command::Fill {
            area: area(0.0, 0.0, 120.0, 90.0),
            color: Rgba::new(30, 120, 220, 200),
        });
        recorder.push(Command::PushBoundedLayer(IntRect::new(12, 8, 100, 80)));
        recorder.push(Command::Fill {
            area: area(14.25, 9.5, 90.0, 70.0),
            color: Rgba::new(220, 30, 60, 150),
        });
        recorder.push(Command::PushLayer);
        recorder.push(Command::PushRoundedClip(Rounded::new(
            area(16.0, 12.0, 96.0, 76.0),
            [(10.0, 10.0); 4],
        )));
        for at in 0..12 {
            recorder.push(rounded(f64::from(at) * 6.0 + 12.0));
        }
        recorder.push(Command::PopClip);
        recorder.push(Command::Fill {
            area: area(20.0, 20.0, 50.5, 40.0),
            color: Rgba::new(0, 90, 0, 77),
        });
        recorder.push(Command::PopLayer(0.7));
        recorder.push(rounded(30.0));
        recorder.push(Command::PopLayer(0.45));
        recorder.push(Command::Fill {
            area: area(40.0, 50.0, 100.0, 60.5),
            color: Rgba::new(250, 200, 0, 180),
        });
        // The inner layer holds nothing when the pass starts; each layer under it is drawn
        // once when the one over it ends, and the root ends on the canvas.
        assert_eq!(draws(&recorder.finish()), 2);
    }

    #[test]
    fn a_picture_covering_pixels_in_part_keeps_of_what_is_under_it_what_the_cpu_does() {
        let pixels = (0..24 * 18_u32)
            .map(|at| Rgba::opaque((at * 7) as u8, (at * 13) as u8, (at * 29) as u8))
            .collect();
        let image = Arc::new(Pixmap { width: 24, height: 18, pixels });
        let mut recorder = Recorder::new(Surface::Page {
            width: 120,
            height: 90,
            tiles: ChromeTiles::SOFTWARE,
        });
        recorder.push(Command::Fill {
            area: area(0.0, 0.0, 120.0, 90.0),
            color: Rgba::new(34, 51, 68, 255),
        });
        recorder.push(Command::Image {
            image,
            area: area(10.25, 7.75, 85.25, 64.25),
            sampling: Sampling::Placed(Tiling::PAGE),
        });
        draws(&recorder.finish());
    }
}
