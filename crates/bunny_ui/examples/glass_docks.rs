//! The docks of a drawing program in fused glass, painted by the
//! rasterizer to raw RGBA: `cargo run --example glass_docks -- <seam> <out>`.
use bunny_ui_core::layout::{Color, Glass, Size};
use bunny_ui_core::prelude::*;
use bunny_ui_core::raster::rasterize_scaled;

const W: f64 = 900.0;
const H: f64 = 560.0;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let view = scene(&args[0]);
    let size = Size { width: W, height: H };
    let display = Runtime::new().display_frame(&view, size);
    let bitmap = rasterize_scaled(&display, W as usize * 2, H as usize * 2, 2, Color::hex(0x5B_6880));
    std::fs::write(&args[1], bitmap.to_rgba_bytes()).expect("written");
}

fn at(x: f64, y: f64, w: f64, h: f64, view: impl View) -> Erased {
    erased(view.frame_aligned(w, h, Alignment::TopLeading).position(x, y))
}

fn scene(which: &str) -> Erased {
    let line = Color::rgba(200, 210, 230, 70);
    let mut under: Vec<Erased> = vec![at(0.0, 0.0, W, H, rectangle().background_gradient(
        Gradient::linear(Color::hex(0x6F_7D99), Color::hex(0x4A_566E))).foreground_color(Color::rgba(0,0,0,0)))];
    for i in 0..24 {
        under.push(at(f64::from(i) * 40.0, 0.0, 1.5, H, rectangle().foreground_color(line)));
        under.push(at(0.0, f64::from(i) * 40.0, W, 1.5, rectangle().foreground_color(line)));
    }
    for (x, y, w, h, c) in [
        (20.0, 60.0, 120.0, 90.0, 0xE8_4B4B), (240.0, 20.0, 160.0, 100.0, 0xE8_A93C),
        (600.0, 40.0, 180.0, 160.0, 0x4B_C17A), (30.0, 300.0, 200.0, 60.0, 0x3B_A8D8),
        (560.0, 330.0, 260.0, 60.0, 0x8B_5CF6), (300.0, 480.0, 240.0, 70.0, 0xE8_4B92),
    ] {
        under.push(at(x, y, w, h, rectangle().foreground_color(Color::hex(c))));
    }
    let glass = Glass::regular().blur(5.0).tint(Color::rgba(22, 27, 40, 150)).refraction(26.0, 72.0)
        .chromatic(0.12).highlight(Color::WHITE, 2.0, 1.3).saturation(1.5).brightness(0.62);
    let apart = which == "apart";
    let pane = |x: f64, y: f64, w: f64, h: f64| {
        let past = |edge: bool| if edge { 64.0 } else { 0.0 };
        let (l, u, r, d) = (past(x < 1.0), past(y < 1.0), past(x + w > W - 1.0), past(y + h > H - 1.0));
        let pane = rectangle().foreground_color(Color::rgba(0, 0, 0, 0)).frame(w + l + r, h + u + d).glass(glass);
        let pane = if apart { erased(pane.border(Color::rgba(255, 255, 255, 46), 1.0)) } else { erased(pane) };
        at(x - l, y - u, w + l + r, h + u + d, pane)
    };
    let foot = H - 25.0;
    let docks = zstack(vec![
        pane(0.0, 0.0, W, 40.0), pane(0.0, 41.0, W, 32.0), pane(0.0, 74.0, 44.0, foot - 74.0),
        pane(45.0, 74.0, 34.0, foot - 74.0), pane(660.0, 74.0, 200.0, foot - 74.0),
        pane(861.0, 74.0, 39.0, foot - 74.0), pane(0.0, foot + 1.0, W, 24.0),
    ]).alignment(Alignment::TopLeading);
    let docks = match which {
        "apart" => erased(docks),
        "step" => erased(glass_container(docks).seam(GlassSeam::step())),
        "smooth" => erased(glass_container(docks).seam(GlassSeam::smooth())),
        _ => erased(glass_container(docks)),
    };
    let label = |x: f64, y: f64, words: &'static str| at(x, y, 300.0, 20.0, text(words).foreground_color(Color::hex(0xEF_EEE9)));
    under.push(docks);
    under.push(label(90.0, 12.0, "Arquivo   Editar   Ver   Plantas"));
    under.push(label(14.0, 50.0, "Girar a vista"));
    under.push(label(680.0, 90.0, "Testar"));
    erased(zstack(under).alignment(Alignment::TopLeading).frame_aligned(W, H, Alignment::TopLeading))
}
