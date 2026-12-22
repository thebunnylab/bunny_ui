#![cfg(all(target_os = "macos", feature = "web-renderer"))]

use bunny_ui::render::web::{Area, Backend, Command, Cpu, Recorder, Rgba, Rounded, Surface, lower};
use bunny_ui::render::web::{BoxShadow, Cast, Coverage, IntRect};
use bunny_ui::render::web::vector::ChromeTiles;

#[test]
fn metal_web_pixels_match_cpu_for_translucent_curves_and_clips() {
    let mut gpu = bunny_ui_apple::metal::web::Renderer::new().expect("Metal device");
    for alpha in [1, 63, 127, 128, 190, 254, 255] {
        let mut recording = Recorder::new(Surface::Plain {
            width: 64,
            height: 48,
        });
        recording.push(Command::Fill {
            area: Area {
                left: 0.0,
                top: 0.0,
                right: 64.0,
                bottom: 48.0,
            },
            color: Rgba::new(50, 140, 210, 170),
        });
        recording.push(Command::PushClip(Area {
            left: 3.0,
            top: 2.0,
            right: 61.0,
            bottom: 43.0,
        }));
        for offset in [0.0, 0.25, 0.5, 0.75] {
            recording.push(Command::FillRounded {
                shape: Rounded::new(
                    Area {
                        left: 1.0 + offset,
                        top: 5.0 + offset,
                        right: 38.0 + offset,
                        bottom: 46.0,
                    },
                    [(8.0, 12.0); 4],
                ),
                color: Rgba::new(210, 30, 60, alpha),
            });
        }
        recording.push(Command::PopClip);
        let stream = recording.finish();
        let expected = Cpu::alone().execute(&stream);
        let actual = gpu
            .draw(&lower(&stream).expect("integer drawing"))
            .expect("GPU execution");
        assert_eq!(expected, actual, "alpha {alpha}");
    }
}

#[test]
fn metal_web_glyph_masks_and_shadows_match_at_every_coverage_in_cropped_tiles() {
    let mut gpu = bunny_ui_apple::metal::web::Renderer::new().expect("Metal device");
    let surfaces = [
        Surface::Plain {
            width: 64,
            height: 48,
        },
        Surface::Page {
            width: 64,
            height: 48,
            tiles: ChromeTiles::SOFTWARE,
        },
        Surface::Window {
            window: IntRect::new(20, 10, 84, 58),
            layer: IntRect::new(0, 0, 120, 100),
            tiles: ChromeTiles::SOFTWARE,
        },
        Surface::Cropped {
            window: IntRect::new(20, 10, 84, 58),
        },
    ];
    let mask = std::sync::Arc::new(Coverage {
        width: 16,
        height: 16,
        alpha: (0..=255).collect(),
    });
    for surface in surfaces {
        for color in [
            Rgba::BLACK,
            Rgba::WHITE,
            Rgba::new(210, 70, 35, 127),
            Rgba::new(0, 0, 0, 254),
        ] {
            let mut recording = Recorder::new(surface);
            recording.push(Command::Fill {
                area: Area {
                    left: 0.0,
                    top: 0.0,
                    right: 100.0,
                    bottom: 100.0,
                },
                color: Rgba::new(50, 140, 210, 170),
            });
            recording.push(Command::Glyph {
                mask: mask.clone(),
                left: 17,
                top: 8,
                color,
            });
            let shape = Rounded::new(
                Area {
                    left: 35.0,
                    top: 23.0,
                    right: 58.0,
                    bottom: 40.0,
                },
                [(4.0, 4.0); 4],
            );
            for cast in [
                Cast::Outer {
                    shape,
                    square: false,
                },
                Cast::Inset {
                    hole: shape,
                    offset: (0.0, 0.0),
                },
            ] {
                recording.push(Command::Shadow(
                    BoxShadow {
                        element: shape,
                        cast,
                        sigma: 3.0,
                        color,
                    }
                    .into(),
                ));
            }
            let stream = recording.finish();
            let expected = Cpu::alone().execute(&stream);
            let actual = gpu
                .draw(&lower(&stream).expect("integer drawing"))
                .expect("GPU execution");
            assert_eq!(expected, actual, "{surface:?}, {color:?}");
        }
    }
}

