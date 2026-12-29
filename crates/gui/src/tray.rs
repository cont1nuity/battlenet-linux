//! System tray icon (StatusNotifierItem) with a small menu: play a favorite game, check for updates, exit.
use crate::icons::RawIcon;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem};
use std::sync::mpsc::Sender;

pub(crate) enum TrayEvent {
    Show,
    Hide,
    Play(String),
    CheckUpdates,
    Exit,
}

struct Tray {
    tx: Sender<TrayEvent>,
    /// Whether the window is on the screen, so that it can be hidden.
    shown: bool,
    /// Game name and title of each favorite.
    favorites: Vec<(String, String)>,
    icon: Vec<ksni::Icon>,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "bnet-client".into()
    }

    fn title(&self) -> String {
        "Battle.net".into()
    }

    // No icon name: panels look a name up in the icon theme first, which finds whatever file of that name is lying around.
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon.clone()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayEvent::Show);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: String, icon: &str, event: fn() -> TrayEvent| -> MenuItem<Self> {
            StandardItem { label, icon_name: icon.into(), activate: Box::new(move |t: &mut Self| { let _ = t.tx.send(event()); }), ..Default::default() }.into()
        };
        let mut items = vec![item("Show Battle.net".into(), "", || TrayEvent::Show)];
        if self.shown {
            items.push(item("Hide Battle.net".into(), "", || TrayEvent::Hide));
        }
        items.push(MenuItem::Separator);
        if self.favorites.is_empty() {
            items.push(StandardItem { label: "No favorite games".into(), enabled: false, ..Default::default() }.into());
        }
        for (name, title) in &self.favorites {
            let name = name.clone();
            items.push(
                StandardItem { label: format!("Play {title}"), icon_name: "media-playback-start".into(), activate: Box::new(move |t: &mut Self| { let _ = t.tx.send(TrayEvent::Play(name.clone())); }), ..Default::default() }.into(),
            );
        }
        items.push(MenuItem::Separator);
        items.push(item("Check for Updates".into(), "view-refresh", || TrayEvent::CheckUpdates));
        items.push(item("Exit Launcher".into(), "application-exit", || TrayEvent::Exit));
        items
    }
}

pub(crate) struct TrayHandle(Handle<Tray>);

/// Starts the tray; `None` when the desktop has no tray to show it in.
pub(crate) fn spawn(tx: Sender<TrayEvent>) -> Option<TrayHandle> {
    let icon = crate::icons::bundled().map(|i| pixmaps(&i)).unwrap_or_default();
    Tray { tx, shown: false, favorites: vec![], icon }.spawn().ok().map(TrayHandle)
}

/// A few sizes, so the panel can pick the one that fits.
fn pixmaps(icon: &RawIcon) -> Vec<ksni::Icon> {
    [22, 32, 48, 64]
        .iter()
        .map(|s| {
            let i = icon.fit(*s);
            // ARGB, network byte order.
            let data = i.rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
            ksni::Icon { width: i.w as i32, height: i.h as i32, data }
        })
        .collect()
}

impl TrayHandle {
    pub(crate) fn set_menu(&self, shown: bool, favorites: Vec<(String, String)>) {
        self.0.update(|t| (t.shown, t.favorites) = (shown, favorites));
    }
}
