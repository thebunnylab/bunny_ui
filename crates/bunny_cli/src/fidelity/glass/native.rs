//! The programs of the glass harness: built, run, and their windows
//! captured.
//!
//! Three programs stand behind a sweep. `glass-reference` shows the
//! system's glass and `glass-bunny` shows bunny's, each in a window of
//! its own over the same picture; `glass-capture` takes either window as
//! the window server composed it. One camera for both sides: whatever a
//! capture does to a pixel, it does to both.

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use super::scene::Scene;
use super::zones::Picture;
use crate::cargo::{self, Target};
use crate::error::{self, Error, Result};
use crate::formats::png;
use crate::process;

/// The three programs, built.
#[derive(Clone, Debug)]
pub struct Tools {
    pub reference: PathBuf,
    pub capture: PathBuf,
    pub bunny: PathBuf,
}

/// Builds what is stale: the two Swift programs with `swiftc`, bunny's
/// app with cargo.
///
/// # Errors
///
/// No `swiftc`, a program that does not compile, or a build that failed.
pub fn build(root: &Path, out: &Path) -> Result<Tools> {
    let bin = out.join("bin");
    fs::create_dir_all(&bin).map_err(error::at(&bin))?;
    let glass = root.join("fidelity/glass");
    let reference = swift(&glass.join("reference/GlassReference.swift"), &bin.join("glass-reference"))?;
    let capture = swift(&glass.join("capture/Capture.swift"), &bin.join("glass-capture"))?;
    let built = cargo::build(&cargo::Build {
        manifest: glass.join("app/Cargo.toml"),
        package: String::from("fidelity-glass"),
        what: Target::Bin(String::from("glass-bunny")),
        release: true,
        ..cargo::Build::default()
    })?;
    Ok(Tools { reference, capture, bunny: built.artifact })
}

/// Compiles one Swift source into `binary`, unless the binary is newer.
fn swift(source: &Path, binary: &Path) -> Result<PathBuf> {
    let modified = |path: &Path| fs::metadata(path).and_then(|about| about.modified()).ok();
    if let (Some(built), Some(written)) = (modified(binary), modified(source))
        && built > written
    {
        return Ok(binary.to_path_buf());
    }
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" };
    // the system's glass arrived with macOS 26
    let target = format!("{arch}-apple-macos26.0");
    let args = [
        "-O".as_ref(),
        "-swift-version".as_ref(),
        "5".as_ref(),
        "-parse-as-library".as_ref(),
        "-target".as_ref(),
        target.as_ref(),
        source.as_os_str(),
        "-o".as_ref(),
        binary.as_os_str(),
    ];
    let run = process::run("swiftc", &args, Duration::from_secs(600))
        .map_err(|why| Error::new(format!("swiftc: {why}")).hint("the reference is a Swift program: install Xcode or its command line tools"))?;
    if !run.ok() {
        return Err(Error::new(format!("{} does not compile:\n{}", source.display(), run.stderr.trim())));
    }
    Ok(binary.to_path_buf())
}

/// The `key=value` fields of a line the Swift programs print, tabs
/// between them.
fn fields(line: &str) -> Vec<(String, String)> {
    line.split('\t')
        .filter_map(|field| field.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

fn field<'a>(fields: &'a [(String, String)], key: &str) -> Option<&'a str> {
    fields.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str())
}

/// The screen the windows open on, and the settings that change the
/// system's glass.
#[derive(Clone, Debug)]
pub struct Screen {
    /// Device pixels per point.
    pub scale: u32,
    /// Everything the probe said, as it said it.
    pub about: Vec<(String, String)>,
}

impl Screen {
    #[must_use]
    pub fn about(&self, key: &str) -> Option<&str> {
        field(&self.about, key)
    }
}

/// Asks the camera what the main screen is.
///
/// # Errors
///
/// The probe did not run, or the screen's scale is not a whole number.
pub fn probe(tools: &Tools) -> Result<Screen> {
    let run = process::run(&tools.capture, &["--probe", "screen"], Duration::from_secs(30))
        .map_err(|why| Error::new(format!("glass-capture: {why}")))?;
    if !run.ok() {
        return Err(Error::new(format!("glass-capture --probe: {}", run.stderr.trim())));
    }
    let about = fields(run.stdout.trim());
    let scale = field(&about, "scale").and_then(|scale| scale.parse::<f64>().ok()).unwrap_or(0.0);
    if scale < 1.0 || scale.fract() != 0.0 {
        return Err(Error::new(format!("the main screen's scale is {scale}: the harness wants a whole number")));
    }
    Ok(Screen { scale: scale as u32, about })
}