#[test]
fn metal_composites_layers_and_audit_detects_wrong_pixels() {
    use bunny_ui::render::web::{Executor, Pixmap, Tally};
    static AUDIT: Tally = Tally::new();
    let mut recording = Recorder::new(Surface::Plain {
        width: 2,
        height: 2,
    });
    recording.push(Command::PushLayer);
    recording.push(Command::Fill {
        area: Area {
            left: 0.0,
            top: 0.0,
            right: 2.0,
            bottom: 2.0,
        },
        color: Rgba::new(30, 70, 90, 160),
    });
    recording.push(Command::PopLayer(0.6));
    let stream = recording.finish();
    let mut gpu = bunny_ui_apple::metal::web::Renderer::new().expect("Metal device");
    assert!(
        gpu.draw(&lower(&stream).expect("integer drawing"))
            .is_some()
    );
    bunny_ui::render::web::route_below(0);
    let mut executor = Executor::Accelerated {
        cpu: Cpu::alone(),
        draw: bunny_ui_apple::metal::web::draw,
        audit: Some(&AUDIT),
    };
    assert_eq!(executor.execute(&stream), Cpu::alone().execute(&stream));
    assert_eq!(AUDIT.accelerated(), 1);
    let mut broken = Executor::Accelerated {
        cpu: Cpu::alone(),
        draw: |_| Some(Pixmap::new(1, 1)),
        audit: Some(&AUDIT),
    };
    assert_eq!(broken.execute(&stream), Cpu::alone().execute(&stream));
    assert_eq!(AUDIT.mismatched(), 1);
}

#[test]
fn metal_nested_layers_and_backdrop_passes_preserve_premultiplied_bytes() {
    use bunny_ui::render::web::{Chain, Executor, Filter, Tally};
    static AUDIT: Tally = Tally::new();
    bunny_ui::render::web::route_below(0);
    let mut executor = Executor::Accelerated {
        cpu: Cpu::alone(),
        draw: bunny_ui_apple::metal::web::draw,
        audit: Some(&AUDIT),
    };
    for (i, sigma) in [1., 2., 3., 6.25, 10.].into_iter().enumerate() {
        let mut recording = Recorder::new(Surface::Cropped {
            window: IntRect::new(3, 4, 87, 75),
        });
        let area = Area {
            left: 3.,
            top: 4.,
            right: 87.,
            bottom: 75.,
        };
        recording.push(Command::Fill {
            area,
            color: Rgba::new(128, 30, 205, 190),
        });
        recording.push(Command::PushBoundedLayer(IntRect::new(7, 9, 69, 70)));
        recording.push(Command::PushLayer);
        for at in 0..12 {
            let x = f64::from(at) * 5. + 7.;
            recording.push(Command::Fill {
                area: Area {
                    left: x,
                    right: x + 3.75,
                    top: 12.,
                    bottom: 68.,
                },
                color: Rgba::new(45, 210, 85, at * 19),
            });
        }
        recording.push(Command::PopLayer(0.7));
        let glass = Area {
            left: 9.25,
            top: 17.,
            right: 68.5,
            bottom: 62.,
        };
        recording.push(Command::PushRoundedClip(Rounded::new(glass, [(7., 7.); 4])));
        recording.push(Command::Backdrop {
            area: glass,
            chain: Chain {
                filters: vec![Filter::Blur(sigma)],
                margin: 32,
            }
            .into(),
        });
        recording.push(Command::PopClip);
        recording.push(Command::PopLayer(0.35));
        let stream = recording.finish();
        assert_eq!(executor.execute(&stream), Cpu::alone().execute(&stream));
        assert_eq!(AUDIT.accelerated(), i + 1);
        assert_eq!(AUDIT.mismatched(), 0, "sigma {sigma}");
    }
}

#[test]
fn deep_layers_split_into_metal_passes_without_rounding_between_groups() {
    use bunny_ui::render::web::{Executor, Tally};
    static AUDIT: Tally = Tally::new();
    let mut recording = Recorder::new(Surface::Plain {
        width: 17,
        height: 19,
    });
    for i in 0..42 {
        recording.push(Command::PushLayer);
        recording.push(Command::Fill {
            area: Area {
                left: 0.25,
                top: 0.5,
                right: 16.75,
                bottom: 18.,
            },
            color: Rgba::new(137, i * 6, 117, 93),
        });
    }
    for i in 0..42 {
        recording.push(Command::PopLayer(if i == 1 { 0. } else { 0.71 }));
    }
    let stream = recording.finish();
    bunny_ui::render::web::route_below(0);
    let mut executor = Executor::Accelerated {
        cpu: Cpu::alone(),
        draw: bunny_ui_apple::metal::web::draw,
        audit: Some(&AUDIT),
    };
    assert_eq!(executor.execute(&stream), Cpu::alone().execute(&stream));
    assert_eq!(AUDIT.accelerated(), 1);
    assert_eq!(AUDIT.mismatched(), 0);
}

