//! The bunny half of the glass harness: bunny's glass over a picture.
//!
//! It reads the scene the reference reads and shows the same picture, a
//! device pixel for each pixel of the file, with one pane of
//! [`Glass`] where the reference lays one of the system's. There is no
//! text and no control, so what a capture differs by is the material.
//!
//! ```sh
//! glass-bunny --scene shapes.tsv --background grid@2x.png \
//!     --variant regular --scheme light [--knobs blur=12,refraction=16/24]
//! ```
//!
//! With `--offscreen cpu|gpu --out FILE --scale N` no window opens: the
//! frame is drawn by the rasterizer or by Metal into a target of its own
//! and written in the house raw format (`bnyr`, width, height, RGBA).
//! That is the picture a search over the knobs reads, with no screen in
//! the way.

#![cfg_attr(not(target_os = "macos"), allow(dead_code, unused_imports))]

use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;

use bunny_ui::prelude::*;

/// One pane of the scene, in points from the content's top left.
#[derive(Clone, Debug, PartialEq)]
struct Pane {
    name: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    radius: f64,
    shape: String,
}

impl Pane {
    /// The radius that draws the outline: a capsule and a circle are a
    /// rounded box whose radius is half its shorter side.
    fn corner(&self) -> f64 {
        match self.shape.as_str() {
            "capsule" | "circle" => self.width.min(self.height) / 2.0,
            _ => self.radius,
        }
    }
}

/// The window's content and its panes: `fidelity/glass/scenes/*.tsv`.
#[derive(Clone, Debug, PartialEq)]
struct Scene {
    width: f64,
    height: f64,
    panes: Vec<Pane>,
}

impl Scene {
    fn parse(text: &str) -> Result<Scene, String> {
        let mut scene = Scene { width: 0.0, height: 0.0, panes: Vec::new() };
        for line in text.lines() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            let number = |index: usize| -> Result<f64, String> {
                fields
                    .get(index)
                    .and_then(|field| field.parse::<f64>().ok())
                    .ok_or_else(|| format!("scene: `{line}` wants a number in column {}", index + 1))
            };
            match fields[0] {
                "window" => {
                    scene.width = number(1)?;
                    scene.height = number(2)?;
                }
                "pane" if fields.len() == 8 => scene.panes.push(Pane {
                    name: fields[1].to_owned(),
                    x: number(2)?,
                    y: number(3)?,
                    width: number(4)?,
                    height: number(5)?,
                    radius: number(6)?,
                    shape: fields[7].to_owned(),
                }),
                _ => return Err(format!("scene: cannot read `{line}`")),
            }
        }
        if scene.width <= 0.0 || scene.height <= 0.0 {
            return Err(String::from("scene: no `window` line"));
        }
        Ok(scene)
    }
}

/// `RRGGBBAA`, as the knobs spell a colour.
fn color(text: &str) -> Result<Color, String> {
    let value = u32::from_str_radix(text, 16).map_err(|_| format!("`{text}` is not RRGGBBAA"))?;
    if text.len() != 8 {
        return Err(format!("`{text}` is not RRGGBBAA"));
    }
    Ok(Color::hex_a(value))
}

fn real(text: &str) -> Result<f64, String> {
    text.parse::<f64>().map_err(|_| format!("`{text}` is not a number"))
}

/// The material a variant names, with the knobs laid over it:
/// `blur=12,tint=ffffff33,refraction=16/24,chromatic=0.1,`
/// `highlight=ffffffff/2/0.9,saturation=1.5,brightness=1`.
fn material(variant: &str, knobs: &str) -> Result<Option<Glass>, String> {
    let mut glass = match variant {
        "regular" => Glass::regular(),
        "clear" => Glass::clear(),
        "none" => return Ok(None),
        other => return Err(format!("unknown variant `{other}`")),
    };
    for knob in knobs.split(',').filter(|knob| !knob.is_empty()) {
        let (name, value) = knob.split_once('=').ok_or_else(|| format!("knob `{knob}` wants name=value"))?;
        let parts: Vec<&str> = value.split('/').collect();
        glass = match (name, parts.as_slice()) {
            ("blur", [sigma]) => glass.blur(real(sigma)?),
            ("tint", [tint]) => glass.tint(color(tint)?),
            ("refraction", [band, amount]) => glass.refraction(real(band)?, real(amount)?),
            ("chromatic", [amount]) => glass.chromatic(real(amount)?),
            ("highlight", [tint, band, intensity]) => glass.highlight(color(tint)?, real(band)?, real(intensity)?),
            ("saturation", [amount]) => glass.saturation(real(amount)?),
            ("brightness", [amount]) => glass.brightness(real(amount)?),
            _ => return Err(format!("cannot read the knob `{knob}`")),
        };
    }
    Ok(Some(glass))
}

/// The picture, and each pane over it where the scene puts it.
#[derive(Clone)]
struct Stage {
    scene: Rc<Scene>,
    picture: ImageSource,
    glass: Option<Glass>,
}

impl View for Stage {
    fn body(self) -> impl View {
        let (width, height) = (self.scene.width, self.scene.height);
        let mut layers = erased(image(self.picture.clone()).resizable().frame(width, height));
        if let Some(glass) = self.glass {
            for pane in &self.scene.panes {
                let pane = empty()
                    .frame(pane.width, pane.height)
                    .corner_radius(pane.corner())
                    .glass(glass)
                    .padding_edge(Edge::Leading, pane.x)
                    .padding_edge(Edge::Top, pane.y);
                layers = erased(zstack!(layers, pane).alignment(Alignment::TopLeading));
            }
        }
        layers.frame(width, height)
    }
}

