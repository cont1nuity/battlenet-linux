//! Makes the launcher show up as "Battle.net" with its icon in menus, task switchers and on Wayland, where a window
//! gets its icon from a desktop entry rather than from the program.
use crate::icons::RawIcon;
use std::path::PathBuf;

fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
}

/// Where the app icon is kept, when it has been written; notifications take it by path, which every desktop can show.
pub fn icon_path() -> Option<PathBuf> {
    Some(data_home()?.join("icons/hicolor/256x256/apps/bnet-client.png")).filter(|p| p.is_file())
}

/// Writes the icon and the desktop entry when they are missing or out of date.
pub fn install(icon: &RawIcon) {
    // Inside an AppImage the running binary sits in a mount that is gone after exit; the image file is what to start.
    let exe = std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok());
    let (Some(base), Some(exe)) = (data_home(), exe) else { return };
    // The entry and icon of the old name would show up as a second launcher.
    let _ = std::fs::remove_file(base.join("applications/bnr.desktop"));
    let _ = std::fs::remove_file(base.join("icons/hicolor/256x256/apps/bnr.png"));
    let big = icon.fit(256);
    let Some(img) = image::RgbaImage::from_raw(big.w, big.h, big.rgba) else { return };
    let png = base.join("icons/hicolor/256x256/apps/bnet-client.png");
    if let Some(dir) = png.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut encoded = std::io::Cursor::new(Vec::new());
    if img.write_to(&mut encoded, image::ImageFormat::Png).is_ok() && std::fs::read(&png).ok().as_deref() != Some(encoded.get_ref()) {
        let _ = std::fs::write(&png, encoded.get_ref());
    }
    let entry = format!("[Desktop Entry]\nType=Application\nName=Battle.net\nComment=Unofficial Battle.net launcher\nExec={}\nIcon=bnet-client\nCategories=Game;\nStartupWMClass=bnet-client\nTerminal=false\n", exe.display());
    let path = base.join("applications/bnet-client.desktop");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(entry.as_str()) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, entry);
    }
}