#[test]
fn metal_images_match_cpu_at_tile_boundaries_with_all_source_alphas() {
    use bunny_ui::render::web::{Executor, Pixmap, Sampling, Tally, Tiling};
    use std::sync::Arc;
    static AUDIT: Tally = Tally::new();
    bunny_ui::render::web::route_below(0);
    let mut executor = Executor::Accelerated {
        cpu: Cpu::alone(),
        draw: bunny_ui_apple::metal::web::draw,
        audit: Some(&AUDIT),
    };
    let mut bitmap = Pixmap::new(321, 57);
    for (i, p) in bitmap.pixels.iter_mut().enumerate() {
        let [a, b, ..] = i.to_le_bytes();
        *p = Rgba::new(a.wrapping_mul(17), b.wrapping_add(83), 255 - a, a);
    }
    let image = Arc::new(bitmap);
    for (i, sampling) in [
        Sampling::Mipmap(Tiling::PAGE),
        Sampling::Placed(Tiling::PAGE),
        Sampling::Smooth,
    ]
    .into_iter()
    .enumerate()
    {
        for (j, clipped) in [false, true].into_iter().enumerate() {
            let mut recording = Recorder::new(Surface::Cropped {
                window: IntRect::new(12, 7, 318, 59),
            });
            recording.push(Command::Fill {
                area: Area {
                    left: 0.,
                    top: 0.,
                    right: 321.,
                    bottom: 64.,
                },
                color: Rgba::new(98, 43, 228, 210),
            });
            recording.push(Command::PushBoundedLayer(IntRect::new(27, 13, 293, 55)));
            recording.push(Command::Pixels {
                image: image.clone(),
                left: -5,
                top: 6,
                alpha: 187,
            });
            if clipped {
                recording.push(Command::PushClip(Area {
                    left: 29.5,
                    top: 17.25,
                    right: 277.75,
                    bottom: 51.75,
                }));
            }
            recording.push(Command::Image {
                image: image.clone(),
                area: Area {
                    left: 2.,
                    top: 4.,
                    right: 323.,
                    bottom: 61.,
                },
                sampling,
            });
            recording.push(Command::Image {
                image: image.clone(),
                area: Area {
                    left: 17.25,
                    top: 6.,
                    right: 295.75,
                    bottom: 57.,
                },
                sampling,
            });
            if clipped {
                recording.push(Command::PopClip);
            }
            recording.push(Command::PopLayer(0.68));
            let stream = recording.finish();
            assert_eq!(executor.execute(&stream), Cpu::alone().execute(&stream));
            assert_eq!(AUDIT.accelerated(), i * 2 + j + 1);
            assert_eq!(AUDIT.mismatched(), 0, "{sampling:?}, clipped={clipped}");
        }
    }
}