/// `--name value` pairs, as a table.
fn arguments() -> Result<BTreeMap<String, String>, String> {
    let mut table = BTreeMap::new();
    let mut rest = std::env::args().skip(1);
    while let Some(name) = rest.next() {
        let key = name.strip_prefix("--").ok_or_else(|| format!("cannot read `{name}`"))?;
        let value = rest.next().ok_or_else(|| format!("`{name}` wants a value"))?;
        table.insert(key.to_owned(), value);
    }
    Ok(table)
}

const USAGE: &str = "usage: glass-bunny --scene FILE --background FILE [--variant regular|clear|none] \
[--scheme light|dark] [--knobs LIST] [--offscreen cpu|gpu --out FILE --scale N]";

#[cfg(target_os = "macos")]
fn run() -> Result<(), String> {
    use bunny_ui::layout::Size;
    use bunny_ui_macos::{CoreGraphicsImageEngine, CoreTextEngine, OffscreenGpu, WindowSpec};

    let asked = arguments()?;
    let need = |name: &str| asked.get(name).cloned().ok_or_else(|| USAGE.to_owned());
    let scene_path = need("scene")?;
    let scene = Scene::parse(&std::fs::read_to_string(&scene_path).map_err(|error| format!("{scene_path}: {error}"))?)?;
    let background = need("background")?;
    let bytes = std::fs::read(&background).map_err(|error| format!("{background}: {error}"))?;
    let glass = material(
        asked.get("variant").map_or("regular", String::as_str),
        asked.get("knobs").map_or("", String::as_str),
    )?;
    let dark = asked.get("scheme").is_some_and(|scheme| scheme == "dark");
    theme::install(if dark { Theme::dark() } else { Theme::light() });

    let size = Size { width: scene.width, height: scene.height };
    let stage = Stage { scene: Rc::new(scene), picture: ImageSource::from_bytes(bytes), glass };
    let text = Rc::new(CoreTextEngine::new());
    let images = Rc::new(CoreGraphicsImageEngine::new());
    let runtime = Runtime::new().text_engine(text.clone()).image_engine(images.clone());

    let Some(mode) = asked.get("offscreen") else {
        use bunny_ui::window::{DesktopPosition, DesktopSpace, WindowPlacement, WindowSize};

        let app = bunny_ui_macos::App::new();
        let window = app.open(WindowSpec::titled("glass bunny").size(size.width, size.height).fixed(), Rc::new(runtime), stage);
        // a window opens on the screen the keyboard is on; the picture was
        // made for the primary one, so that is where this one goes
        let place = |error| format!("cannot place the window: {error:?}");
        let content = WindowSize::new(size.width, size.height).map_err(place)?;
        let corner = DesktopPosition::new(140.0, 180.0, DesktopSpace::AppKitPoints).map_err(place)?;
        app.restore_placement(window, WindowPlacement::new(content, Some(corner))).map_err(place)?;
        println!("ready pid={}", std::process::id());
        app.run();
        return Ok(());
    };

    let out = need("out")?;
    let scale: usize = asked.get("scale").map_or(Ok(2), |scale| scale.parse()).map_err(|_| "--scale wants a whole number".to_owned())?;
    let physical = ((size.width.round() as usize) * scale, (size.height.round() as usize) * scale);
    // pictures are made at the scale the layout knows
    runtime.set_device_scale(scale as f64);
    let display = runtime.display_frame(&stage, size);
    let canvas = Color::WHITE;
    let rgba = match mode.as_str() {
        "cpu" => bunny_ui::raster::rasterize_with(&display, physical.0, physical.1, scale, canvas, &*text, &*images).to_rgba_bytes(),
        "gpu" => {
            let mut gpu = OffscreenGpu::new(physical.0, physical.1).ok_or("no Metal device for an offscreen target")?;
            gpu.present_wait(&display, scale, canvas, &*text, &*images);
            gpu.read_rgba()
        }
        other => return Err(format!("--offscreen wants cpu or gpu, not `{other}`")),
    };
    let raw = RawImages::encode(physical.0 as u32, physical.1 as u32, &rgba);
    std::fs::write(Path::new(&out), raw).map_err(|error| format!("{out}: {error}"))
}

#[cfg(target_os = "macos")]
fn main() {
    if let Err(why) = run() {
        eprintln!("glass-bunny: {why}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("glass-bunny: the glass harness compares against the system's glass, which only macOS has");
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scene_reads_its_window_and_its_panes() {
        let scene = Scene::parse("# a note\nwindow\t800\t600\npane\tcard\t60\t60\t320\t200\t28\trect\npane\tdot\t558\t210\t64\t64\t32\tcircle\n").unwrap();
        assert_eq!((scene.width, scene.height), (800.0, 600.0));
        assert_eq!(scene.panes.len(), 2);
        assert_eq!(scene.panes[0].corner(), 28.0);
        assert_eq!(scene.panes[1].corner(), 32.0);
        assert!(Scene::parse("pane\tcard\t60\n").is_err());
        assert!(Scene::parse("# nothing\n").is_err());
    }

    #[test]
    fn a_knob_moves_one_number_of_the_variant() {
        let glass = material("regular", "blur=12,refraction=10/20,tint=ffffff40").unwrap().unwrap();
        assert_eq!(glass.blur, Some(12.0));
        assert_eq!(glass.refraction, Some((10.0, 20.0)));
        assert_eq!(glass.tint, Some(Color::rgba(255, 255, 255, 0x40)));
        assert_eq!(glass.saturation, None);
        assert_eq!(material("none", "").unwrap(), None);
        assert!(material("regular", "blur").is_err());
        assert!(material("frosty", "").is_err());
    }
}
