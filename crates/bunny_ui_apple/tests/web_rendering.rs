#![cfg(all(target_os = "macos", feature = "web-renderer"))]

use bunny_ui::render::web::{Area, Backend, Command, Cpu, Recorder, Rgba, Rounded, Surface, lower};
use bunny_ui::render::web::{BoxShadow, Cast, Coverage, IntRect};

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
        },
        Surface::Window {
            window: IntRect::new(20, 10, 84, 58),
            layer: IntRect::new(0, 0, 120, 100),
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
fn unsupported_gpu_operations_keep_their_cpu_result() {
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
            .is_none()
    );
    let mut executor = Executor::Accelerated {
        cpu: Cpu::alone(),
        draw: bunny_ui_apple::metal::web::draw,
        audit: Some(&AUDIT),
    };
    assert_eq!(executor.execute(&stream), Cpu::alone().execute(&stream));
    assert_eq!(AUDIT.accelerated(), 0);
    let mut broken = Executor::Accelerated {
        cpu: Cpu::alone(),
        draw: |_| Some(Pixmap::new(1, 1)),
        audit: Some(&AUDIT),
    };
    assert_eq!(broken.execute(&stream), Cpu::alone().execute(&stream));
    assert_eq!(AUDIT.mismatched(), 1);
}
