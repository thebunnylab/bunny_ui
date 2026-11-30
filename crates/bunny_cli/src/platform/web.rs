//! The browser: the app built for wasm, the page put together
//! around it — the project's `web/`, the framework's glue — and served.
//!
//! The glue comes from the `bunny-ui-web` cargo resolved for this very
//! build, so the page and the wasm always speak the same ABI; `bunny`
//! checks the two numbers anyway, before a browser shows a mismatch.

use std::fs;
use std::path::{Path, PathBuf};

use super::Options;
use crate::cargo::{self, Target};
use crate::error::{self, Error, Result};
use crate::project::Project;
use crate::template::{self, Escape};
use crate::templates;
use crate::wasm;

pub const TARGET: &str = "wasm32-unknown-unknown";

/// The wasm's stack: eight megabytes.
///
/// Rust links the target with one, and a screen of real size — a month
/// of a calendar, a dashboard, a dozen stacks deep with their modifiers —
/// lays out deeper than that: the page dies with "memory access out of
/// bounds" before it draws. Linear memory costs nothing until touched.
#[must_use]
pub fn stack_args() -> Vec<String> {
    vec![String::from("-C"), String::from("link-arg=-zstack-size=8388608")]
}

/// Which glue the page boots the wasm with — by the entry it exports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// `main` or `start`: the framework paints every pixel.
    Canvas,
    /// `start_dom`: the framework lowers to HTML elements.
    Dom,
}

impl Mode {
    /// The glue scripts, in the order the page loads them.
    pub fn scripts(self) -> &'static [&'static str] {
        match self {
            Mode::Canvas => &["surface.js", "glue_gl.js", "glue.js"],
            Mode::Dom => &["glue_gl.js", "glue_dom.js"],
        }
    }
}

/// A page ready to serve.
pub struct Site {
    pub dir: PathBuf,
    pub mode: Mode,
    /// The wasm's file name in `dir`.
    pub wasm: String,
    /// The startup export called by the loader.
    pub entry: &'static str,
}

/// Builds the app for the browser and assembles its page. `dev` adds the
/// script that reloads the page and reports its errors to `bunny run`.
pub fn build(project: &Project, options: &Options, dev: bool) -> Result<Site> {
    let uses_run_entry = project.uses_run_entry();
    let target = if uses_run_entry || !project.has_lib {
        Target::Bin(project.require_bin()?.to_string())
    } else {
        Target::CdylibLib
    };
    let release = options.release;
    let built = cargo::build(&cargo::Build {
        manifest: project.manifest.clone(),
        package: project.package.clone(),
        what: target,
        release,
        profile: (release && project.has_web_profile()).then(|| String::from("web")),
        target: Some(TARGET.to_string()),
        features: options.features.clone(),
        env: project.build_env(),
        rustc_args: stack_args(),
        quiet: false,
        diagnostics: cargo::Diagnostics::Render,
    })?;
    let bytes = fs::read(&built.artifact).map_err(error::at(&built.artifact))?;
    let exports = wasm::exports(&bytes).map_err(|why| Error::new(format!("{}: {why}", built.artifact.display())))?;
    let has_export = |expected: &str| exports.iter().any(|name| name == expected);
    let (entry, mode) = if uses_run_entry && has_export("main") {
        ("main", Mode::Canvas)
    } else if has_export("start") {
        ("start", Mode::Canvas)
    } else if has_export("start_dom") {
        ("start_dom", Mode::Dom)
    } else {
        return Err(Error::new("the wasm exports no Bunny UI entry for the page to call")
            .hint("call `bunny_ui::run(home)` from src/main.rs"));
    };
    let glue = package_dir(&built.packages, "bunny_ui_web")
        .map(|dir| dir.join("glue"))
        .filter(|dir| dir.is_dir())
        .ok_or_else(|| Error::new("no web glue: the app does not build bunny-ui's web shell")
            .hint("depend on `bunny-ui` with its default features"))?;
    check_abi(&glue, package_dir(&built.packages, "bunny_ui_core").as_deref(), mode)?;

    let dir = project.out_dir("web", "site", release);
    super::fresh_dir(&dir)?;
    for script in mode.scripts().iter().chain(&["media.js"]) {
        let from = glue.join(script);
        if from.is_file() {
            fs::copy(&from, dir.join(script)).map_err(error::at(&from))?;
        }
    }
    let wasm_name = built.artifact.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    fs::write(dir.join(&wasm_name), &bytes).map_err(error::at(&dir))?;
    let web = project.platform_dir("web")?;
    copy_tree(&web, &dir, &web.join("index.html"))?;
    // each build's files under the same names, a stamp in the query: the
    // browser fetches them again after a build
    let stamp = format!("{:08x}", templates::fnv64(&bytes) as u32);
    let scripts: Vec<String> = mode.scripts().iter().map(|script| format!("{script}?v={stamp}")).collect();
    let template = fs::read_to_string(web.join("index.html")).map_err(error::at(&web))?;
    let page = page(&template, &project.name, &format!("{wasm_name}?v={stamp}"), entry, &scripts, dev)?;
    fs::write(dir.join("index.html"), page).map_err(error::at(&dir))?;
    Ok(Site { dir, mode, wasm: wasm_name, entry })
}

