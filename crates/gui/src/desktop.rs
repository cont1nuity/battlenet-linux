//! Makes the launcher show up as "Battle.net" with its icon in menus, task switchers and on Wayland, where a window
//! gets its icon from a desktop entry rather than from the program.
use crate::icons::RawIcon;
use std::path::{Path, PathBuf};

fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
}

fn apps_dir(base: &Path) -> PathBuf {
    base.join("icons/hicolor/256x256/apps")
}

/// The icon is named after its pixels: desktops cache icons by name, and a file replaced under the same name keeps
/// showing the old picture until the cache is rebuilt.
fn icon_name(icon: &RawIcon) -> String {
    let h = icon.rgba.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
    format!("bnet-client-{:08x}", h as u32)
}

/// Where the app icon is kept, when it has been written; notifications take it by path, which every desktop can show.
pub fn icon_path() -> Option<PathBuf> {
    let dir = apps_dir(&data_home()?);
    std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "png") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("bnet-client-")))
}

/// Writes the icon and the desktop entry when they are missing or out of date.
pub fn install(icon: &RawIcon) {
    // Inside an AppImage the running binary sits in a mount that is gone after exit; the image file is what to start.
    let exe = std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok());
    let (Some(base), Some(exe)) = (data_home(), exe) else { return };
    let system = std::env::var("XDG_DATA_DIRS").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let hidden = std::iter::once(base.clone()).chain(std::env::split_paths(&system)).any(|d| has_other_entry(&d));
    install_in(&base, &exe, icon, hidden);
}

/// Whether something else, such as an AppImage installer, has put the launcher in the menu. One with our own file name
/// is no second entry: the desktop shows only one of them.
fn has_other_entry(data_dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(data_dir.join("applications")) else { return false };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "desktop") && p.file_name().is_some_and(|n| n != "bnet-client.desktop"))
        .any(|p| std::fs::read_to_string(p).is_ok_and(|t| is_launcher_entry(&t)))
}

/// An entry for the launcher's window that shows in the menu and starts a program that is still there.
fn is_launcher_entry(text: &str) -> bool {
    let has = |line: &str| text.lines().any(|l| l.trim_end() == line);
    let exec = text.lines().find_map(|l| l.strip_prefix("Exec=")).unwrap_or_default();
    let program = match exec.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next(),
        None => exec.split_whitespace().next(),
    };
    let program = Path::new(program.unwrap_or_default());
    has("StartupWMClass=bnet-client") && !has("NoDisplay=true") && !has("Hidden=true") && (program.is_relative() || program.exists())
}

/// `hidden` keeps the entry out of the menu. It is still written: Wayland desktops find the window's icon by its file name.
fn install_in(base: &Path, exe: &Path, icon: &RawIcon, hidden: bool) {
    // The entry and icon of the old name would show up as a second launcher.
    let _ = std::fs::remove_file(base.join("applications/bnr.desktop"));
    let _ = std::fs::remove_file(apps_dir(base).join("bnr.png"));
    let big = icon.fit(256);
    let name = icon_name(&big);
    let dir = apps_dir(base);
    let png = dir.join(format!("{name}.png"));
    if !png.is_file() {
        let Some(img) = image::RgbaImage::from_raw(big.w, big.h, big.rgba) else { return };
        let _ = std::fs::create_dir_all(&dir);
        let mut encoded = std::io::Cursor::new(Vec::new());
        if img.write_to(&mut encoded, image::ImageFormat::Png).is_ok() {
            let _ = std::fs::write(&png, encoded.get_ref());
        }
    }
    // Pictures of earlier versions are no longer wanted.
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for p in rd.flatten().map(|e| e.path()) {
            let file = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if file.starts_with("bnet-client") && file.ends_with(".png") && p != png {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    // Without the window class, a hidden entry does not compete with the visible one for the launcher's window.
    let menu = if hidden { "NoDisplay=true" } else { "StartupWMClass=bnet-client" };
    let entry = format!("[Desktop Entry]\nType=Application\nName=Battle.net\nComment=Unofficial Battle.net launcher\nExec={}\nIcon={name}\nCategories=Game;\n{menu}\nTerminal=false\n", exec_path(exe));
    let path = base.join("applications/bnet-client.desktop");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(entry.as_str()) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, entry);
    }
}

/// A program path as the `Exec` key wants it: quoted when it has spaces.
fn exec_path(exe: &Path) -> String {
    let p = exe.display().to_string();
    if p.contains(char::is_whitespace) { format!("\"{p}\"") } else { p }
}

fn autostart_file(config: &Path) -> PathBuf {
    config.join("autostart/bnet-client.desktop")
}

fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
}

/// The program to start at login: inside an AppImage the image file, else this executable.
fn own_exe() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok())
}

/// The name of the installed icon, when it has been written (the entry works without it).
fn installed_icon_name() -> String {
    icon_path().and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned())).unwrap_or_else(|| "bnet-client".into())
}

fn autostart_entry(exe: &Path, icon: &str) -> String {
    // `--minimized`: sit in the tray at login instead of opening a window.
    format!("[Desktop Entry]\nType=Application\nName=Battle.net\nComment=Unofficial Battle.net launcher\nExec={} --minimized\nIcon={icon}\nTerminal=false\nX-GNOME-Autostart-enabled=true\nX-KDE-autostart-after=panel\n", exec_path(exe))
}

