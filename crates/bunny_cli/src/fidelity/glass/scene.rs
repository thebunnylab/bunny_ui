//! A scene of the glass harness: the window's content in points and the
//! panes laid over it. `fidelity/glass/scenes/<name>.tsv` is read by the
//! reference, by bunny's app and here, so the three cannot disagree on
//! where a pane is.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{self, Error, Result};

/// The outline of a pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// A box whose four corners are circular arcs of the pane's radius.
    Rect,
    Capsule,
    Circle,
}

/// One pane, in points from the content's top left.
#[derive(Clone, Debug, PartialEq)]
pub struct Pane {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
    pub shape: Shape,
}

impl Pane {
    /// The radius that draws the outline: a capsule and a circle are a
    /// rounded box whose radius is half its shorter side.
    #[must_use]
    pub fn corner(&self) -> f64 {
        let half = self.width.min(self.height) / 2.0;
        match self.shape {
            Shape::Rect => self.radius.min(half),
            Shape::Capsule | Shape::Circle => half,
        }
    }

    /// How far the point is from the outline, in points: negative inside
    /// the pane, zero on its edge.
    #[must_use]
    pub fn distance(&self, x: f64, y: f64) -> f64 {
        let (half_width, half_height) = (self.width / 2.0, self.height / 2.0);
        let radius = self.corner();
        let across = (x - self.x - half_width).abs() - (half_width - radius);
        let down = (y - self.y - half_height).abs() - (half_height - radius);
        across.max(0.0).hypot(down.max(0.0)) + across.max(down).min(0.0) - radius
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    pub name: String,
    /// The file, as the two apps are told of it.
    pub path: PathBuf,
    pub width: f64,
    pub height: f64,
    pub panes: Vec<Pane>,
}

impl Scene {
    /// The content in device pixels at `scale`.
    #[must_use]
    pub fn pixels(&self, scale: u32) -> (u32, u32) {
        let side = |points: f64| (points * f64::from(scale)).round() as u32;
        (side(self.width), side(self.height))
    }
}

/// Reads a scene's lines.
///
/// # Errors
///
/// A line that is neither a comment, the window nor a pane of eight
/// tab-separated columns, by the line.
pub fn parse(name: &str, path: &Path, text: &str) -> std::result::Result<Scene, String> {
    let mut scene = Scene { name: name.to_owned(), path: path.to_path_buf(), width: 0.0, height: 0.0, panes: Vec::new() };
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let number = |index: usize| {
            fields
                .get(index)
                .and_then(|field| field.parse::<f64>().ok())
                .ok_or_else(|| format!("`{line}` wants a number in column {}", index + 1))
        };
        match fields[0] {
            "window" => {
                scene.width = number(1)?;
                scene.height = number(2)?;
            }
            "pane" if fields.len() == 8 => {
                let shape = match fields[7] {
                    "rect" => Shape::Rect,
                    "capsule" => Shape::Capsule,
                    "circle" => Shape::Circle,
                    other => return Err(format!("`{other}` is not rect, capsule or circle")),
                };
                scene.panes.push(Pane {
                    name: fields[1].to_owned(),
                    x: number(2)?,
                    y: number(3)?,
                    width: number(4)?,
                    height: number(5)?,
                    radius: number(6)?,
                    shape,
                });
            }
            _ => return Err(format!("cannot read `{line}`")),
        }
    }
    if scene.width <= 0.0 || scene.height <= 0.0 {
        return Err(String::from("no `window` line"));
    }
    Ok(scene)
}

/// The scenes of `dir`, by name; `only` keeps those it names.
///
/// # Errors
///
/// No folder, a scene that does not read, or a name `only` asks for that
/// no file has.
pub fn all(dir: &Path, only: &[&str]) -> Result<Vec<Scene>> {
    let mut scenes = Vec::new();
    let entries = fs::read_dir(dir).map_err(error::at(dir))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|file| file.to_str()).and_then(|file| file.strip_suffix(".tsv")) else {
            continue;
        };
        if !only.is_empty() && !only.contains(&name) {
            continue;
        }
        let text = fs::read_to_string(&path).map_err(error::at(&path))?;
        scenes.push(parse(name, &path, &text).map_err(|why| Error::new(format!("{}: {why}", path.display())))?);
    }
    scenes.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(missing) = only.iter().find(|name| !scenes.iter().any(|scene| scene.name == **name)) {
        return Err(Error::new(format!("no scene `{missing}`")).hint(format!("the scenes live in {}", dir.display())));
    }
    if scenes.is_empty() {
        return Err(Error::new(format!("no scene in {}", dir.display())));
    }
    Ok(scenes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(shape: Shape) -> Pane {
        Pane { name: String::from("p"), x: 100.0, y: 50.0, width: 200.0, height: 80.0, radius: 20.0, shape }
    }

    #[test]
    fn a_scene_reads_its_window_and_its_panes() {
        let text = "# a note\nwindow\t800\t600\npane\tcard\t60\t60\t320\t200\t28\trect\npane\tdot\t558\t210\t64\t64\t32\tcircle\n";
        let scene = parse("shapes", Path::new("shapes.tsv"), text).unwrap();
        assert_eq!(scene.pixels(2), (1600, 1200));
        assert_eq!(scene.panes.len(), 2);
        assert_eq!(scene.panes[1].shape, Shape::Circle);
        assert!(parse("x", Path::new("x"), "pane\tcard\t60\n").is_err());
        assert!(parse("x", Path::new("x"), "window\t800\t600\npane\ta\t0\t0\t1\t1\t0\toval\n").is_err());
        assert!(parse("x", Path::new("x"), "# nothing\n").is_err());
    }

    /// The distance is zero on the outline, negative inside by how deep,
    /// and a corner is measured from its arc, not from the box's corner.
    #[test]
    fn the_distance_follows_the_outline() {
        let rect = pane(Shape::Rect);
        assert!((rect.distance(200.0, 90.0) + 40.0).abs() < 1e-9, "the centre is half the short side deep");
        assert!(rect.distance(200.0, 50.0).abs() < 1e-9, "the top edge");
        assert!((rect.distance(200.0, 40.0) - 10.0).abs() < 1e-9, "ten points above");
        // the box's own corner lies outside the arc: 20·(√2 − 1) from it
        assert!((rect.distance(100.0, 50.0) - 20.0 * (2f64.sqrt() - 1.0)).abs() < 1e-9);
        let capsule = pane(Shape::Capsule);
        assert!((capsule.corner() - 40.0).abs() < 1e-9);
        assert!(capsule.distance(100.0, 90.0).abs() < 1e-9, "the tip of the capsule");
        assert!(capsule.distance(100.0, 50.0) > 10.0, "the box's corner is well outside a capsule");
    }
}