/// The project's page with its markers filled: the name, and the scripts
/// that boot the wasm — `wasm` and `scripts` as the page names them.
pub fn page(template_text: &str, name: &str, wasm: &str, entry: &str, scripts: &[String], dev: bool) -> Result<String> {
    if !template_text.contains("id=\"app\"") {
        return Err(Error::new("web/index.html has no element with id=\"app\"").hint("the app draws into <div id=\"app\"></div>"));
    }
    let mut tags = String::new();
    if dev {
        tags.push_str("<script src=\"/__bunny/dev.js\"></script>\n    ");
    }
    tags.push_str(&format!("<script>window.BUNNY_WASM = \"{wasm}\";"));
    if entry == "main" {
        tags.push_str(" window.BUNNY_RUST_MAIN = true;");
    }
    tags.push_str("</script>");
    for script in scripts {
        tags.push_str(&format!("\n    <script src=\"{script}\"></script>"));
    }
    let name = Escape::Xml.apply(name);
    template::render("web/index.html", template_text, &[("APP_NAME", &name), ("SCRIPTS", &tags)], Escape::Raw)
}

fn package_dir(packages: &[(String, PathBuf)], name: &str) -> Option<PathBuf> {
    packages.iter().find(|(package, _)| package == name).map(|(_, dir)| dir.clone())
}

/// The glue's `EXPECTED_ABI` against the core's `ABI_VERSION`: one build
/// of the two always agrees, a mixed one would show the visitor a notice.
fn check_abi(glue: &Path, core: Option<&Path>, mode: Mode) -> Result<()> {
    let script = glue.join(if mode == Mode::Canvas { "glue.js" } else { "glue_dom.js" });
    let page_abi = fs::read_to_string(&script).ok().and_then(|text| number_after(&text, "const EXPECTED_ABI = "));
    let core_abi = core
        .and_then(|dir| fs::read_to_string(dir.join("src/dom.rs")).ok())
        .and_then(|text| number_after(&text, "pub const ABI_VERSION: u32 = "));
    match (page_abi, core_abi) {
        (Some(page), Some(core)) if page != core => Err(Error::new(format!(
            "the web glue speaks ABI {page} and the framework ABI {core}: bunny-ui's crates are of different versions"
        ))
        .hint("give every bunny-ui crate the same version, then `cargo update`")),
        _ => Ok(()),
    }
}

fn number_after(text: &str, prefix: &str) -> Option<u32> {
    let after = &text[text.find(prefix)? + prefix.len()..];
    after.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// Copies `from` into `to`, skipping `except` (the page, filled separately)
/// and the stamp `bunny new` left.
fn copy_tree(from: &Path, to: &Path, except: &Path) -> Result<()> {
    for entry in fs::read_dir(from).map_err(error::at(from))? {
        let path = entry.map_err(error::at(from))?.path();
        let name = path.file_name().unwrap_or_default();
        if path == except || name == templates::STAMP {
            continue;
        }
        let target = to.join(name);
        if path.is_dir() {
            fs::create_dir_all(&target).map_err(error::at(&target))?;
            copy_tree(&path, &target, except)?;
        } else {
            fs::copy(&path, &target).map_err(error::at(&path))?;
        }
    }
    Ok(())
}

/// Opens `url` in the default browser.
pub fn open(url: &str) {
    let (program, args): (&str, Vec<&str>) = if cfg!(target_os = "macos") {
        ("open", vec![url])
    } else if cfg!(windows) {
        ("cmd", vec!["/C", "start", "", url])
    } else {
        ("xdg-open", vec![url])
    };
    let _ = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "<title>@BUNNY_APP_NAME@</title>\n<div id=\"app\"></div>\n    @BUNNY_SCRIPTS@\n";

    fn named(mode: Mode, suffix: &str) -> Vec<String> {
        mode.scripts().iter().map(|script| format!("{script}{suffix}")).collect()
    }

    #[test]
    fn the_page_boots_the_wasm_with_its_glue() {
        let page = page(PAGE, "Tom & Jerry", "notes.wasm?v=1a2b3c4d", "main", &named(Mode::Canvas, "?v=1a2b3c4d"), true).unwrap();
        assert!(page.contains("<title>Tom &amp; Jerry</title>"));
        let dev = page.find("/__bunny/dev.js").unwrap();
        let wasm = page.find("window.BUNNY_WASM = \"notes.wasm?v=1a2b3c4d\"").unwrap();
        let surface = page.find("surface.js?v=1a2b3c4d").unwrap();
        let glue = page.find("\"glue.js?v=1a2b3c4d\"").unwrap();
        assert!(dev < wasm && wasm < surface && surface < glue, "{page}");
        assert!(page.contains("window.BUNNY_RUST_MAIN = true"));
        let dom = super::page(PAGE, "N", "n.wasm", "start_dom", &named(Mode::Dom, ""), false).unwrap();
        assert!(dom.contains("glue_dom.js") && !dom.contains("surface.js") && !dom.contains("dev.js") && !dom.contains("BUNNY_RUST_MAIN"));
    }

    #[test]
    fn a_page_without_the_app_element_is_refused() {
        assert!(page("<body>@BUNNY_SCRIPTS@</body>", "N", "n.wasm", "main", &[], true).is_err());
    }

    #[test]
    fn the_abi_numbers_are_read_off_the_sources() {
        assert_eq!(number_after("const EXPECTED_ABI = 20;\n", "const EXPECTED_ABI = "), Some(20));
        assert_eq!(number_after("pub const ABI_VERSION: u32 = 21;", "pub const ABI_VERSION: u32 = "), Some(21));
        assert_eq!(number_after("nothing", "const EXPECTED_ABI = "), None);
    }
}