/// Whether the launcher starts when the user logs in.
pub fn autostart_enabled() -> bool {
    config_home().is_some_and(|c| autostart_file(&c).is_file())
}

fn set_autostart_in(config: &Path, exe: &Path, icon: &str, on: bool) {
    let path = autostart_file(config);
    if !on {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let entry = autostart_entry(exe, icon);
    if std::fs::read_to_string(&path).ok().as_deref() != Some(entry.as_str()) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, entry);
    }
}

pub fn set_autostart(on: bool) {
    if let (Some(config), Some(exe)) = (config_home(), own_exe()) {
        set_autostart_in(&config, &exe, &installed_icon_name(), on);
    }
}

/// An entry written by an earlier run may point at a program that has moved (an AppImage in another folder).
pub fn refresh_autostart() {
    if autostart_enabled() {
        set_autostart(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_starts_minimized_and_follows_the_program() {
        let d = std::env::temp_dir().join(format!("bnet-client-autostart-test-{}", std::process::id()));
        set_autostart_in(&d, Path::new("/opt/My Apps/bnet-client.AppImage"), "icon", true);
        let text = std::fs::read_to_string(autostart_file(&d)).unwrap();
        assert!(text.contains("Exec=\"/opt/My Apps/bnet-client.AppImage\" --minimized\n"), "{text}");
        set_autostart_in(&d, Path::new("/new/place"), "icon", true);
        assert!(std::fs::read_to_string(autostart_file(&d)).unwrap().contains("Exec=/new/place --minimized\n"));
        set_autostart_in(&d, Path::new("/new/place"), "icon", false);
        assert!(!autostart_file(&d).exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn the_menu_has_one_entry_when_an_installer_made_its_own() {
        let d = std::env::temp_dir().join(format!("bnet-client-menu-test-{}", std::process::id()));
        let apps = d.join("applications");
        std::fs::create_dir_all(&apps).unwrap();
        let image = d.join("my games.AppImage");
        std::fs::write(&image, b"").unwrap();
        let icon = RawIcon { w: 4, h: 4, rgba: vec![1; 64] };
        let hidden = || {
            install_in(&d, &image, &icon, has_other_entry(&d));
            std::fs::read_to_string(apps.join("bnet-client.desktop")).unwrap().contains("NoDisplay=true\n")
        };
        assert!(!hidden(), "the only entry shows");
        assert!(!hidden(), "its own entry is no other one");

        // As the CachyOS package installer writes it.
        let theirs = apps.join("appimage-bnet-client.desktop");
        let entry = |exec: &str, more: &str| format!("[Desktop Entry]\nType=Application\nName=Battle.net\nExec={exec}\nStartupWMClass=bnet-client\n{more}");
        let quoted = format!("\"{}\" %U", image.display());
        std::fs::write(&theirs, entry(&quoted, "")).unwrap();
        assert!(hidden());
        std::fs::write(&theirs, entry("bnet-client-gui", "")).unwrap();
        assert!(hidden(), "a program found by its name");
        std::fs::write(&theirs, entry(&quoted, "NoDisplay=true\n")).unwrap();
        assert!(!hidden(), "theirs does not show");
        std::fs::write(&theirs, entry("/gone/old.AppImage", "")).unwrap();
        assert!(!hidden(), "theirs starts nothing");
        std::fs::write(&theirs, entry(&quoted, "").replace("=bnet-client\n", "=steam_app_faugus\n")).unwrap();
        assert!(!hidden(), "the official app is another program");
        std::fs::remove_file(&theirs).unwrap();
        assert!(!hidden(), "it is back once theirs is gone");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_changed_icon_gets_a_new_name_and_the_old_file_goes() {
        let d = std::env::temp_dir().join(format!("bnet-client-desktop-test-{}", std::process::id()));
        let (base, exe) = (d.as_path(), Path::new("/x/bnet-client-gui"));
        let icon = |v: u8| RawIcon { w: 4, h: 4, rgba: vec![v; 64] };
        // What an earlier version left under the plain name.
        std::fs::create_dir_all(apps_dir(base)).unwrap();
        std::fs::write(apps_dir(base).join("bnet-client.png"), b"old").unwrap();
        install_in(base, exe, &icon(1), false);
        let first = std::fs::read_dir(apps_dir(base)).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(first.len(), 1, "the plain-named file is replaced: {first:?}");
        let entry = std::fs::read_to_string(base.join("applications/bnet-client.desktop")).unwrap();
        assert!(entry.contains(&format!("Icon={}\n", first[0].trim_end_matches(".png"))));
        install_in(base, exe, &icon(1), false);
        assert_eq!(std::fs::read_dir(apps_dir(base)).unwrap().count(), 1, "the same icon is not written twice");
        install_in(base, exe, &icon(2), false);
        let second = std::fs::read_dir(apps_dir(base)).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(second.len(), 1);
        assert_ne!(first, second);
        let entry = std::fs::read_to_string(base.join("applications/bnet-client.desktop")).unwrap();
        assert!(entry.contains(&format!("Icon={}\n", second[0].trim_end_matches(".png"))));
        let _ = std::fs::remove_dir_all(d);
    }
}
