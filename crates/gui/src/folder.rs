//! Asks for a folder with the desktop's own dialog: kdialog on KDE, zenity elsewhere, else the desktop portal.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The nearest folder at or above `p` that exists, so the dialog opens somewhere useful.
fn start_dir(p: &Path) -> PathBuf {
    p.ancestors().find(|a| !a.as_os_str().is_empty() && a.is_dir()).map(Path::to_path_buf).or_else(|| std::env::var_os("HOME").map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("/"))
}

/// Runs a dialog program. `None`: it is not installed; `Some(None)`: the user cancelled.
fn ask(mut cmd: Command) -> Option<Option<PathBuf>> {
    cmd.stdin(Stdio::null()).stderr(Stdio::null());
    // The launcher's own libraries (inside an AppImage) would break the system's dialog program.
    bnet_core::launch::leave_appimage(&mut cmd);
    let out = cmd.output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next().unwrap_or("").trim();
    Some(if out.status.success() && !line.is_empty() { Some(PathBuf::from(line)) } else { None })
}

/// Blocks until the user has chosen; `None` when they cancelled or no dialog is available. Call it off the UI thread.
pub(crate) fn pick(title: &str, current: &str) -> Option<PathBuf> {
    let start = start_dir(Path::new(current));
    let mut kdialog = Command::new("kdialog");
    kdialog.args(["--title", title, "--getexistingdirectory"]).arg(&start);
    let mut zenity = Command::new("zenity");
    zenity.args(["--file-selection", "--directory", "--title", title]).arg(format!("--filename={}/", start.display()));
    let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.to_ascii_uppercase().contains("KDE"));
    let tools = if kde { [kdialog, zenity] } else { [zenity, kdialog] };
    for cmd in tools {
        if let Some(answer) = ask(cmd) {
            return answer;
        }
    }
    rfd::FileDialog::new().set_title(title).set_directory(&start).pick_folder()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dialog_opens_at_the_nearest_existing_folder() {
        let d = std::env::temp_dir();
        assert_eq!(start_dir(&d.join("no-such-folder-here/deeper")), d);
        assert_eq!(start_dir(&d), d);
        assert!(start_dir(Path::new("")).is_dir());
    }
}