#[test]
fn metal_streams_that_turn_to_the_cpu_midway_match_cpu_in_and_out_of_layers() {
    use bunny_ui::render::web::{Executor, Pixmap, Sampling, Tally};
    use std::sync::Arc;
    static AUDIT: Tally = Tally::new();
    bunny_ui::render::web::route_below(0);
    let mut executor = Executor::Accelerated {
        cpu: Cpu::alone(),
        draw: bunny_ui_apple::metal::web::draw,
        audit: Some(&AUDIT),
    };
    let area = |left: f64, top: f64, right: f64, bottom: f64| Area {
        left,
        top,
        right,
        bottom,
    };
    let rounded = |at: f64, alpha: u8| Command::FillRounded {
        shape: Rounded::new(
            area(at, at * 0.5, at + 31.25, at * 0.5 + 19.5),
            [(7.5, 5.0); 4],
        ),
        color: Rgba::new(190, 60, 30, alpha),
    };
    let mut bitmap = Pixmap::new(23, 17);
    for (i, p) in bitmap.pixels.iter_mut().enumerate() {
        let [a, ..] = i.to_le_bytes();
        *p = Rgba::new(a.wrapping_mul(29), 255 - a, a.wrapping_add(90), a | 3);
    }
    let image = Arc::new(bitmap);
    let mask = Arc::new(Coverage {
        width: 16,
        height: 16,
        alpha: (0..=255).collect(),
    });
    for (i, depth) in [0, 1, 3].into_iter().enumerate() {
        let mut recording = Recorder::new(Surface::Window {
            window: IntRect::new(20, 10, 150, 98),
            layer: IntRect::new(0, 0, 200, 120),
            tiles: ChromeTiles::SOFTWARE,
        });
        recording.push(Command::Fill {
            area: area(0., 0., 200., 120.),
            color: Rgba::new(240, 236, 228, 255),
        });
        for level in 0..depth {
            let inset = 22. + f64::from(level) * 3.;
            recording.push(Command::PushBoundedLayer(IntRect::new(
                inset as i32,
                inset as i32 - 8,
                148 - level * 3,
                96 - level * 2,
            )));
            recording.push(Command::Fill {
                area: area(inset + 0.5, inset - 6.25, 120., 80.75),
                color: Rgba::new(30, 90 + level as u8 * 40, 200, 140),
            });
        }
        recording.push(Command::PushRoundedClip(Rounded::new(
            area(24.5, 13.25, 146., 94.5),
            [(12., 9.); 4],
        )));
        for at in 0..10 {
            let x = f64::from(at) * 9. + 21.;
            recording.push(rounded(x, 60 + at as u8 * 19));
            recording.push(Command::Glyph {
                mask: mask.clone(),
                left: x as i64 + 3,
                top: 40,
                color: Rgba::new(10, 10, 10, 230),
            });
            recording.push(Command::Image {
                image: image.clone(),
                area: area(x + 0.5, 60.25, x + 20.75, 77.),
                sampling: Sampling::Smooth,
            });
        }
        recording.push(Command::PopClip);
        for level in 0..depth {
            recording.push(rounded(40. + f64::from(level) * 5., 120));
            recording.push(Command::PopLayer(0.4 + f64::from(level) * 0.2));
        }
        recording.push(Command::Fill {
            area: area(30.25, 70., 140., 82.5),
            color: Rgba::new(0, 120, 60, 170),
        });
        let stream = recording.finish();
        assert!(lower(&stream).is_err());
        assert_eq!(executor.execute(&stream), Cpu::alone().execute(&stream));
        assert_eq!(AUDIT.accelerated(), i + 1);
        assert_eq!(AUDIT.mismatched(), 0, "depth {depth}");
    }
}

#[test]
fn metal_pictures_kept_for_later_draws_match_cpu_after_the_arena_empties() {
    use bunny_ui::render::web::{Pixmap, Sampling, Tiling};
    use std::sync::Arc;
    let mut gpu = bunny_ui_apple::metal::web::Renderer::new().expect("Metal device");
    let pictures: Vec<Arc<Pixmap>> = (0..6_u8)
        .map(|seed| {
            let mut bitmap = Pixmap::new(2048, 1024);
            for (i, p) in bitmap.pixels.iter_mut().enumerate() {
                let [a, b, ..] = i.to_le_bytes();
                *p = Rgba::new(a ^ seed, b.wrapping_mul(seed | 1), seed * 40, a | seed);
            }
            Arc::new(bitmap)
        })
        .collect();
    for index in [0, 1, 2, 3, 4, 5, 0, 5, 5] {
        let mut recording = Recorder::new(Surface::Window {
            window: IntRect::new(700, 300, 764, 348),
            layer: IntRect::new(0, 0, 2048, 1024),
            tiles: ChromeTiles::SOFTWARE,
        });
        recording.push(Command::Fill {
            area: Area {
                left: 0.,
                top: 0.,
                right: 64.,
                bottom: 48.,
            },
            color: Rgba::new(250, 250, 240, 255),
        });
        recording.push(Command::Image {
            image: pictures[index].clone(),
            area: Area {
                left: -700.,
                top: -300.,
                right: 1348.,
                bottom: 724.,
            },
            sampling: Sampling::Mipmap(Tiling::PAGE),
        });
        let stream = recording.finish();
        let lowered = lower(&stream).expect("integer drawing");
        assert!(lowered.work() > 0);
        let actual = gpu.draw(&lowered).expect("GPU execution");
        assert_eq!(Cpu::alone().execute(&stream), actual, "picture {index}");
        drop((lowered, stream));
        assert_eq!(Arc::strong_count(&pictures[index]), 1, "picture {index} kept");
    }
}
