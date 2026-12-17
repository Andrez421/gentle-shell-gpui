//! `gentle-screen`: agents launching desktop apps, looking at their windows
//! and using them, as `gentle-browser` does for pages. The shim runs
//! `gentle-shell-gpui --screen …`; this process does the work through the
//! OS (no running app needed) and prints a JSON answer. The ops and their
//! rules are `gentle_core::screen`; `cli` runs them; `native` is the OS:
//!
//! - `windows()`: on-screen app windows, frontmost first, in the units input
//!   uses (points on macOS, pixels on Windows and Linux), top-left origin;
//!   `window(id)`: one of them, looked up alone.
//! - `capture_window(&Window)` / `capture_screen()`: RGB pixels, any scale
//!   (`cli` scales a window's to its size, so its pixels are click points,
//!   and writes the JPEG).
//! - `parent(pid)`: a process's parent, for `may_drive`, from the OS (no
//!   process spawned); `alive(pid)`.
//! - `input_ready()`: Ok, or why input can't be sent (a permission).
//! - `focus(&Window, point)`: its app in front and, for input at a point,
//!   no other app's window over that point (`gentle_core::screen::in_front`),
//!   answering the window as it is then;
//!   then `click`, `type_text`, `key`, `scroll` with window-relative
//!   coordinates: the foreground path.
//! - `background(&Window, &Op)`: dispatch without requesting focus or moving
//!   the pointer. Only macOS can return `false` to request a foreground retry.
//! - Windows only: `close(pid)`, what `quit` does there (Unix signals it).

pub mod cli;

#[cfg(any(target_os = "macos", target_os = "linux"))]
const FOCUS_FAILED: &str = "couldn't bring the launched app to the front; no input was sent. Retry only when its window is in front";

/// The `screen` tool every agent loads (`gentle-screen.ts`), written into
/// the app's extensions folder with this executable's path in it.
pub fn install_extension() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let source = include_str!("gentle-screen.ts")
        .replace(
            "// __HOST_PATH__",
            include_str!("../../shared/host-path.ts"),
        )
        .replace(
            "__GENTLE_APP__",
            &serde_json::Value::from(exe.to_string_lossy()).to_string(),
        );
    let path = crate::shared::data_dir::app()?
        .join("extensions")
        .join("gentle-screen.ts");
    crate::features::genui::write_if_changed(&path, &source)?;
    Some(path)
}

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod native;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod native;
#[cfg(windows)]
#[path = "windows.rs"]
mod native;

/// Whether process `pid` is still running on this machine.
pub(crate) fn process_alive(pid: u32) -> bool {
    native::alive(pid)
}
