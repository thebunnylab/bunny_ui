//! Adds framework exports to the selected Cargo binary without changing its
//! manifest, dependencies, crate attributes or root module.
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};

use super::MountTarget;
use crate::error::{Error, Result};

pub const WRAPPER: &str = "BUNNY_MOUNT_RUSTC";
const SOURCE: &str = "BUNNY_MOUNT_RUSTC_SOURCE";
const FACADE: &str = "BUNNY_MOUNT_RUSTC_FACADE";
const LIBRARY: &str = "BUNNY_MOUNT_RUSTC_LIBRARY";
const ANDROID: &str = "BUNNY_MOUNT_RUSTC_ANDROID";
const PREVIOUS: &str = "BUNNY_MOUNT_RUSTC_PREVIOUS";
const MOUNT_CFG: &str = "--cfg=bunny_mount_entry";

pub(super) fn configure(command: &mut Command, mount: &MountTarget) -> Result<()> {
    let executable = wrapper_executable()?;
    if let Some(previous) = std::env::var_os("RUSTC_WORKSPACE_WRAPPER")
        .filter(|path| !path.is_empty() && Path::new(path) != executable)
    {
        command.env(PREVIOUS, previous);
    }
    command
        .env("RUSTC_WORKSPACE_WRAPPER", executable)
        .env(WRAPPER, "1")
        .env(SOURCE, &mount.source)
        .env(FACADE, &mount.facade)
        .arg(MOUNT_CFG);
    if let Some(path) = &mount.library {
        command.env(LIBRARY, path);
    }
    if mount.android {
        command.env(ANDROID, "1");
    }
    Ok(())
}

fn wrapper_executable() -> Result<PathBuf> {
    let executable = std::env::current_exe()
        .map_err(|error| Error::new(format!("bunny compiler wrapper: {error}")))?;
    let cli = format!("bunny{}", std::env::consts::EXE_SUFFIX);
    // Cargo's integration tests call the library from a separate binary.
    // The matching CLI is published at the profile root in the same build.
    if executable
        .file_name()
        .is_some_and(|name| name == cli.as_str())
    {
        return Ok(executable);
    }
    Ok(executable
        .ancestors()
        .skip(1)
        .take(5)
        .map(|dir| dir.join(&cli))
        .find(|path| path.is_file())
        .unwrap_or(executable))
}

pub fn run() -> ExitCode {
    match compile() {
        Ok(status) => ExitCode::from(
            status
                .code()
                .and_then(|code| u8::try_from(code).ok())
                .unwrap_or(1),
        ),
        Err(error) => {
            eprintln!("error: bunny compiler wrapper: {}", error.message);
            ExitCode::FAILURE
        }
    }
}

fn compile() -> Result<ExitStatus> {
    let mut arguments = std::env::args_os().skip(1);
    let rustc = arguments
        .next()
        .ok_or_else(|| Error::new("Cargo did not supply the rustc path"))?;
    let mut args: Vec<OsString> = arguments.collect();
    let mut compiler = if let Some(previous) = std::env::var_os(PREVIOUS) {
        let mut wrapper = Command::new(previous);
        wrapper.arg(rustc);
        wrapper
    } else {
        Command::new(rustc)
    };

    let Some(marker) = args.iter().position(|arg| arg == MOUNT_CFG) else {
        return compiler.args(&args).status().map_err(io);
    };
    args.remove(marker);
    let source = PathBuf::from(
        std::env::var_os(SOURCE).ok_or_else(|| Error::new("app source path is missing"))?,
    );
    let canonical = fs::canonicalize(&source).map_err(io)?;
    let index = args
        .iter()
        .position(|arg| {
            let path = Path::new(arg);
            path.file_name() == source.file_name()
                && fs::canonicalize(path).is_ok_and(|path| path == canonical)
        })
        .ok_or_else(|| Error::new(format!("rustc did not receive {}", source.display())))?;
    let original = PathBuf::from(&args[index]);
    let facade = std::env::var(FACADE)
        .map_err(|error| Error::new(format!("app dependency name: {error}")))?;
    let temporary = Source::new(&original, &facade, std::env::var_os(ANDROID).is_some())?;
    args[index] = temporary.0.clone().into_os_string();
    let mut remap = OsString::from("--remap-path-prefix=");
    remap.push(&temporary.0);
    remap.push("=");
    remap.push(&original);
    args.push(remap);

    let library = std::env::var_os(LIBRARY).map(PathBuf::from);
    let built_library = if let Some(destination) = &library {
        let kind = option_index(&args, "--crate-type")?;
        args[kind] = "cdylib".into();
        Some(library_output(&args, destination)?)
    } else {
        None
    };
    let result = compiler.args(&args).status().map_err(io)?;
    if result.success()
        && let (Some(built), Some(destination)) = (built_library, library)
    {
        let parent = destination
            .parent()
            .ok_or_else(|| Error::new("library output has no parent directory"))?;
        fs::create_dir_all(parent).map_err(io)?;
        let pending = destination.with_extension(format!("{}.tmp", std::process::id()));
        let pending = Source(pending);
        fs::copy(&built, &pending.0)
            .map_err(|error| Error::new(format!("{}: {error}", built.display())))?;
        fs::rename(&pending.0, &destination).map_err(io)?;
    }
    Ok(result)
}

fn option_index(args: &[OsString], key: &str) -> Result<usize> {
    args.windows(2)
        .position(|pair| pair[0] == key)
        .map(|index| index + 1)
        .ok_or_else(|| Error::new(format!("rustc did not supply {key}")))
}

fn library_output(args: &[OsString], destination: &Path) -> Result<PathBuf> {
    let out = Path::new(&args[option_index(args, "--out-dir")?]);
    let name = &args[option_index(args, "--crate-name")?];
    let extension = destination
        .extension()
        .ok_or_else(|| Error::new("library output has no extension"))?;
    let mut filename = OsString::new();
    if extension != "dll" {
        filename.push("lib");
    }
    filename.push(name);
    if let Some(extra) = args
        .iter()
        .filter_map(|arg| arg.to_str())
        .find_map(|arg| arg.trim_start_matches("-C").strip_prefix("extra-filename="))
    {
        filename.push(extra);
    }
    filename.push(".");
    filename.push(extension);
    Ok(out.join(filename))
}

struct Source(PathBuf);

impl Source {
    fn new(original: &Path, facade: &str, android: bool) -> Result<Self> {
        // Being beside the original preserves Rust's relative module and
        // include paths, including those that leave the src directory.
        let path = original.with_file_name(format!(".bunny-mount-{}.tmp", std::process::id()));
        let code = fs::read(original).map_err(io)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(io)?;
        let source = Self(path);
        file.write_all(&code).map_err(io)?;
        if android {
            writeln!(file, "\n::r#{facade}::platform::activity!(main);").map_err(io)?;
        }
        writeln!(file, "\n::r#{facade}::__bunny_mount_exports!(main);").map_err(io)?;
        Ok(source)
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn io(error: std::io::Error) -> Error {
    Error::new(error.to_string())
}