/// What both apps are told: the scene, the picture, the material.
#[must_use]
pub fn arguments(scene: &Scene, background: &Path, variant: &str, scheme: &str) -> Vec<String> {
    vec![
        String::from("--scene"),
        scene.path.display().to_string(),
        String::from("--background"),
        background.display().to_string(),
        String::from("--variant"),
        variant.to_owned(),
        String::from("--scheme"),
        scheme.to_owned(),
    ]
}

/// A window's content, captured.
#[derive(Clone, Debug)]
pub struct Shot {
    pub picture: Picture,
    /// Two frames in a row held the same bytes.
    pub settled: bool,
    /// When it never settled: the largest channel difference between the
    /// last two frames.
    pub noise: u8,
    pub frames: u32,
}

/// A program that is killed when this goes away, however the capture
/// ends.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What a window must be while it is captured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    /// The front window, from before the capture until after it. The
    /// system draws its glass as a lens there and as a flat frosted sheet
    /// in every other window, so a reference that lost the focus is a
    /// picture of another material.
    Held,
    /// Wherever it lands: bunny draws one material.
    Any,
}

/// How often a window is opened again before the capture gives up: with
/// the pauses between, some five minutes of a screen that is busy with
/// something else.
const TRIES: usize = 40;

/// Why a capture did not come out.
enum Miss {
    /// The screen was busy — the window never reached it, or lost the
    /// focus: the same program a moment later may do.
    Again(String),
    Fatal(Error),
}

/// Runs `program` until its window is up, captures the window, stops the
/// program, and keeps the rows of the content: the title bar goes. A
/// window the screen had no room for — another Space in front, the focus
/// taken back by whoever is at the keyboard — is opened again, a `~`
/// printed for each time.
///
/// # Errors
///
/// The program never said `ready`, the camera failed — most often for
/// want of the Screen Recording permission — or the screen stayed busy.
pub fn window(tools: &Tools, program: &Path, args: &[String], content: (u32, u32), file: &Path, focus: Focus) -> Result<Shot> {
    let name = program.file_name().and_then(|name| name.to_str()).unwrap_or("the app").to_owned();
    let mut tries = 0;
    loop {
        match window_once(tools, program, &name, args, content, file, focus) {
            Ok(shot) => return Ok(shot),
            Err(Miss::Fatal(why)) => return Err(why),
            Err(Miss::Again(why)) => {
                tries += 1;
                if tries == TRIES {
                    return Err(Error::new(format!("{name}'s window could not be captured in {TRIES} tries: {why}"))
                        .hint("a sweep needs the main screen: its windows must come up on the Space in front, and the reference must keep the focus for the second its capture takes"));
                }
                print!("{}", crate::term::yellow("~"));
                let _ = std::io::Write::flush(&mut std::io::stdout());
                thread::sleep(Duration::from_secs(3));
            }
        }
    }
}

