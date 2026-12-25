//! The system's own way out (Quit in the Dock, a logout, a quit Apple
//! event) hears the windows' close policies before the app goes.
//!
//! `terminate:` ends the process, so every case runs in a child: one that
//! outlives the call that should have ended it leaves with a failure.
#![forbid(unsafe_code)]

#[cfg(target_os = "macos")]
mod native {
    use bunny_ui::prelude::*;
    use bunny_ui_macos::{App, CloseAction, WindowId, WindowSpec};
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    use std::{cell::Cell, rc::Rc};

    pub const CASES: [&str; 5] = ["default", "veto", "second", "hide", "explicit"];

    fn open(app: &App, title: &str) -> WindowId {
        app.open(WindowSpec::titled(title), Rc::new(app.runtime()), text("quit"))
    }

    fn answers(app: &App, id: WindowId, action: CloseAction) -> Rc<Cell<usize>> {
        let asked = Rc::new(Cell::new(0));
        let count = Rc::clone(&asked);
        app.on_close_requested(id, move |_| {
            count.set(count.get() + 1);
            action
        })
        .unwrap();
        asked
    }

    /// Runs one case. Coming back from here is the failure.
    pub fn run(case: &str) {
        let system = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
        let app = App::new();
        let first = open(&app, "quit first");
        match case {
            "default" => system.terminate(None),
            "veto" => {
                let asked = answers(&app, first, CloseAction::Cancel);
                system.terminate(None);
                assert_eq!(asked.get(), 1, "the window is asked once");
                assert!(app.windows().contains(&first), "Cancel keeps the window");
                // the refusal is for that request alone
                system.terminate(None);
                assert_eq!(asked.get(), 2);
                app.clear_close_handler(first).unwrap();
                println!("vetoed");
                system.terminate(None);
            }
            "second" => {
                let willing = answers(&app, first, CloseAction::Close);
                let second = open(&app, "quit second");
                let asked = answers(&app, second, CloseAction::Cancel);
                system.terminate(None);
                assert_eq!((willing.get(), asked.get()), (1, 1));
                assert_eq!(app.windows().len(), 2, "one refusal keeps them all");
                app.close(second);
                println!("vetoed");
                system.terminate(None);
            }
            // a window that hides from its close button does not hold the app
            "hide" => {
                answers(&app, first, CloseAction::Hide);
                system.terminate(None);
            }
            // the app's own way out bypasses the policies, and is not asked again
            "explicit" => {
                let second = open(&app, "quit second");
                for id in [first, second] {
                    app.on_close_requested(id, |_| panic!("an explicit quit asks no one")).unwrap();
                }
                app.quit();
            }
            other => panic!("unknown case {other}"),
        }
    }
}

#[cfg(target_os = "macos")]
fn main() {
    use std::time::{Duration, Instant};
    if let Ok(case) = std::env::var("BUNNY_QUIT_CHILD") {
        native::run(&case);
        eprintln!("{case}: the app outlived its quit");
        std::process::exit(3);
    }
    for case in native::CASES {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .env("BUNNY_QUIT_CHILD", case)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("{case}: did not end");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "{case}: {status}");
        // an exit is silent: one that came too early never said this
        let said = std::io::read_to_string(child.stdout.take().unwrap()).unwrap();
        let vetoes = matches!(case, "veto" | "second");
        assert_eq!(said.contains("vetoed"), vetoes, "{case}: left before its windows let it");
        println!("{case}: ok");
    }
}
#[cfg(not(target_os = "macos"))]
fn main() {}