fn window_once(tools: &Tools, program: &Path, name: &str, args: &[String], content: (u32, u32), file: &Path, focus: Focus) -> std::result::Result<Shot, Miss> {
    let fatal = |message: String| Miss::Fatal(Error::new(message));
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|why| fatal(format!("{name}: {why}")))?;
    let said = Arc::new(Mutex::new(String::new()));
    if let Some(mut stderr) = child.stderr.take() {
        let said = Arc::clone(&said);
        thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            if let Ok(mut said) = said.lock() {
                *said = text;
            }
        });
    }
    let (lines, line) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        thread::spawn(move || {
            for text in BufReader::new(stdout).lines().map_while(std::result::Result::ok) {
                if lines.send(text).is_err() {
                    break;
                }
            }
        });
    }
    let running = Running(child);
    let ready = loop {
        match line.recv_timeout(Duration::from_secs(30)) {
            Ok(text) if text.starts_with("ready") => break fields(&text),
            Ok(_) => {}
            Err(_) => {
                drop(running);
                let why = said.lock().map(|said| said.trim().to_owned()).unwrap_or_default();
                return Err(fatal(format!("{name} never raised its window{}", if why.is_empty() { String::new() } else { format!(": {why}") })));
            }
        }
    };
    if focus == Focus::Held && (field(&ready, "active") != Some("true") || field(&ready, "key") != Some("true")) {
        return Err(Miss::Again(String::from("it did not get the focus")));
    }
    let pid = running.0.id().to_string();
    let capture = ["--pid".as_ref(), pid.as_ref(), "--out".as_ref(), file.as_os_str(), "--steady".as_ref(), "30".as_ref()];
    let run = process::run(&tools.capture, &capture, Duration::from_secs(120)).map_err(|why| fatal(format!("glass-capture: {why}")))?;
    // a window that lost the focus says so at once; give the line a moment
    thread::sleep(Duration::from_millis(150));
    let resigned = line.try_iter().any(|text| text.starts_with("resigned"));
    drop(running);
    if !run.ok() {
        let why = run.stderr.trim().to_owned();
        if why.contains("no window on screen") {
            return Err(Miss::Again(String::from("its window never reached the screen")));
        }
        // the camera's stream fails to start now and then on a busy system
        if why.contains("SCStreamErrorDomain") && !why.contains("declined") {
            return Err(Miss::Again(why));
        }
        return Err(Miss::Fatal(
            Error::new(format!("glass-capture could not take {name}'s window: {why}"))
                .hint("System Settings → Privacy & Security → Screen Recording must allow the program this runs in"),
        ));
    }
    if focus == Focus::Held && resigned {
        return Err(Miss::Again(String::from("it lost the focus while it was captured")));
    }
    let about = fields(run.stdout.trim());
    let bytes = fs::read(file).map_err(|why| fatal(format!("{}: {why}", file.display())))?;
    let (width, height, rgba) = png::decode(&bytes).map_err(Miss::Fatal)?;
    if width != content.0 || height < content.1 {
        // on another screen, or caught while it was still growing into place
        return Err(Miss::Again(format!("it was {width}×{height} pixels, the scene's content {}×{}", content.0, content.1)));
    }
    // the content is the bottom of the window; what is above is its bar
    let picture = Picture { width, height, rgba }.rows(height - content.1, content.1);
    Ok(Shot {
        picture,
        settled: field(&about, "settled") == Some("true"),
        noise: field(&about, "noise").and_then(|noise| noise.parse().ok()).unwrap_or(0),
        frames: field(&about, "frames").and_then(|frames| frames.parse().ok()).unwrap_or(0),
    })
}

/// bunny's frame with no window: drawn by the rasterizer (`cpu`) or by
/// Metal into a target of its own (`gpu`).
///
/// # Errors
///
/// The app failed, or what it wrote is not the house raw format.
pub fn offscreen(tools: &Tools, args: &[String], mode: &str, scale: u32, file: &Path) -> Result<Picture> {
    let mut all: Vec<String> = args.to_vec();
    all.extend(["--offscreen", mode, "--out"].map(str::to_owned));
    all.push(file.display().to_string());
    all.extend([String::from("--scale"), scale.to_string()]);
    let run = process::run(&tools.bunny, &all, Duration::from_secs(300)).map_err(|why| Error::new(format!("glass-bunny: {why}")))?;
    if !run.ok() {
        return Err(Error::new(format!("glass-bunny --offscreen {mode}: {}", run.stderr.trim())));
    }
    let bytes = fs::read(file).map_err(error::at(file))?;
    raw(&bytes).ok_or_else(|| Error::new(format!("{} is not a raw picture", file.display())))
}

/// The house raw format: `bnyr`, the width and the height as
/// little-endian u32, then the RGBA bytes.
fn raw(bytes: &[u8]) -> Option<Picture> {
    let header = bytes.get(..12)?;
    if &header[..4] != b"bnyr" {
        return None;
    }
    let width = u32::from_le_bytes(header[4..8].try_into().ok()?);
    let height = u32::from_le_bytes(header[8..12].try_into().ok()?);
    let rgba = bytes[12..].to_vec();
    (rgba.len() == width as usize * height as usize * 4).then_some(Picture { width, height, rgba })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_of_fields_reads_names_with_spaces() {
        let about = fields("scale=2.0\tscreen=Odyssey G50SF\tmacos=Version 27.0 (Build 26A425)\tsettled=true");
        assert_eq!(field(&about, "screen"), Some("Odyssey G50SF"));
        assert_eq!(field(&about, "macos"), Some("Version 27.0 (Build 26A425)"));
        assert_eq!(field(&about, "settled"), Some("true"));
        assert_eq!(field(&about, "noise"), None);
    }

    #[test]
    fn the_raw_format_is_a_header_and_the_pixels() {
        let mut bytes = b"bnyr".to_vec();
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&[1, 2, 3, 255, 4, 5, 6, 255]);
        let picture = raw(&bytes).unwrap();
        assert_eq!((picture.width, picture.height), (2, 1));
        assert_eq!(picture.rgba, [1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(raw(&bytes[..15]).is_none(), "a short file is refused");
        assert!(raw(b"nope").is_none());
    }
}
