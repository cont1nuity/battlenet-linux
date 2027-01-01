//! Maps the controller's state onto the Slint window and routes the window's callbacks back to it.
use crate::controller::{AddForm, App, Check, GameState, InstallRequest, Tab, human_bytes, human_eta, progress_line, speeds, time_left, PRODUCTS};
use crate::chat::{Link, RowKind};
use crate::{ChangeLine, DlRow, Fonts, Menu, Motion, Web, ChatMsg, ChatsWindow, FamilyRow, FriendRow, GameRow, HelpItem, LibRow, NewsRow, PanelLicense, PanelRow, ViewVersion, GsVersion, ImportRow, MainWindow, News, AvatarChoice, PackageRow, Social};
use bnet_core::config::{AfterLaunch, DownloadKind, Launcher, StartPage, UpdateMode, typed_path};
use bnet_core::install::Install;
use bnet_core::login;
use bnet_core::social::{Command, Status};
use slint::winit_030::{WinitWindowAccessor, winit};
use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

const NOT_AVAILABLE: &str = "Not available right now";
const WEAK: Color = Color::from_rgb_u8(0x8a, 0x93, 0xa3);
const GOOD: Color = Color::from_rgb_u8(0x3d, 0xcf, 0x74);
const ACCENT: Color = Color::from_rgb_u8(0x14, 0x8e, 0xff);
const WARN: Color = Color::from_rgb_u8(0xf2, 0xb1, 0x34);
const BAD: Color = Color::from_rgb_u8(0xf0, 0x5a, 0x5a);

/// Models handed to Slint once; later updates change them in place so open lists and scroll positions survive.
struct Models {
    games: Rc<VecModel<GameRow>>,
    favorites: Rc<VecModel<GameRow>>,
    library: Rc<VecModel<LibRow>>,
    news_featured: Rc<VecModel<NewsRow>>,
    news_more: Rc<VecModel<NewsRow>>,
    panels: Rc<VecModel<PanelRow>>,
    panel_licenses: Rc<VecModel<PanelLicense>>,
    view_versions: Rc<VecModel<ViewVersion>>,
    versions: Rc<VecModel<SharedString>>,
    versions_dev: Rc<VecModel<SharedString>>,
    licenses: Rc<VecModel<SharedString>>,
    runtimes: Rc<VecModel<SharedString>>,
    families: Rc<VecModel<FamilyRow>>,
    detected: Rc<VecModel<SharedString>>,
    /// What the Wine prefix can be, and the paths behind it: the first is a new one, the last any other folder.
    prefixes: Rc<VecModel<SharedString>>,
    prefix_paths: RefCell<Vec<String>>,
    /// The prefix the folder of the install to add sits in.
    prefix_start: RefCell<(Option<std::path::PathBuf>, bool)>,
    imports: Rc<VecModel<ImportRow>>,
    products: Rc<VecModel<SharedString>>,
    /// The product ids behind `products`, which shows their names.
    product_ids: RefCell<Vec<String>>,
    friends: Rc<VecModel<FriendRow>>,
    chats: Rc<VecModel<FriendRow>>,
    pop: RefCell<Option<ChatsWindow>>,
    /// The Chats and Groups window has the Battle.net icon (it may open before the icon is known).
    pop_icon: std::cell::Cell<bool>,
    pop_msgs: Rc<VecModel<ChatMsg>>,
    choices: Rc<VecModel<AvatarChoice>>,
    changes: Rc<VecModel<ChangeLine>>,
    groups: Rc<VecModel<SharedString>>,
    chat: Rc<VecModel<ChatMsg>>,
    inst_games: Rc<VecModel<SharedString>>,
    inst_locales: Rc<VecModel<SharedString>>,
    inst_packages: Rc<VecModel<PackageRow>>,
    mod_languages: Rc<VecModel<PackageRow>>,
    mod_packages: Rc<VecModel<PackageRow>>,
    dl_rows: Rc<VecModel<DlRow>>,
}

/// The name a game is listed under; WoW flavors follow the installed version.
pub(crate) fn game_title(app: &App, name: &str, product: &str) -> String {
    let version = match app.states.get(name).map(|s| &s.check) {
        Some(Check::Done(c)) => Some(c.local_version.as_str()),
        _ => None,
    };
    bnet_core::catalog::game_title(product, version)
}

/// A game's icon: the official one, else the one from its folder, else the web's.
fn game_icon<'a>(app: &'a App, name: &str, product: &str) -> Option<&'a slint::Image> {
    app.icons.get(&format!("official:{product}")).or_else(|| app.icons.get(&format!("game:{name}"))).or_else(|| app.icons.get(&format!("web:{product}")))
}

fn initials(name: &str) -> String {
    // Capitalised words only, so "World of Warcraft" gives WW.
    let s: String = name.split([' ', '-', '_']).filter_map(|w| w.chars().next().filter(|c| c.is_uppercase())).take(2).collect();
    if s.is_empty() { name.chars().take(2).collect::<String>().to_uppercase() } else { s }
}

fn tint(name: &str) -> Color {
    let h = name.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(u32::from(b)));
    let hues = [(0x1b, 0x6c, 0xd6), (0x8a, 0x3b, 0xc9), (0xc2, 0x5b, 0x1c), (0x16, 0x9a, 0x7a), (0xb2, 0x2f, 0x4f)];
    let (r, g, b) = hues[(h % hues.len() as u32) as usize];
    Color::from_rgb_u8(r, g, b)
}

/// Makes the model show `new`, touching as little as possible: a changed row is updated in place when the number of rows
/// is the same, so the rows (and a menu open on one of them) stay alive; only a different count rebuilds the list.
fn set_vec<T: Clone + PartialEq + 'static>(m: &VecModel<T>, new: Vec<T>) {
    if m.row_count() == new.len() {
        for (i, row) in new.into_iter().enumerate() {
            if m.row_data(i).as_ref() != Some(&row) {
                m.set_row_data(i, row);
            }
        }
    } else {
        m.set_vec(new);
    }
}

fn ss(s: impl Into<SharedString>) -> SharedString {
    s.into()
}

/// Fills the install dialog's language, options and folder once the game's details have arrived.
fn sync_install(app: &App, w: &MainWindow, m: &Models) {
    let Some(f) = app.add.as_ref() else { return };
    w.set_inst_busy(f.info_busy);
    if let Some(info) = f.info.as_ref().filter(|_| !f.info_applied.replace(true)) {
        apply_install_info(f, info, w, m);
        f.sizes_applied.set(false);
    }
    if !f.sizes_applied.replace(true) {
        show_install_size(app, f, w, m);
    }
}

fn apply_install_info(f: &AddForm, info: &bnet_core::fresh::ProductInfo, w: &MainWindow, m: &Models) {
    m.inst_locales.set_vec(info.locales.iter().map(|l| ss(language_name(l))).collect::<Vec<_>>());
    let locale = bnet_core::fresh::default_locale(&info.locales);
    let at = |l: &String| info.locales.iter().position(|o| o == l).map(|i| i as i32);
    let index = at(&locale).unwrap_or(0);
    // A game that is set up keeps the languages picked for it.
    let picked = |of: fn(&bnet_core::config::Game) -> &Option<String>| f.again().and_then(|(_, g)| at(of(g).as_ref()?));
    // Else those it was installed with.
    let had = f.again().and_then(|(_, g)| g.installed_tags.as_ref());
    let (text, speech) = f.again().zip(had).map(|((_, g), tags)| login::locales_with(g, tags)).unzip();
    let had_at = |l: Option<String>| l.and_then(|l| at(&l)).unwrap_or(index);
    w.set_inst_locale_index(picked(|g| &g.locale).unwrap_or_else(|| had_at(text)));
    w.set_inst_speech_index(picked(|g| &g.speech).unwrap_or_else(|| had_at(speech)));
    w.set_inst_own_speech(bnet_core::fresh::has_own_speech(&f.tags, &info.locales));
    // The parts too: those picked for a cancelled install, else those it had.
    let skip = f.again().and_then(|(_, g)| g.install.as_ref()?.skip.as_ref());
    let ticked = |p: &bnet_core::fresh::Package| match (skip, had) {
        (Some(skip), _) => !skip.contains(&p.id),
        (None, Some(had)) => p.tags.iter().all(|t| had.split([' ', ':']).any(|h| h.trim_end_matches('?') == t)),
        (None, None) => p.default_checked,
    };
    m.inst_packages.set_vec(info.packages.iter().map(|p| PackageRow { id: ss(p.id.as_str()), title: ss(p.title.as_str()), checked: ticked(p) }).collect::<Vec<_>>());
    w.set_inst_dir(ss(default_install_dir(f, w)));
}

/// The text and spoken language and the parts left out, as chosen in the install dialog. No spoken one if it is the same.
fn install_choice(f: &AddForm, w: &MainWindow, m: &Models) -> (String, Option<String>, Vec<String>) {
    let picked = |i: i32| f.info.as_ref().and_then(|info| info.locales.get(i.max(0) as usize)).cloned().unwrap_or_default();
    let speech = w.get_inst_own_speech().then(|| picked(w.get_inst_speech_index()));
    (picked(w.get_inst_locale_index()), speech, m.inst_packages.iter().filter(|p| !p.checked).map(|p| p.id.to_string()).collect())
}

/// Shows how much space the choice in the install dialog takes.
fn show_install_size(app: &App, f: &AddForm, w: &MainWindow, m: &Models) {
    let typed = typed_path(&w.get_inst_dir());
    let root = f.info.as_ref().map(|info| f.install_root(typed.clone(), info));
    // Said as soon as it is known: the install can start before the sizes are there.
    let own = root.as_ref().filter(|r| **r != typed && !typed.as_os_str().is_empty()).map(|r| format!(" It gets its own folder there: {}", r.display())).unwrap_or_default();
    let (text, bad) = match (&f.info, &f.sizes) {
        (None, _) => (String::new(), false),
        (_, None) if f.sizes_busy => ("Working out the install size...".into(), false),
        (_, None) => ("The space needed is checked before the download starts.".into(), false),
        (Some(info), Some(sizes)) => {
            let (locale, speech, skip) = install_choice(f, w, m);
            match bnet_core::fresh::pick_tags(&sizes.tags, info, &region_code(w.get_inst_region_index()), &locale, speech.as_deref(), &skip) {
                Err(e) => (e.to_string(), true),
                Ok(tags) => {
                    let dir = root.as_ref().expect("the details are there");
                    let (all, missing) = sizes.size(&tags);
                    let bytes = if f.sibling_root() == Some(dir) { missing } else { all };
                    let free = app.free_space(f, dir);
                    let needed = bnet_core::fresh::space_needed(bytes);
                    let too_large = free.is_some_and(|free| free < needed);
                    let free = free.map(|b| format!(", {} free", human_bytes(b as f64))).unwrap_or_default();
                    let text = if too_large { format!("Not enough space: {} needed", human_bytes(needed as f64)) } else { format!("Install size: {}", human_bytes(bytes as f64)) };
                    (text + &free + ".", too_large)
                }
            }
        }
    };
    w.set_inst_size(ss(text + &own));
    w.set_inst_size_bad(bad);
}

/// Shows what is ticked in the Modify Install window and what that downloads.
fn sync_modify(app: &App, w: &MainWindow, m: &Models) {
    w.set_mod_open(app.modify.is_some());
    // What it showed stays while it fades out.
    let Some(f) = &app.modify else { return };
    if let Some(g) = app.cfg.games.get(&f.name) {
        w.set_mod_title(ss(game_title(app, &f.name, &g.product)));
    }
    w.set_mod_error(ss(f.error.as_deref().unwrap_or_default()));
    w.set_mod_ready(f.content.is_some());
    let Some(c) = &f.content else { return };
    set_vec(&m.mod_languages, c.locales.iter().map(|l| PackageRow { id: ss(l), title: ss(language_name(l)), checked: f.languages.contains(l) }).collect());
    let ticked: Vec<_> = f.languages.iter().map(|l| ss(language_name(l))).collect();
    // A new list makes the drop-downs read their text again.
    if !w.get_mod_ticked().iter().eq(ticked.iter().cloned()) {
        w.set_mod_ticked(ModelRc::new(VecModel::from(ticked)));
    }
    let index = |l: &String| f.languages.iter().position(|x| x == l).map_or(-1, |i| i as i32);
    w.set_mod_text_index(index(&f.text));
    w.set_mod_speech_index(index(&f.speech));
    let packages = c.packages.iter().map(|p| {
        let total = |on: bool| {
            let ids: Vec<String> = f.packages.iter().filter(|i| **i != p.id).chain(on.then_some(&p.id)).cloned().collect();
            f.tags(&ids).map(|t| c.files.size(&t).0)
        };
        let size = total(true).zip(total(false)).map(|(with, without)| format!(" ({})", human_bytes(with.saturating_sub(without) as f64)));
        PackageRow { id: ss(&p.id), title: ss(format!("{}{}", p.title, size.unwrap_or_default())), checked: f.packages.contains(&p.id) }
    });
    set_vec(&m.mod_packages, packages.collect());

    let state = app.states.get(&f.name);
    let tags = f.tags(&f.packages);
    let changed = tags.as_ref().is_some_and(|t| *t != c.tags);
    let missing = tags.as_ref().map_or(0, |t| c.files.size(t).1);
    let too_large = changed && !f.counting && f.free.is_some_and(|free| missing > free);
    let text = if state.is_some_and(|s| s.updating.is_some()) {
        "The game is downloading already. Wait until that is done.".into()
    } else if tags.is_none() {
        "One part of the game has to stay.".into()
    } else if !changed {
        String::new()
    } else if f.counting {
        if f.error.is_some() { "The download size could not be read." } else { "Counting what is to be downloaded..." }.into()
    } else if missing == 0 {
        "Nothing to download.".into()
    } else {
        let newer = match state.map(|s| &s.check) {
            Some(Check::Done(s)) if s.local_version != s.remote_version => format!(" with the update to {}", s.remote_version),
            _ => String::new(),
        };
        let free = f.free.map(|b| format!(", {} free", human_bytes(b as f64))).unwrap_or_default();
        format!("{}: {}{newer}{free}", if too_large { "Not enough space" } else { "Download" }, human_bytes(missing as f64))
    };
    w.set_mod_size(ss(text));
    w.set_mod_changed(changed);
    // Whether there is room for it is not known before that.
    let unknown = changed && f.counting && f.error.is_none();
    w.set_mod_can_start(tags.is_some() && !too_large && !unknown && state.is_none_or(|s| s.updating.is_none()));
}

/// Where a game goes by default: inside Faugus's Battle.net prefix when that is the chosen wine prefix, else ~/Games.
fn default_install_dir(f: &AddForm, w: &MainWindow) -> String {
    // The other versions of the game are there already: this one goes in the same folder.
    if let Some(root) = f.sibling_root() {
        return root.display().to_string();
    }
    let name = f.info.as_ref().map_or_else(|| bnet_core::catalog::display_name(&f.product), |i| i.folder(&f.product));
    let prefix = w.get_inst_prefix();
    let base = match &f.faugus {
        Some(p) if !prefix.is_empty() && std::path::Path::new(prefix.as_str()) == p => p.join("drive_c/Program Files (x86)"),
        _ => std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default().join("Games"),
    };
    base.join(name).display().to_string()
}


/// The first of `names` in one line, and how many more there are.
fn first_names(names: &[String]) -> String {
    match names.split_at_checked(24) {
        Some((first, more)) if !more.is_empty() => format!("{} and {} more", first.join(", "), more.len()),
        _ => names.join(", "),
    }
}

/// Pushes the controller state into the window.
/// Opens the window with the changes of `sections`.
fn show_changes(w: &MainWindow, m: &Models, sections: &[crate::changelog::Section], heading: &str, offer_setting: bool) {
    use crate::changelog::Kind;
    let mut rows = Vec::new();
    for s in sections {
        rows.push(ChangeLine { kind: 0, text: ss(format!("Version {}", s.version)) });
        for l in &s.lines {
            rows.push(ChangeLine { kind: if l.kind == Kind::Item { 1 } else { 2 }, text: ss(l.text.as_str()) });
        }
    }
    m.changes.set_vec(rows);
    w.set_changes_heading(ss(heading));
    w.set_changes_setting(offer_setting);
    w.set_changes_open(true);
}

/// The About page: where the launcher's own update stands, and who contributed.
fn sync_about(app: &App, w: &MainWindow) {
    use crate::controller::AppUpdate;
    let in_place = crate::selfupdate::running_appimage().is_some();
    let can_install = crate::selfupdate::install_destination().is_some();
    let current = crate::selfupdate::VERSION;
    let saved = app.update_saved.as_ref().map(|p| p.display().to_string());
    // The line on the About page, then the window's own title and text.
    let (status, busy, available, title, detail) = match &app.app_update {
        AppUpdate::Idle => (String::new(), false, false, "Update available".to_string(), String::new()),
        AppUpdate::Checking => ("Checking for updates...".into(), true, false, "Checking for updates".into(), "One moment...".into()),
        AppUpdate::Current => (format!("You have the latest version ({current})."), false, false, "You are up to date".into(), format!("Version {current} is the newest there is.")),
        AppUpdate::Available(r) => {
            let how = if in_place {
                "Update now downloads it and replaces this AppImage.".to_string()
            } else {
                "This is not an AppImage install, so the new version is saved as an AppImage in ~/.local/bin and this copy stays as it is. If it came from a package, update it with your package manager instead.".to_string()
            };
            (format!("Version {} is available.", r.version), false, true, format!("Version {} is available", r.version), format!("You have version {current}. {how}"))
        }
        AppUpdate::Downloading(v, p) => (format!("Downloading version {v}... {p}%"), true, false, format!("Downloading version {v}"), format!("{p}% done")),
        AppUpdate::Installed(v) => (
            match &saved {
                Some(path) => format!("Version {v} is saved as {path}."),
                None => format!("Version {v} is installed. Restart bnet-client to use it."),
            },
            false,
            false,
            format!("Version {v} is ready"),
            match &saved {
                Some(path) => format!("It is saved as {path}. Start it from there; this copy is unchanged."),
                None => "Restart the launcher to use it.".to_string(),
            },
        ),
        AppUpdate::Failed(e) => (e.clone(), false, false, if e.starts_with("The update failed") { "The update failed" } else { "Could not check for updates" }.to_string(), e.split_once(". ").map_or(e.clone(), |(_, why)| why.to_string())),
    };
    w.set_update_popup_heading(ss(match &app.app_update {
        AppUpdate::Current => "You are up to date",
        AppUpdate::Failed(_) => "Update",
        AppUpdate::Installed(_) => "Update installed",
        _ => "Update available",
    }));
    w.set_update_popup_title(ss(title));
    w.set_update_popup_detail(ss(detail));
    w.set_update_progress(match &app.app_update {
        AppUpdate::Downloading(_, p) => f32::from(*p) / 100.0,
        _ => -1.0,
    });
    w.set_update_in_place(in_place);
    w.set_update_popup_open(app.update_popup);
    w.set_update_status(ss(status));
    w.set_update_busy(busy);
    w.set_update_available(available);
    w.set_update_can_install(can_install && matches!(&app.app_update, AppUpdate::Available(r) if r.appimage.is_some()));
    w.set_contributors(ss(app.contributors.join(", ")));
}

/// Like the main window, the Chats and Groups window carries the Battle.net icon; tried until both it and the icon exist.
fn give_popout_icon(app: &App, m: &Models) {
    if let (false, Some(pw), Some(icon)) = (m.pop_icon.get(), m.pop.borrow().as_ref(), app.app_icon.as_ref())
        && let Ok(i) = winit::window::Icon::from_rgba(icon.rgba.clone(), icon.w, icon.h)
    {
        m.pop_icon.set(pw.window().with_winit_window(|ww| ww.set_window_icon(Some(i))).is_some());
    }
}

/// Why a start has not been made yet.
const WAITS: &str = "Waiting for another game to sign in";

/// What the button says that closes a copy something else started. Not beside another "Close Game", which would be
/// for the launcher's own copy.
fn outside_button(app: &App, name: &str) -> &'static str {
    match app.outside(name) {
        Some(c) if app.copy(name).is_none_or(|own| own.behind && !own.stopping) => if c.stopping { "Closing..." } else { "Close Game" },
        _ => "",
    }
}

/// What the main button of a set-up game says, and whether it can be clicked.
fn main_button(app: &App, name: &str) -> (&'static str, bool) {
    let st = app.states.get(name);
    let updating = st.is_some_and(|s| s.updating.is_some());
    let not_installed = matches!(st.map(|s| &s.check), Some(Check::NotInstalled));
    if let Some(copy) = app.copy(name) {
        (if copy.stopping { "Closing..." } else if copy.behind { "Cancel Start" } else { "Close Game" }, !copy.stopping)
    } else if updating {
        (busy_label(app, name), !st.is_some_and(|s| s.cancelling) && !app.cleans(name))
    } else if app.cfg.queue.iter().any(|q| q == name) {
        ("Queued", true)
    } else if app.unavailable(name) {
        (if not_installed { "Install" } else { "Play" }, false)
    } else if app.cleaning_in_folder(name).is_some() {
        ("Freeing", false)
    } else if app.folder_downloading(name) {
        ("Downloading", false)
    } else if app.outdated(name) || matches!(st.map(|s| &s.check), Some(Check::Done(s)) if !s.up_to_date && !app.cleans(name)) {
        ("Update", true)
    } else if not_installed {
        (if app.install_record(name) { "Resume" } else { "Install" }, true)
    } else {
        ("Play", true)
    }
}

fn sync(app: &App, w: &MainWindow, m: &Models) {
    sync_install(app, w, m);
    if app.gs_changed.take() {
        load_family(app, w);
    }
    sync_modify(app, w, m);
    sync_downloads(app, w, m);
    sync_about(app, w);
    w.set_tray_available(app.tray.is_some());
    match &app.picker {
        Some((cat, g)) => {
            if m.groups.row_count() != cat.groups.len() {
                m.groups.set_vec(cat.groups.iter().map(|(n, _)| ss(n.as_str())).collect::<Vec<_>>());
            }
            let ids = cat.groups.get(*g).map(|(_, ids)| ids.as_slice()).unwrap_or(&[]);
            set_vec(
                &m.choices,
                ids.iter()
                    .map(|id| {
                        let pic = app.avatar_images.get(id);
                        AvatarChoice { id: *id as i32, name: ss(cat.names.get(id).map_or("", String::as_str)), image: pic.cloned().unwrap_or_default(), has_image: pic.is_some() }
                    })
                    .collect::<Vec<_>>(),
            );
            w.set_avatar_current(app.chat.own_avatar.map_or(-1, |a| a as i32));
            w.set_avatar_open(true);
        }
        None => w.set_avatar_open(false),
    }
    let web = w.global::<Web>();
    web.set_url(ss(app.web_url.as_str()));
    web.set_loading(app.web_loading);
    web.set_can_back(app.web_nav.0);
    web.set_can_forward(app.web_nav.1);
    web.set_available(app.web_available());
    web.set_cursor(app.web_cursor);
    w.set_gift_count(app.gifts.map_or(0, |n| n as i32));
    let sel_saved = app.selected.as_ref().and_then(|n| app.account(n));
    w.set_account_text(ss(match &sel_saved {
        Some(s) => s.battletag.clone().unwrap_or_else(|| format!("Account {}", s.account_id)),
        // Logged in with no game to show it on.
        None if app.chat_logged_in() => "Logged in".into(),
        None => "Log in".into(),
    }));
    if let Some(i) = app.icons.get("app") {
        w.set_app_icon(i.clone());
        w.set_has_app_icon(true);
    }

    // The games the launcher knows, flat: the favorites strip and the "+" menu come from here.
    let only_waits = |n: &String| app.states.get(n).is_some_and(|s| !s.copies.is_empty() && s.copies.iter().all(|c| c.behind));
    let status_of = |n: &String| match app.states.get(n) {
        _ if only_waits(n) => ("Waiting to start".to_string(), WARN),
        Some(s) if !s.copies.is_empty() => ("Playing".to_string(), GOOD),
        Some(s) if s.updating.is_some() => (busy_label(app, n).to_string(), ACCENT),
        Some(_) if app.unavailable(n) => ("Not available".to_string(), WEAK),
        Some(_) if app.outdated(n) => app.newest(n).map_or(("Update available".to_string(), WARN), |v| (v.to_string(), WEAK)),
        Some(GameState { check: Check::NotInstalled, .. }) => ("Not installed".to_string(), WEAK),
        Some(GameState { check: Check::Done(c), .. }) if !c.up_to_date => ("Update available".to_string(), WARN),
        Some(GameState { check: Check::Done(c), .. }) => (c.local_version.clone(), WEAK),
        Some(GameState { check: Check::Failed(_), .. }) => ("Check failed".to_string(), BAD),
        _ => (String::new(), WEAK),
    };
    let game_row = |n: &String| {
        let g = &app.cfg.games[n];
        let title = game_title(app, n, &g.product);
        let (status, color) = status_of(n);
        let icon = game_icon(app, n, &g.product);
        GameRow {
            name: ss(n.as_str()),
            selected: app.selected.as_deref() == Some(n.as_str()),
            favorite: app.cfg.settings.favorites.contains(n),
            title: ss(title.as_str()),
            status: ss(status),
            status_color: color,
            icon: icon.cloned().unwrap_or_default(),
            has_icon: icon.is_some(),
            tint: tint(&title),
            initials: ss(initials(&title)),
        }
    };
    let ordered = app.ordered_games();
    set_vec(&m.games, ordered.iter().map(game_row).collect());
    // The favorites, in the order they were added.
    set_vec(&m.favorites, app.cfg.settings.favorites.iter().filter(|n| app.cfg.games.contains_key(*n)).map(game_row).collect());
    w.set_selected(if app.selected.as_ref().is_some_and(|n| app.cfg.games.contains_key(n)) { 0 } else { -1 });

    // The library. "My Games" is what the account has, as far as that is known, and any other game that is set up here.
    {
        use bnet_core::catalog::{family_id, family_name};
        let fams = app.library_families();
        let search = app.lib_search.trim().to_lowercase();
        let (mut n_mine, mut n_installed, mut n_fav) = (0, 0, 0);
        let mut rows = Vec::new();
        for fam in &fams {
            let members: Vec<&String> = ordered.iter().filter(|n| family_id(&app.cfg.games[*n].product) == fam).collect();
            let mine = !members.is_empty() || !app.cfg.settings.not_owned.contains(fam);
            let installed: Vec<&String> = members.iter().copied().filter(|n| app.outdated(n) || !matches!(app.states.get(*n).map(|s| &s.check), Some(Check::NotInstalled))).collect();
            let lead = installed.first().or(members.first()).copied();
            let title = match lead {
                Some(n) if family_name(fam) == fam.as_str() => game_title(app, n, &app.cfg.games[n].product),
                _ => family_name(fam).to_string(),
            };
            let played: Vec<&String> = members.iter().copied().filter(|n| app.states.get(*n).is_some_and(|s| !s.copies.is_empty())).collect();
            let playing = !played.is_empty();
            let loading = members.iter().find(|n| app.states.get(**n).is_some_and(|s| s.updating.is_some()));
            // The card's own button is the main button of the version played last. While the game is busy it says with what.
            let ready = |n: &&String| installed.contains(n) && !app.unavailable(n);
            let last = members.iter().copied().find(|n| app.cfg.settings.last_played.get(fam) == Some(*n));
            let closes = |n: &&String| app.copy_to_close(n).is_some();
            let close = last.filter(closes).or_else(|| played.iter().copied().find(closes));
            let quick_name = close.or_else(|| last.filter(ready)).or_else(|| installed.iter().copied().find(ready)).or_else(|| members.iter().copied().find(|n| app.installs(n) && !app.unavailable(n))).or(lead);
            let (label, quick_on) = if playing {
                (if close.is_some() { "Game running" } else { "Closing..." }, false)
            } else if let Some(n) = loading {
                (busy_label(app, n), false)
            } else if members.iter().any(|n| app.cfg.queue.contains(*n)) {
                ("Queued", false)
            } else {
                quick_name.map_or(("Install", !app.cfg.settings.unavailable.contains(fam)), |n| main_button(app, n))
            };
            let named = |label: &str, n: &String| {
                let title = game_title(app, n, &app.cfg.games[n].product);
                format!("{label} {}", title.strip_prefix("WoW: ").unwrap_or(&title))
            };
            // One that something else started, or with another game account: as on the page, it can be started beside it.
            let again = close.filter(|n| app.copy(n).is_none()).map(|n| main_button(app, n)).filter(|b| *b == ("Play", true));
            let quick_running = if again.is_some() { label } else { "" };
            let (label, quick_on) = again.unwrap_or((label, quick_on));
            let quick = match quick_name {
                Some(n) if quick_on && (installed.len() > 1 || (label == "Resume" && members.len() > 1)) => named(label, n),
                _ => label.to_string(),
            };
            let copy = close.and_then(|n| app.copy_to_close(n));
            let quick_close = close.map(|n| match copy.and_then(|c| c.account.as_ref()).filter(|a| !a.is_empty()) {
                Some(account) if app.states[n].copies.len() > 1 => format!("Close {account}"),
                _ if played.len() > 1 => named("Close", n),
                _ => "Close Game".into(),
            });
            let (status, color) = if playing && played.iter().all(|n| only_waits(n)) {
                ("Waiting to start".to_string(), WARN)
            } else if playing {
                ("Playing".to_string(), GOOD)
            } else if let Some(n) = loading {
                (busy_label(app, n).to_string(), ACCENT)
            } else if installed.iter().any(|n| !app.unavailable(n) && app.has_update(n)) {
                ("Update available".to_string(), WARN)
            } else if installed.len() > 1 {
                (format!("{} Installed", installed.len()), GOOD)
            } else if installed.len() == 1 {
                ("Installed".to_string(), GOOD)
            } else {
                ("Not installed".to_string(), WEAK)
            };
            let icon = lead
                .and_then(|n| app.icons.get(&format!("official:{}", app.cfg.games[n].product)).or_else(|| app.icons.get(&format!("game:{n}"))))
                .or_else(|| app.icons.get(&format!("official:{fam}")))
                .or_else(|| app.icons.get(&format!("web:{fam}")));
            let art = app.icons.get(&format!("card:{fam}"));
            let favorite = lead.is_some_and(|n| app.cfg.settings.favorites.contains(n));
            n_mine += usize::from(mine);
            n_installed += usize::from(!installed.is_empty());
            n_fav += usize::from(favorite);
            let keep = match app.lib_filter {
                1 => !installed.is_empty(),
                2 => favorite,
                3 => true,
                _ => mine,
            };
            if keep && (search.is_empty() || title.to_lowercase().contains(&search)) {
                rows.push(LibRow {
                    name: ss(lead.map_or("", |n| n.as_str())),
                    product: ss(members.first().map_or(fam.as_str(), |n| app.cfg.games[*n].product.as_str())),
                    title: ss(title.as_str()),
                    status: ss(status),
                    status_color: color,
                    icon: icon.cloned().unwrap_or_default(),
                    has_icon: icon.is_some(),
                    art: art.cloned().unwrap_or_default(),
                    has_art: art.is_some(),
                    tint: tint(&title),
                    initials: ss(initials(&title)),
                    favorite,
                    installed: !installed.is_empty(),
                    can_favorite: lead.is_some(),
                    quick: ss(quick),
                    quick_on,
                    quick_running: ss(quick_running),
                    quick_close: ss(quick_close.unwrap_or_default()),
                    quick_name: ss(quick_name.map_or("", |n| n.as_str())),
                    quick_copy: ss(copy.and_then(|c| c.started_as.as_deref()).unwrap_or_default()),
                });
            }
        }
        set_vec(&m.library, rows);
        w.set_lib_mine(n_mine as i32);
        w.set_lib_all(fams.len() as i32);
        w.set_lib_installed(n_installed as i32);
        w.set_lib_favorites(n_fav as i32);
        w.set_lib_filter(app.lib_filter);
    }

    sync_error(app, w);

    w.set_view_news(app.cfg.settings.page_news);
    w.set_view_featured(app.cfg.settings.page_featured);
    w.set_view_art(app.cfg.settings.page_art);
    w.set_view_grid(app.cfg.settings.page_grid);
    w.set_view_version_box(app.cfg.settings.page_version_box);
    w.set_view_account_box(app.cfg.settings.page_account_box);

    if let Some(name) = app.selected.as_deref().filter(|n| app.cfg.games.contains_key(*n)) {
        let game = &app.cfg.games[name];
        let st = app.states.get(name);
        let (running, updating) = st.map(|s| (!s.copies.is_empty(), s.updating.is_some())).unwrap_or_default();
        // With the account that is picked: another one can be started beside it.
        let closes = app.copy(name).is_some();
        let gone = app.unavailable(name);
        let (version, can_update, checking) = match st.map(|s| &s.check) {
            _ if app.copy(name).is_some_and(|c| c.behind) => (WAITS.into(), false, false),
            _ if gone => (NOT_AVAILABLE.into(), false, false),
            None | Some(Check::Unknown) => (String::new(), false, false),
            Some(Check::NotInstalled) if app.outdated(name) => (unlisted_text(app, name), true, false),
            Some(Check::NotInstalled) => ("Not installed".into(), false, false),
            Some(Check::Checking) => ("Checking for updates...".into(), false, true),
            Some(Check::Done(s)) if s.up_to_date || app.cleans(name) => (format!("Version {}", s.local_version), false, false),
            Some(Check::Done(s)) => (update_text(s), true, false),
            Some(Check::Failed(e)) => (crate::problem::plain("Could not check for updates", e), false, false),
        };
        let failed = download_error(app, name).or_else(|| waiting_delete(app, name));
        let version = failed.clone().unwrap_or(version);
        w.set_version_builds(ss(if version == UPDATE { update_builds(app, name) } else { String::new() }));
        // A version that is not set up shows its own page, with Install in place of Play.
        let family = bnet_core::catalog::family_id(&game.product);
        let virt = app.page_product().filter(|p| *p != game.product);
        let product = virt.clone().unwrap_or_else(|| game.product.clone());
        w.set_page_virtual(virt.is_some());
        w.set_page_title(ss(if virt.is_some() { bnet_core::catalog::game_title(&product, None) } else { game_title(app, name, &game.product) }));
        w.set_page_name(ss(name));
        {
            let rows: Vec<NewsRow> = app
                .news_items
                .iter()
                .map(|i| {
                    let pic = app.icons.get(&format!("news:{}:big", i.id)).or_else(|| app.icons.get(&format!("news:{}", i.id)));
                    NewsRow {
                        id: ss(i.id.as_str()),
                        title: ss(i.title.as_str()),
                        summary: ss(i.summary.as_str()),
                        category: ss(i.category.as_str()),
                        date: ss(i.date.as_str()),
                        url: ss(i.url.as_str()),
                        thumb: pic.cloned().unwrap_or_default(),
                        has_thumb: pic.is_some(),
                    }
                })
                .collect();
            // Without the carousel the articles all go into the list.
            let lead = if app.cfg.settings.page_featured { 3 } else { 0 };
            set_vec(&m.news_featured, rows.iter().take(lead).cloned().collect());
            set_vec(&m.news_more, rows.iter().skip(lead).cloned().collect());
            w.set_news_status(ss(app.news_status()));
        }
        {
            let entries = app.version_entries(family);
            let current = entries.iter().find(|(_, g, p)| if virt.is_some() { *p == product } else { g.as_deref() == Some(name) });
            // The live versions, then the test realms: the list shows them under their own headings.
            set_vec(&m.versions, entries.iter().filter(|(_, _, p)| !bnet_core::catalog::is_test_realm(p)).map(|(t, _, _)| ss(t.as_str())).collect());
            set_vec(&m.versions_dev, entries.iter().filter(|(_, _, p)| bnet_core::catalog::is_test_realm(p)).map(|(t, _, _)| ss(t.as_str())).collect());
            w.set_version_current(ss(current.map_or_else(|| game_title(app, name, &game.product), |(t, _, _)| t.clone())));
            let shown = app.shown_versions(&product);
            let many = shown.len() > 1;
            let at = |p: &str| shown.iter().position(|q| q == p);
            // The ones shown first, in their order, then the rest.
            let mut order: Vec<&(String, Option<String>, String)> = shown.iter().filter_map(|p| entries.iter().find(|(_, _, q)| q == p)).collect();
            order.extend(entries.iter().filter(|(_, _, q)| at(q).is_none()));
            set_vec(
                &m.view_versions,
                order
                    .iter()
                    .map(|(t, _, p)| {
                        let i = if many { at(p) } else { None };
                        ViewVersion { product: ss(p.as_str()), title: ss(t.as_str()), checked: i.is_some(), main: *p == product, can_up: i.is_some_and(|i| i > 0), can_down: i.is_some_and(|i| i + 1 < shown.len()) }
                    })
                    .collect(),
            );
            w.set_main_slot(at(&product).unwrap_or(0) as i32);
            let built: Vec<(PanelRow, Vec<PanelLicense>)> = shown
                .iter()
                .enumerate()
                .filter_map(|(slot, p)| entries.iter().find(|(_, _, q)| q == p).map(|(t, g, p)| (slot, t, g, p)))
                .map(|(slot, t, g, p)| {
                    let (mut row, lic) = panel_row(app, name, t, g.as_deref(), p);
                    row.slot = slot as i32;
                    row.selected = *p == product;
                    (row, lic)
                })
                .collect();
            set_vec(&m.panel_licenses, built.iter().flat_map(|(_, l)| l.iter().cloned()).collect());
            set_vec(&m.panels, built.into_iter().map(|(r, _)| r).collect());
        }
        w.set_page_favorite(app.cfg.settings.favorites.iter().any(|f| f == name));
        w.set_version_text(ss(version));
        w.set_version_warn(can_update && app.newest(name).is_none() || failed.is_some());
        let not_installed = matches!(st.map(|s| &s.check), Some(Check::NotInstalled));
        let cleaning = app.cleaning_in_folder(name);
        let (label, enabled) = main_button(app, name);
        w.set_primary_label(ss(label));
        w.set_primary_hover(ss(if updating && !closes { "Pause" } else { "" }));
        w.set_primary_enabled(enabled);
        w.set_show_close_game(closes);
        w.set_show_cancel(updating || app.installs(name));
        w.set_repair_enabled(!running && !updating && !not_installed && !gone);
        w.set_delete_enabled(!running && !updating && !app.deletes(name) && virt.is_none() && (!not_installed || st.is_some_and(|s| s.files)));
        w.set_clean_enabled(app.can_clean(name));
        w.set_check_enabled(!updating && !checking);

        // Every version waits for the clean-up of the data they share, so each shows it.
        let shown = if updating { Some(name) } else { cleaning };
        w.set_progress_visible(shown.is_some());
        if let Some(n) = shown {
            let (frac, text) = download_progress(app, n, app.states.get(n));
            w.set_progress_value(frac);
            w.set_progress_text(ss(text));
        }

        if virt.is_some() {
            let gone = app.cfg.settings.unavailable.contains(&product);
            w.set_primary_label(ss(if cleaning.is_some() { "Freeing" } else { "Install" }));
            w.set_primary_hover(ss(""));
            w.set_primary_enabled(!gone && cleaning.is_none());
            w.set_show_close_game(false);
            w.set_show_cancel(false);
            w.set_progress_visible(cleaning.is_some());
            w.set_version_text(ss(if gone { NOT_AVAILABLE } else { "Not installed" }));
            w.set_version_warn(false);
            w.set_version_builds(ss(""));
        }

        // WoW license picker: every license of the account, banned ones included.
        let saved = app.account(name);
        if saved.is_some() {
            let names = login::license_names(game, name, &product);
            let (account_busy, lookup_busy, current) = st.map(|s| (s.account_busy, s.lookup_busy, s.account.clone().flatten())).unwrap_or_default();
            // The license picked for this version, else what the game is set to. A development build has none to offer: it
            // asks for its game account in the game.
            let current = saved.as_ref().and_then(|s| s.license_for(&product, current.as_deref()));
            // With no pick yet the box asks for one; it is shown whenever there is something to choose from.
            let region = game.region.to_uppercase();
            let label = |n: &str| format!("{n} ({region})");
            let known = current.as_ref().filter(|c| names.contains(c)).map(|c| label(c));
            let shown = known.clone().unwrap_or_else(|| if account_busy || lookup_busy { "...".into() } else { "Select account".into() });
            set_vec(&m.licenses, names.iter().map(|n| SharedString::from(label(n))).collect());
            w.set_license_current(ss(shown));
            // Not greyed out by a lookup, which can wait for another version to be closed.
            w.set_license_enabled(!account_busy);
            w.set_license_visible(names.len() > 1);
        } else {
            w.set_license_visible(false);
        }
        // Whether the chosen license may play, and how much game time it has.
        w.set_page_upgrade(ss(if upgrade_available(app, name, &product) { product.as_str() } else { "" }));
        let (notice, kind, gametime) = account_notice(app, name, &product);
        w.set_account_notice(ss(notice));
        w.set_account_notice_kind(kind);
        w.set_gametime_text(ss(gametime));
    }

    // Asking about the files of a cancelled install; the text stays while the dialog fades out.
    if let Some((name, remove, own, prefix)) = &app.cancel_ask
        && let Some(g) = app.cfg.games.get(name)
    {
        w.set_cancel_title(ss(game_title(app, name, &g.product)));
        w.set_cancel_folder(ss(g.root.display().to_string()));
        w.set_cancel_removes(*remove);
        w.set_cancel_entries(ss(own.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy()).collect::<Vec<_>>().join(", ")));
        w.set_cancel_prefix(ss(prefix.as_ref().map(|p| p.display().to_string()).unwrap_or_default()));
    }
    w.set_cancel_open(app.cancel_ask.is_some());

    // Asking about data no installed version needs any more; the text stays while the dialog fades out.
    if let Some((name, found)) = app.unused_ask.first()
        && let Some(g) = app.cfg.games.get(name)
    {
        w.set_unused_title(ss(game_title(app, name, &g.product)));
        w.set_unused_counted(found.is_some());
        let (bytes, given_up) = found.clone().unwrap_or_default();
        w.set_unused_kept(ss(given_up.iter().map(|p| bnet_core::catalog::product_label(p)).collect::<Vec<_>>().join(", ")));
        w.set_unused_size(ss(Some(bytes).filter(|b| *b > 0).map(|b| human_bytes(b as f64)).unwrap_or_default()));
    }
    w.set_unused_open(!app.unused_ask.is_empty());

    // Asking whether to delete a game; the text stays while the dialog fades out.
    if let Some((name, what, prefix)) = &app.delete_ask
        && let Some(g) = app.cfg.games.get(name)
    {
        let mut own: Vec<_> = what.personal.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy()).collect();
        own.sort();
        own.dedup();
        w.set_delete_title(ss(game_title(app, name, &g.product)));
        w.set_delete_folder(ss(what.dir.display().to_string()));
        w.set_delete_last(what.last);
        w.set_delete_waiting(ss(what.waiting.join(", ")));
        w.set_delete_entries(ss(first_names(&[what.entries.as_slice(), &what.inside].concat())));
        w.set_delete_waits(app.folder_plays(name));
        w.set_delete_own(ss(own.join(", ")));
        w.set_delete_prefix(ss(prefix.as_ref().map(|p| p.display().to_string()).unwrap_or_default()));
    }
    w.set_delete_open(app.delete_ask.is_some());

    // Login dialog
    match &app.login {
        Some(f) => {
            w.set_login_open(true);
            w.set_login_window_mode(f.window);
            w.set_login_url(ss(f.url.as_str()));
            w.set_login_error(ss(f.error.clone().unwrap_or_default()));
            w.set_login_busy(f.busy);
        }
        None => w.set_login_open(false),
    }
}

/// Whether the license a version plays with lacks the expansion the product database offers an upgrade to. Nothing is
/// offered until the service has said what the license has (an empty list would otherwise look like owning nothing).
fn upgrade_available(app: &App, lead: &str, product: &str) -> bool {
    let Some(up) = app.upgrades.get(product) else { return false };
    let Some(saved) = app.account(lead) else { return false };
    // The official launcher offers it to US and EU accounts, and not on the test servers.
    if bnet_core::catalog::is_test_realm(product) || !["US", "EU"].contains(&saved.region.to_uppercase().as_str()) {
        return false;
    }
    let registry = app.states.get(lead).and_then(|s| s.account.clone().flatten());
    let Some(name) = saved.license_for(product, registry.as_deref()) else { return false };
    let Some(license) = saved.licenses_for(product).iter().find(|l| l.name == name) else { return false };
    // A banned, suspended or locked license has nothing to upgrade.
    matches!(app.account_status.get(&license.id), Some(Ok(st)) if !st.banned && !st.suspended && !st.locked && !st.licenses.is_empty() && !st.licenses.iter().any(|l| up.owned.contains(l)))
}

/// What a game with a running download does.
fn busy_label(app: &App, name: &str) -> &'static str {
    match app.states.get(name).map(|s| &s.check) {
        _ if app.deletes(name) => "Deleting",
        _ if app.cleans(name) => "Freeing",
        Some(Check::NotInstalled) if !app.outdated(name) => "Installing",
        _ => "Updating",
    }
}

/// How far deleting unused data is, and the bytes freed so far and in the end, once that is known.
fn cleaning_progress(st: Option<&GameState>) -> Option<(f32, String, String)> {
    let (done, total, ..) = st?.progress?;
    Some((done as f32 / total.max(1) as f32, human_bytes(done as f64), human_bytes(total as f64)))
}

/// A running download's bar and line. Once its full size is known the figure is the overall one, across pauses and
/// restarts; the saved figure stays while the engine reports no bytes (it reports none while it checks files).
fn download_progress(app: &App, name: &str, st: Option<&GameState>) -> (f32, String) {
    if app.cleans(name) {
        return cleaning_progress(st).map_or((0.0, "Preparing...".into()), |(v, done, total)| (v, format!("Freeing  {done} / {total}  {:.0}%", v * 100.0)));
    }
    let speed = st.and_then(|s| speeds(&s.samples)).map(|s| s.0);
    let flow = st.map(|s| s.flow).unwrap_or_default();
    let overall = app.cfg.downloads.get(name).filter(|p| p.full > 0).map(|p| progress_line(p.done, p.full, speed, &flow));
    match st.and_then(|s| s.progress) {
        Some((_, _, bd, bt)) if bd >= bt && flow.files_left > 0 => {
            let left = time_left(0, None, &flow).map(|s| format!("  {} left", human_eta(s))).unwrap_or_default();
            (1.0, format!("Writing files...{left}"))
        }
        Some((_, _, bd, bt)) if bt > 0 => overall.unwrap_or_else(|| progress_line(bd, bt, speed, &flow)),
        Some((d, t, _, _)) => (overall.map_or(d as f32 / t.max(1) as f32, |o| o.0), format!("Checking files...  {d} / {t}")),
        None => overall.unwrap_or((0.0, "Preparing...".to_string())),
    }
}

/// The Download Manager: one row per set-up game, by name, so a card stays the same row of the model while it moves
/// between the sections, and slides there.
fn sync_downloads(app: &App, w: &MainWindow, m: &Models) {
    // One told to stop is on its way back to the queue or to Available, and shows there already.
    let running = |n: &str| app.states.get(n).is_some_and(|s| s.updating.is_some() && !s.cancelling);
    let mut run: Vec<&String> = app.cfg.games.keys().filter(|n| running(n)).collect();
    run.sort_by_key(|n| app.states[*n].started);
    let queued: Vec<&String> = app.cfg.queue.iter().filter(|n| app.cfg.games.contains_key(*n) && !running(n)).collect();
    let available = app.available();
    let rows = app
        .cfg
        .games
        .iter()
        .map(|(n, g)| {
            let (section, slot) = [run.iter().position(|r| *r == n), queued.iter().position(|q| *q == n), available.iter().position(|a| a == n)]
                .into_iter()
                .enumerate()
                .find_map(|(sec, at)| at.map(|i| (sec as i32, i as i32)))
                .unwrap_or((-1, 0));
            let st = app.states.get(n);
            let saved = app.cfg.downloads.get(n);
            let pct = saved.filter(|p| p.full > 0).map_or(0, |p| p.done.min(p.full) * 100 / p.full);
            let mut row = DlRow { section, slot, can_cancel: app.installs(n), stops: app.cleans(n), ..Default::default() };
            match section {
                0 if app.cleans(n) => {
                    (row.bytes, row.speed, row.disk, row.written) = ("-".into(), "-".into(), "-".into(), "-".into());
                    row.status = "Initializing… please wait".into();
                    if let Some((value, done, total)) = cleaning_progress(st) {
                        row.value = value;
                        row.status = ss(format!("Freeing disk space – {:.0}%", value * 100.0));
                        row.written = ss(format!("{done} / {total}"));
                        row.disk = "freed".into();
                    }
                }
                0 => {
                    let value = download_progress(app, n, st).0;
                    row.value = value;
                    let flow = st.map(|s| s.flow).unwrap_or_default();
                    let writing = flow.files_left > 0 && st.and_then(|s| s.progress).is_some_and(|(_, _, bd, bt)| bd >= bt);
                    row.status = ss(match st.and_then(|s| s.progress) {
                        Some(_) if writing => "Writing files…".into(),
                        Some((.., bt)) if bt > 0 => format!("Downloading – {:.0}%", value * 100.0),
                        Some(_) => "Checking files…".into(),
                        None => "Initializing… please wait".into(),
                    });
                    // The overall figure once the full size is known, else what the engine reports.
                    let bytes = saved.filter(|p| p.full > 0).map(|p| (p.done.min(p.full), p.full)).or_else(|| st.and_then(|s| s.progress).filter(|p| p.3 > 0).map(|p| (p.2.min(p.3), p.3)));
                    let speeds = st.and_then(|s| speeds(&s.samples));
                    let rate = |s: Option<f64>| ss(s.map_or_else(|| "-".into(), |s| format!("{}/s", human_bytes(s))));
                    row.bytes = ss(bytes.map_or_else(|| "-".into(), |(d, t)| format!("{} / {}", human_bytes(d as f64), human_bytes(t as f64))));
                    row.speed = rate(speeds.map(|s| s.0).filter(|_| !writing));
                    row.disk = rate(speeds.map(|s| s.1));
                    // The engine counts from its last start; what was done before that is on the disk too.
                    let now = st.and_then(|s| s.progress).map_or(0, |p| p.2);
                    row.written = ss(bytes.map_or_else(|| "-".into(), |(d, _)| format!("{} written", human_bytes((d.saturating_sub(now) + flow.written) as f64))));
                    let rest = if writing { Some(0) } else { bytes.map(|(d, t)| t - d) };
                    let left = rest.and_then(|b| time_left(b, speeds.map(|s| s.0), &flow));
                    row.eta = ss(left.map_or_else(|| "Calculating".into(), |s| format!("{} left", human_eta(s))));
                }
                1 if app.deletes(n) && app.waits_for_game(n) => row.status = "Waiting to delete – close the game first".into(),
                1 if app.waits_for_game(n) => row.status = "Waiting – close the game first".into(),
                1 if app.deletes(n) => row.status = "Queued – deletes the game".into(),
                1 if app.cleans(n) => row.status = "Queued – frees disk space".into(),
                1 => row.status = ss(format!("Queued – {pct}%")),
                2 => {
                    // A newer build releases a paused one, which is then an update like any other.
                    row.status = ss(match saved.filter(|p| p.held) {
                        Some(p) if p.kind == DownloadKind::Repair => format!("Repair paused – {pct}%"),
                        Some(_) => format!("Paused – {pct}%"),
                        None if !app.outdated(n) && matches!(st.map(|s| &s.check), Some(Check::NotInstalled)) => format!("Paused – {pct}%"),
                        None => app.newest(n).map_or_else(|| "Update Available".into(), |v| format!("Version {v}")),
                    });
                    row.error = ss(download_error(app, n).unwrap_or_default());
                }
                _ => {}
            }
            let title = game_title(app, n, &g.product);
            let icon = game_icon(app, n, &g.product);
            DlRow {
                name: ss(n.as_str()),
                icon: icon.cloned().unwrap_or_default(),
                has_icon: icon.is_some(),
                tint: tint(&title),
                initials: ss(initials(&title)),
                title: ss(title),
                ..row
            }
        })
        .collect();
    set_vec(&m.dl_rows, rows);
    w.set_dl_running(run.len() as i32);
    w.set_dl_queued(queued.len() as i32);
    w.set_dl_available(available.len() as i32);
    w.set_dl_count((run.len() + queued.len()) as i32);
    w.set_dl_updates(available.iter().any(|n| app.has_update(n)));
    w.set_dl_active(!run.is_empty());
}

/// The error a paused download failed with, for the version line.
fn download_error(app: &App, name: &str) -> Option<String> {
    app.cfg.downloads.get(name).filter(|p| p.held).and_then(|p| p.error.as_ref()).map(|e| crate::problem::plain("Download failed", e))
}

/// What a game that is to be deleted waits for, for the version line.
fn waiting_delete(app: &App, name: &str) -> Option<String> {
    let waits = app.deletes(name) && app.states.get(name).is_none_or(|s| s.updating.is_none());
    waits.then(|| if app.waits_for_game(name) { "Will be deleted once the game is closed" } else { "Queued to be deleted" }.into())
}

/// One version shown beside the page's own: the same Play, Install, Update or Close as on the page.
fn panel_row(app: &App, lead: &str, title: &str, game: Option<&str>, product: &str) -> (PanelRow, Vec<PanelLicense>) {
    let st = game.and_then(|n| app.states.get(n));
    let (running, updating) = (game.is_some_and(|n| app.copy(n).is_some()), st.is_some_and(|s| s.updating.is_some()));
    let gone = app.cfg.settings.unavailable.contains(product);
    let cleaning = app.cleaning_in_folder(game.unwrap_or(lead));
    let (version, warn) = match (game, st.map(|s| &s.check)) {
        (Some(n), _) if app.copy(n).is_some_and(|c| c.behind) => (WAITS.to_string(), false),
        _ if gone => (NOT_AVAILABLE.to_string(), false),
        (Some(n), _) if app.outdated(n) => (unlisted_text(app, n), app.newest(n).is_none()),
        (None, _) | (_, Some(Check::NotInstalled)) => ("Not installed".to_string(), false),
        (Some(n), Some(Check::Done(s))) if s.up_to_date || app.cleans(n) => (format!("Version {}", s.local_version), false),
        (_, Some(Check::Done(s))) => (update_text(s), true),
        (_, Some(Check::Checking)) => ("Checking for updates...".to_string(), false),
        _ => (String::new(), false),
    };
    let failed = game.and_then(|n| download_error(app, n).or_else(|| waiting_delete(app, n)));
    let (version, warn) = (failed.clone().unwrap_or(version), warn || failed.is_some());
    let (label, enabled) = match game {
        Some(n) => main_button(app, n),
        None if !gone && cleaning.is_some() => ("Freeing", false),
        None => ("Install", !gone),
    };
    let cleaning_bar = || cleaning.map(|n| download_progress(app, n, app.states.get(n))).unwrap_or_default();
    let progress = match game {
        Some(n) if updating => download_progress(app, n, st),
        _ => cleaning_bar(),
    };
    let art = app.icons.get(&format!("panel:{product}"));
    let logo = app.icons.get(&format!("logo:{product}"));
    // The licenses this version can play with, and the one it does.
    let saved = app.account(lead);
    let registry = app.states.get(lead).and_then(|s| s.account.clone().flatten());
    let region = app.cfg.games.get(lead).map(|g| g.region.to_uppercase()).unwrap_or_default();
    let names: Vec<String> = saved.as_ref().map(|s| s.licenses_for(product).iter().map(|l| l.name.clone()).collect()).unwrap_or_default();
    let current = saved.as_ref().and_then(|s| s.license_for(product, registry.as_deref())).filter(|c| names.contains(c));
    let licenses: Vec<PanelLicense> = names.iter().map(|n| PanelLicense { product: ss(product), label: ss(format!("{n} ({region})")), current: current.as_deref() == Some(n.as_str()) }).collect();
    let (notice, notice_kind, gametime) = account_notice(app, lead, product);
    let (account_busy, lookup_busy) = app.states.get(lead).map(|s| (s.account_busy, s.lookup_busy)).unwrap_or_default();
    let row = PanelRow {
        product: ss(product),
        name: ss(game.unwrap_or("")),
        title: ss(title),
        has_art: art.is_some(),
        art: art.cloned().unwrap_or_default(),
        logo: logo.cloned().unwrap_or_default(),
        label: ss(label),
        hover_label: ss(if updating && !running { "Pause" } else { "" }),
        outside_label: ss(game.map_or("", |n| outside_button(app, n))),
        enabled,
        version_builds: ss(game.filter(|_| version == UPDATE).map(|n| update_builds(app, n)).unwrap_or_default()),
        version_text: ss(version),
        version_warn: warn,
        running,
        license: ss(current.as_deref().map_or_else(|| if account_busy || lookup_busy { "...".to_string() } else { "Select account".to_string() }, |c| format!("{c} ({region})"))),
        license_visible: names.len() > 1,
        license_count: names.len() as i32,
        slot: 0,
        selected: false,
        progress_visible: updating || cleaning.is_some(),
        progress_value: progress.0,
        progress_text: ss(progress.1),
        license_enabled: !account_busy,
        notice: ss(notice),
        notice_kind,
        gametime: ss(gametime),
        upgrade: upgrade_available(app, lead, product),
    };
    (row, licenses)
}

/// The banned/locked line and the game time line for the license the game uses.
fn account_notice(app: &App, name: &str, product: &str) -> (&'static str, i32, String) {
    let Some(saved) = app.account(name) else { return ("", 0, String::new()) };
    let current = saved.license_for(product, app.states.get(name).and_then(|s| s.account.clone().flatten()).as_deref());
    let licenses = saved.licenses_for(product);
    let license = licenses.iter().find(|l| current.as_deref() == Some(l.name.as_str())).or_else(|| (licenses.len() == 1).then(|| &licenses[0]));
    let Some(Ok(s)) = license.and_then(|l| app.account_status.get(&l.id)) else { return ("", 0, String::new()) };
    let (notice, kind) = if s.banned {
        ("Account Banned", 1)
    } else if s.suspended {
        ("Account Suspended", 2)
    } else if s.locked {
        ("Account Locked", 2)
    } else {
        ("", 0)
    };
    let mut time = gametime_text(s, std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()));
    // The test servers' licenses have no game time of their own.
    if time.is_empty() && !bnet_core::catalog::is_test_realm(product) {
        time = "No game time".into();
    }
    (notice, kind, time)
}

/// How long the game time lasts, from the time the service gives (seconds, milliseconds or microseconds since 1970).
fn gametime_text(s: &bnet_core::social::AccountStatus, now: u64) -> String {
    if s.unlimited_time {
        return "Game time: unlimited".into();
    }
    let Some(t) = s.play_time_expires else { return String::new() };
    let end = if t > 100_000_000_000_000 { t / 1_000_000 } else if t > 100_000_000_000 { t / 1000 } else { t };
    let what = if s.subscription { "Subscription" } else { "Game time" };
    if end <= now {
        return format!("{what} ended");
    }
    let left = end - now;
    let days = left / 86_400;
    match (days, s.recurring) {
        (0, _) => format!("{what}: less than a day left"),
        (d, true) => format!("Subscription renews in {d} {}", if d == 1 { "day" } else { "days" }),
        (d, false) => format!("{what}: {d} {} left", if d == 1 { "day" } else { "days" }),
    }
}

fn status_index(s: Status) -> i32 {
    match s {
        Status::Offline => 0,
        Status::Online => 1,
        Status::Away => 2,
        Status::Busy => 3,
    }
}

fn status_text(s: Status) -> &'static str {
    match s {
        Status::Offline => "Offline",
        Status::Online => "Online",
        Status::Away => "Away",
        Status::Busy => "Busy",
    }
}

/// Today's messages show the time alone, older ones the date too.
/// How to draw a program code from a friend's presence: the icon of that game when it is installed here, else letters.
fn game_look(app: &App, program: Option<&str>, activity: &str) -> (Option<slint::Image>, String, Color) {
    // Away, Busy and In App are not a game, even when a game account is still signed in.
    let idle = ["away", "busy", "in app"].iter().any(|s| activity.trim().eq_ignore_ascii_case(s));
    let Some(code) = program.filter(|_| !idle) else { return (None, String::new(), Color::default()) };
    let entry = bnet_core::catalog::CATALOG.iter().find(|e| e.program.eq_ignore_ascii_case(code));
    // A game the launcher cannot install (Call of Duty, say) is still named, with its picture where there is one.
    let other = if entry.is_none() { bnet_core::catalog::other_game(code) } else { None };
    // Every WoW reports the same program; the activity tells which one it is, and the icon is that game's own.
    let product = entry.map(|e| if bnet_core::catalog::family_id(e.product) == "wow" { bnet_core::catalog::wow_product_of(activity) } else { e.product }).or_else(|| other.map(|o| o.product));
    // Blizzard's flat icon, as in the official friends list; the one from the game's folder only until that has loaded.
    let flat = product.and_then(|p| app.icons.get(&format!("web:{p}")));
    let icon = flat.or_else(|| product.and_then(|p| app.cfg.games.iter().find(|(_, g)| g.product == p)).and_then(|(n, _)| app.icons.get(&format!("game:{n}"))));
    let title = match (product, other) {
        (_, Some(o)) => o.name.to_string(),
        (Some("wow" | "wowf"), _) => bnet_core::catalog::game_title(product.unwrap_or("wow"), None),
        (Some(p), _) => bnet_core::catalog::display_name(p).to_string(),
        (None, _) => code.to_string(),
    };
    (icon.cloned(), initials(&title), tint(&title))
}

fn app_web(a: &Rc<RefCell<App>>, line: String) {
    a.borrow().web_command(line);
}

/// Puts text on the clipboard through `wl-copy` on Wayland, `xclip` or `xsel` on X11 (Slint has no clipboard call).
fn copy_to_clipboard(text: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let text = text.to_string();
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    // Off the window's thread: a long text takes a moment to hand over.
    std::thread::spawn(move || {
        let tools: &[(&str, &[&str])] = if wayland { &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"]), ("xsel", &["--clipboard", "--input"])] } else { &[("xclip", &["-selection", "clipboard"]), ("xsel", &["--clipboard", "--input"]), ("wl-copy", &[])] };
        for (tool, args) in tools {
            let Ok(mut child) = Command::new(tool).args(*args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { continue };
            if let Some(mut si) = child.stdin.take() {
                let _ = si.write_all(text.as_bytes());
            }
            // They hand the text to a copy of themselves in the background and exit.
            let _ = child.wait();
            return;
        }
    });
}

fn now_us() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64)
}

fn format_time(us: u64) -> String {
    use chrono::Local;
    let Some(t) = i64::try_from(us).ok().and_then(chrono::DateTime::from_timestamp_micros) else { return String::new() };
    let t = t.with_timezone(&Local);
    t.format("%d.%m.%Y %H:%M").to_string()
}

fn sync_error(app: &App, w: &MainWindow) {
    w.set_error_text(ss(app.error.clone().unwrap_or_default()));
    w.set_error_logged(app.error.as_ref().is_some_and(|e| e.ends_with(crate::problem::LOG_HINT)));
}

/// Pushes the friends list and the open conversation into the panel.
fn sync_chat(app: &App, w: &MainWindow, m: &Models) {
    // What is done in the panel can fail too.
    sync_error(app, w);
    let c = &app.chat;
    let soc = w.global::<Social>();
    let logged = app.chat_logged_in();
    soc.set_link(match (&c.link, logged) {
        (_, false) => 0,
        _ if c.lost_at.is_some() => 2,
        (Link::Off | Link::Connecting | Link::Verifying, true) => 1,
        (Link::Online, true) => 2,
        (Link::Offline { .. }, true) => 3,
    });
    soc.set_busy(app.social_busy || app.login.is_some());
    let (note, reconnect) = match &c.link {
        _ if c.lost_at.is_some() => (String::new(), false),
        Link::Connecting => ("Connecting...".to_string(), false),
        Link::Verifying => ("Waiting for the security check window...".to_string(), false),
        Link::Offline { reason, retrying } => {
            let mut why = crate::problem::plain("Offline", reason);
            // Only the logs say more about an unknown cause.
            if !why.contains(crate::problem::UNKNOWN) {
                why = why.replace(crate::problem::LOG_HINT, "");
            }
            (why.trim_end().to_string() + if *retrying { " (retrying)" } else { "" }, !*retrying)
        }
        _ => (String::new(), false),
    };
    soc.set_note(ss(note));
    soc.set_can_reconnect(reconnect);
    soc.set_unread_total(c.unread_total() as i32);
    soc.set_can_send(matches!(c.link, Link::Online));

    let now = now_us();
    let to_row = |r: crate::chat::Row| {
        let avatar = r.avatar.and_then(|a| app.avatar_images.get(&a));
        let look = game_look(app, r.game.as_deref(), &r.sub);
        FriendRow {
            kind: match r.kind {
                RowKind::Header => 0,
                RowKind::Friend => 1,
                RowKind::Received => 2,
                RowKind::Sent => 3,
            },
            id: ss(r.id.to_string()),
            name: ss(r.name),
            tag: ss(r.tag),
            sub: ss(r.sub),
            status: status_index(r.status),
            unread: r.unread as i32,
            favorite: r.favorite,
            real_id: r.real_id,
            can_manage: r.friend,
            avatar: avatar.cloned().unwrap_or_default(),
            has_avatar: avatar.is_some(),
            has_game: r.game.is_some(),
            game_icon: look.0.clone().unwrap_or_default(),
            has_game_icon: look.0.is_some(),
            game_initials: ss(look.1),
            game_tint: look.2,
            note: ss(r.note),
            since: ss(r.since),
            since_date: ss(r.since_date),
            key: ss(r.key),
            expanded: r.expanded,
        }
    };
    set_vec(&m.friends, c.rows(&app.chat_filter, now).into_iter().map(to_row).collect::<Vec<_>>());
    if c.show_chats {
        set_vec(&m.chats, c.conversations(&app.pop_filter, now).into_iter().map(to_row).collect::<Vec<_>>());
        if let Some(pw) = m.pop.borrow().as_ref() {
            sync_popout(app, pw, m);
        }
    }
    let own = c.own_avatar.and_then(|a| app.avatar_images.get(&a));
    soc.set_own_avatar(own.cloned().unwrap_or_default());
    soc.set_own_has_avatar(own.is_some());
    soc.set_own_name(ss(c.me.as_deref().map(crate::chat::base_name).unwrap_or_default()));
    soc.set_own_tag(ss(c.me.as_deref().and_then(|m| m.find('#').map(|i| &m[i..])).unwrap_or_default()));
    let region = &app.cfg.settings.region;
    let region_name = bnet_core::catalog::REGIONS.iter().find(|r| r.0.eq_ignore_ascii_case(region)).map_or(region.as_str(), |r| r.1);
    soc.set_own_region(ss(region_name.split(" (").next().unwrap_or(region_name)));

    match c.open {
        Some(peer) => {
            soc.set_chat_open(true);
            soc.set_chat_id(ss(peer.to_string()));
            soc.set_chat_favorite(c.friend(peer).is_some_and(|f| f.favorite));
            soc.set_chat_real_id(c.friend(peer).is_some_and(|f| f.real_id));
            soc.set_chat_note(ss(c.friend(peer).and_then(|f| f.note.clone()).unwrap_or_default()));
            soc.set_chat_name(ss(c.name(peer)));
            let (sub, st) = chat_sub(c, peer);
            soc.set_chat_sub(ss(sub));
            soc.set_chat_status(st);
            let pic = c.avatar_of(peer).and_then(|a| app.avatar_images.get(&a));
            soc.set_chat_avatar(pic.cloned().unwrap_or_default());
            soc.set_chat_has_avatar(pic.is_some());
            let msgs = chat_msgs(c, peer);
            soc.set_chat_text(ss(transcript(&msgs)));
            set_vec(&m.chat, msgs);
        }
        None => {
            soc.set_chat_open(false);
            soc.set_chat_text(ss(""));
            set_vec(&m.chat, vec![]);
        }
    }
}

/// The line under a conversation's name and the friend's status as a number.
fn chat_sub(c: &crate::chat::Chats, peer: u64) -> (String, i32) {
    let st = c.status_of(peer);
    let sub = if c.is_typing(peer) { "typing...".to_string() } else { c.activity_of(peer).map(String::from).unwrap_or_else(|| status_text(st).to_string()) };
    (sub, status_index(st))
}

/// A conversation as plain text: who and when, then what was said. One text, so the whole chat can be marked and copied.
fn transcript(msgs: &[ChatMsg]) -> String {
    msgs.iter().map(|m| format!("{} - {}\n{}", m.sender, m.time, m.text)).collect::<Vec<_>>().join("\n\n")
}

fn chat_msgs(c: &crate::chat::Chats, peer: u64) -> Vec<ChatMsg> {
    let peer_name = c.name(peer);
    c.messages(peer)
        .iter()
        .map(|x| {
            let mine = x.from == c.own_id;
            ChatMsg { mine, sender: ss(if mine { "You" } else { peer_name.as_str() }), text: ss(x.text.as_str()), time: ss(format_time(x.time_us)) }
        })
        .collect()
}

/// Fills the Chats and Groups window from the same state as the friends panel.
fn sync_popout(app: &App, pw: &ChatsWindow, m: &Models) {
    let c = &app.chat;
    pw.set_can_send(matches!(c.link, Link::Online));
    // The window has its own copy of the text sizes.
    let fonts = pw.global::<Fonts>();
    fonts.set_scale(app.cfg.settings.interface_text_percent as f32 / 100.0);
    fonts.set_chat(app.cfg.settings.chat_text_percent as f32 / 100.0);
    pw.global::<Motion>().set_on(app.cfg.settings.animations);
    match c.popout {
        Some(peer) => {
            pw.set_active_id(ss(peer.to_string()));
            pw.set_chat_open(true);
            pw.set_chat_id(ss(peer.to_string()));
            pw.set_chat_favorite(c.friend(peer).is_some_and(|f| f.favorite));
            pw.set_chat_real_id(c.friend(peer).is_some_and(|f| f.real_id));
            pw.set_chat_note(ss(c.friend(peer).and_then(|f| f.note.clone()).unwrap_or_default()));
            pw.set_chat_can_manage(c.friend(peer).is_some());
            pw.set_chat_name(ss(c.name(peer)));
            let (sub, st) = chat_sub(c, peer);
            pw.set_chat_sub(ss(sub));
            pw.set_chat_status(st);
            let pic = c.avatar_of(peer).and_then(|a| app.avatar_images.get(&a));
            pw.set_chat_avatar(pic.cloned().unwrap_or_default());
            pw.set_chat_has_avatar(pic.is_some());
            let msgs = chat_msgs(c, peer);
            pw.set_chat_text(ss(transcript(&msgs)));
            set_vec(&m.pop_msgs, msgs);
        }
        None => {
            pw.set_active_id(ss(""));
            pw.set_chat_open(false);
            pw.set_chat_text(ss(""));
            set_vec(&m.pop_msgs, vec![]);
        }
    }
}

/// Shows the Chats and Groups window, making it first if need be.
fn show_popout(app: &Rc<RefCell<App>>, main: &slint::Weak<MainWindow>, m: &Rc<Models>) {
    if m.pop.borrow().is_none() {
        let Ok(pw) = ChatsWindow::new() else { return };
        pw.set_chats(ModelRc::from(m.chats.clone()));
        pw.set_chat_msgs(ModelRc::from(m.pop_msgs.clone()));
        let refresh = {
            let (app, main, m) = (app.clone(), main.clone(), m.clone());
            Rc::new(move || {
                if let Some(win) = main.upgrade() {
                    sync_chat(&app.borrow(), &win, &m);
                }
            })
        };
        {
            let (app, refresh) = (app.clone(), refresh.clone());
            pw.on_pick(move |id| {
                if let Ok(id) = id.parse::<u64>() {
                    let mut a = app.borrow_mut();
                    for c in a.chat.open_popout(id) {
                        a.chat_send(c);
                    }
                }
                refresh();
            });
        }
        {
            let (app, refresh) = (app.clone(), refresh.clone());
            pw.on_filter_changed(move |t| {
                let mut a = app.borrow_mut();
                a.pop_filter = t.to_string();
                a.chat.dirty = true;
                drop(a);
                refresh();
            });
        }
        {
            let (app, refresh) = (app.clone(), refresh.clone());
            pw.on_send(move |text| {
                {
                    let a = app.borrow();
                    if let Some(peer) = a.chat.popout {
                        a.chat_send(Command::Send { to: peer, text: text.trim().to_string() });
                    }
                }
                refresh();
            });
        }
        {
            let app = app.clone();
            let typing = std::cell::Cell::new(false);
            pw.on_typing(move |on| {
                let a = app.borrow();
                if let (true, Some(peer)) = (typing.replace(on) != on, a.chat.popout) {
                    a.chat_send(Command::Typing { peer, typing: on });
                }
            });
        }
        {
            let weak = pw.as_weak();
            pw.global::<Menu>().on_picked(move |kind, arg, action| {
                if let (true, Some(win)) = (matches!(kind.as_str(), "friend" | "confirm" | "note"), weak.upgrade()) {
                    win.invoke_friend_action(arg, action);
                }
            });
        }
        {
            let (app, refresh) = (app.clone(), refresh.clone());
            pw.on_friend_action(move |id, action| {
                if let Ok(id) = id.parse::<u64>() {
                    app.borrow_mut().friend_action(id, &action);
                }
                refresh();
            });
        }
        {
            let weak = pw.as_weak();
            pw.on_drag_window(move |x, y| {
                if let Some(win) = weak.upgrade() {
                    win.window().with_winit_window(|ww| {
                        let _ = ww.drag_window();
                    });
                    release_pointer(&win, x, y);
                }
            });
            let weak = pw.as_weak();
            pw.on_resize_window(move |dir, x, y| {
                if let Some(win) = weak.upgrade() {
                    win.window().with_winit_window(|ww| {
                        let _ = ww.drag_resize_window(resize_direction(dir));
                    });
                    release_pointer(&win, x, y);
                }
            });
            let (weak, app) = (pw.as_weak(), app.clone());
            pw.on_close_window(move || {
                app.borrow_mut().chat.show_chats = false;
                if let Some(win) = weak.upgrade() {
                    hide_window(win.window());
                }
            });
        }
        {
            let (weak, app) = (pw.as_weak(), app.clone());
            pw.window().on_close_requested(move || {
                app.borrow_mut().chat.show_chats = false;
                if let Some(win) = weak.upgrade() {
                    hide_window(win.window());
                }
                slint::CloseRequestResponse::KeepWindowShown
            });
        }
        *m.pop.borrow_mut() = Some(pw);
    }
    app.borrow_mut().chat.show_chats = true;
    app.borrow_mut().chat.dirty = true;
    if let (Some(pw), Some(win)) = (m.pop.borrow().as_ref(), main.upgrade()) {
        let _ = pw.show();
        m.pop_icon.set(false);
        sync_chat(&app.borrow(), &win, m);
    }
}

/// The games listed in the settings: every known game, then any installed product of an unknown one.
fn settings_games(app: &App) -> Vec<String> {
    let mut v: Vec<String> = bnet_core::catalog::families().into_iter().map(String::from).collect();
    for g in app.cfg.games.values() {
        let f = bnet_core::catalog::family_id(&g.product);
        if !v.iter().any(|x| x == f) {
            v.push(f.to_string());
        }
    }
    v
}

fn family_rows(app: &App) -> Vec<FamilyRow> {
    settings_games(app)
        .iter()
        .map(|f| {
            let n = app.cfg.games.values().filter(|g| bnet_core::catalog::family_id(&g.product) == f).count();
            let detail = match n {
                0 => "Not added".to_string(),
                1 => "1 version".to_string(),
                n => format!("{n} versions"),
            };
            FamilyRow { title: ss(bnet_core::catalog::family_name(f)), detail: ss(detail) }
        })
        .collect()
}

fn region_index(code: &str) -> i32 {
    bnet_core::catalog::REGIONS.iter().position(|(c, _)| c.eq_ignore_ascii_case(code)).unwrap_or(1) as i32
}

fn region_code(index: i32) -> String {
    bnet_core::catalog::REGIONS.get(index.max(0) as usize).map_or("eu", |r| r.0).to_string()
}

fn help_items(list: &[crate::help::Entry]) -> ModelRc<HelpItem> {
    ModelRc::new(VecModel::from(list.iter().map(|e| HelpItem { text: ss(e.text), desc: ss(e.desc) }).collect::<Vec<_>>()))
}

/// Loads the settings forms from the config; done when the dialog opens, not on every refresh, so typing is never overwritten.
/// The smallest the window can be (the window's own minimum).
pub(crate) const MIN_WINDOW: (u32, u32) = (900, 560);

/// The size the window had last time, when it is a usable one.
pub(crate) fn saved_window_size(s: &bnet_core::config::Settings) -> Option<(u32, u32)> {
    let ok = |v: u32, min: u32| (min..=16_000).contains(&v);
    (ok(s.window_width, MIN_WINDOW.0) && ok(s.window_height, MIN_WINDOW.1)).then_some((s.window_width, s.window_height))
}

/// Which parts of the window show, from the settings.
fn apply_interface(app: &App, w: &MainWindow) {
    let s = &app.cfg.settings;
    w.set_show_shop(s.show_shop);
    w.set_show_news(s.show_news);
    w.set_show_gifts(s.show_gifts);
    w.set_show_friends(s.show_friends);
    w.set_animations(s.animations);
    w.global::<Motion>().set_on(s.animations);
    let fonts = w.global::<Fonts>();
    fonts.set_scale(s.interface_text_percent as f32 / 100.0);
    fonts.set_chat(s.chat_text_percent as f32 / 100.0);
    w.set_ui_font_index(text_size_index(s.interface_text_percent));
    w.set_chat_font_index(text_size_index(s.chat_text_percent));
}

/// The text sizes the settings offer, in percent.
const TEXT_SIZES: [u32; 4] = [90, 100, 115, 130];

fn text_size_index(percent: u32) -> i32 {
    TEXT_SIZES.iter().position(|p| *p == percent).unwrap_or(1) as i32
}

fn load_settings(app: &App, w: &MainWindow, m: &Models) {
    apply_interface(app, w);
    let s = &app.cfg.settings;
    w.set_own_region_index(region_index(&s.region));
    w.set_new_games_prefix(ss(s.prefix.as_ref().map(|p| p.display().to_string()).unwrap_or_default()));
    w.set_after_launch(match s.after_launch {
        AfterLaunch::Keep => 0,
        AfterLaunch::Minimize => 1,
        AfterLaunch::Close => 2,
    });
    w.set_limit_download(s.limit_download);
    w.set_download_limit(s.download_limit_kbps as i32);
    w.set_limit_playing(s.limit_while_playing);
    w.set_playing_limit(s.playing_limit_kbps as i32);
    w.set_auto_update(s.auto_update);
    w.set_downloads_at_once(s.downloads_at_once as i32);
    w.set_pause_while_playing(s.pause_while_playing as i32);
    w.set_notify_messages(s.notify_messages);
    w.set_message_sound(s.message_sound);
    w.set_close_to_tray(s.close_to_tray);
    w.set_start_page(s.start_page as i32);
    w.set_autostart(crate::desktop::autostart_enabled());
    w.set_show_whats_new(s.show_whats_new);
    w.set_check_for_updates(s.check_for_updates);
    w.set_about_version(ss(crate::selfupdate::VERSION));
    w.set_repo_url(ss(crate::selfupdate::REPOSITORY));
    let mut rts = vec![SharedString::from("Newest")];
    rts.extend(app.runtimes.iter().map(|r| SharedString::from(r.name.as_str())));
    m.runtimes.set_vec(rts);
    m.families.set_vec(family_rows(app));
    load_family(app, w);
}

/// Fills the open game's fields.
fn load_family(app: &App, w: &MainWindow) {
    let list = settings_games(app);
    let open = app.gs_open.as_ref().and_then(|f| list.iter().position(|x| x == f));
    w.set_gs_open(open.map_or(-1, |i| i as i32));
    let Some(family) = app.gs_open.as_deref().filter(|_| open.is_some()) else { return };
    let g = app.cfg.settings_of(family);
    w.set_gs_region_index(region_index(&g.region));
    w.set_gs_prefix(ss(g.prefix.as_ref().map(|p| p.display().to_string()).unwrap_or_default()));
    let idx = g.runtime.as_ref().and_then(|r| app.runtimes.iter().position(|x| &x.name == r)).map(|i| i as i32 + 1).unwrap_or(0);
    w.set_gs_runtime_index(idx);
    w.set_gs_launcher_index(if g.launcher == Launcher::Umu { 1 } else { 0 });
    w.set_gs_args(ss(g.args.join(" ")));
    w.set_gs_env(ss(g.env.iter().map(|(k, v)| format!("{k}={v}\n")).collect::<String>()));
    w.set_gs_launcher_login(g.launcher_login);
    w.set_gs_show_login(family == "wow");
    let versions = app.version_entries(family).into_iter().filter_map(|(title, name, _)| {
        let name = name?;
        Some(GsVersion {
            keep: app.cfg.update_mode(&name) == UpdateMode::Keep,
            installed: !app.unavailable(&name) && !matches!(app.states.get(&name).map(|s| &s.check), Some(Check::NotInstalled)),
            name: ss(name),
            title: ss(title),
        })
    });
    w.set_gs_versions(ModelRc::new(VecModel::from(versions.collect::<Vec<_>>())));
    let folders: std::collections::BTreeSet<String> = app.cfg.games.values().filter(|g| bnet_core::catalog::family_id(&g.product) == family).map(|g| g.root.display().to_string()).collect();
    w.set_gs_folders(ModelRc::new(VecModel::from(folders.into_iter().map(ss).collect::<Vec<_>>())));
    w.set_gs_args_help(help_items(crate::help::args(family)));
    w.set_gs_env_help(help_items(crate::help::ENV));
}

/// A language as people know it; one not listed keeps its code.
fn language_name(locale: &str) -> &str {
    match locale {
        "enUS" => "English",
        "enGB" => "English (UK)",
        "deDE" => "German",
        "frFR" => "French",
        "esES" => "Spanish (Spain)",
        "esMX" => "Spanish (Latin America)",
        "itIT" => "Italian",
        "ptBR" => "Portuguese (Brazil)",
        "ptPT" => "Portuguese (Portugal)",
        "plPL" => "Polish",
        "ruRU" => "Russian",
        "trTR" => "Turkish",
        "jaJP" => "Japanese",
        "koKR" => "Korean",
        "thTH" => "Thai",
        "zhCN" => "Chinese (Simplified)",
        "zhTW" => "Chinese (Traditional)",
        other => other,
    }
}

const UPDATE: &str = "Update available";

/// What a game with an update shows: that, or that only a picked language is missing.
fn update_text(s: &bnet_core::update::Status) -> String {
    if s.local_version == s.remote_version {
        return format!("Version {} - download needed", s.local_version);
    }
    UPDATE.to_string()
}

/// The same for a version that `.build.info` leaves out.
fn unlisted_text(app: &App, name: &str) -> String {
    app.newest(name).map_or(UPDATE.to_string(), |v| format!("Version {v}"))
}

/// The version a game has and the one its update brings, behind the text that there is one.
fn update_builds(app: &App, name: &str) -> String {
    // They stay together where the line wraps, unless a tile (48 of it are margins) is too narrow for both: about 165 at normal size.
    let s = &app.cfg.settings;
    let space = if s.tile_width * 100 < s.interface_text_percent * 165 + 4800 { ' ' } else { '\u{a0}' };
    let both = |old: &str, new: &str| format!("{old}\u{a0}\u{2192}{space}{new}");
    match app.states.get(name) {
        Some(GameState { check: Check::Done(s), .. }) => both(&s.local_version, &s.remote_version),
        _ => app.builds(name).filter(|(old, new)| old != new).map(|(old, new)| both(old, new)).unwrap_or_default(),
    }
}

/// Writes the settings forms back to the config.
fn store_settings(app: &mut App, w: &MainWindow) {
    let s = &mut app.cfg.settings;
    s.after_launch = match w.get_after_launch() {
        1 => AfterLaunch::Minimize,
        2 => AfterLaunch::Close,
        _ => AfterLaunch::Keep,
    };
    s.limit_download = w.get_limit_download();
    s.download_limit_kbps = w.get_download_limit().max(16) as u32;
    s.limit_while_playing = w.get_limit_playing();
    s.playing_limit_kbps = w.get_playing_limit().max(16) as u32;
    s.auto_update = w.get_auto_update();
    s.downloads_at_once = w.get_downloads_at_once().clamp(1, 8) as u32;
    s.pause_while_playing = w.get_pause_while_playing() == 1;
    let p = w.get_new_games_prefix();
    s.prefix = Some(p.trim()).filter(|p| !p.is_empty()).map(typed_path);
    s.notify_messages = w.get_notify_messages();
    s.message_sound = w.get_message_sound();
    s.close_to_tray = w.get_close_to_tray();
    s.start_page = match w.get_start_page() {
        1 => StartPage::Installed,
        2 => StartPage::Favorites,
        3 => StartPage::Last,
        _ => StartPage::Mine,
    };
    // The entry itself is the setting: it is what the desktop reads at login.
    if w.get_autostart() != crate::desktop::autostart_enabled() {
        crate::desktop::set_autostart(w.get_autostart());
    }
    s.show_whats_new = w.get_show_whats_new();
    s.check_for_updates = w.get_check_for_updates();
    s.show_shop = w.get_show_shop();
    s.show_news = w.get_show_news();
    s.show_gifts = w.get_show_gifts();
    s.show_friends = w.get_show_friends();
    s.animations = w.get_animations();
    s.interface_text_percent = TEXT_SIZES[w.get_ui_font_index().clamp(0, 3) as usize];
    s.chat_text_percent = TEXT_SIZES[w.get_chat_font_index().clamp(0, 3) as usize];
    if let Some(family) = app.gs_open.clone() {
        let runtimes: Vec<String> = app.runtimes.iter().map(|r| r.name.clone()).collect();
        let mut g = app.cfg.settings_of(&family);
        g.region = region_code(w.get_gs_region_index());
        let p = w.get_gs_prefix().to_string();
        g.prefix = if p.is_empty() { None } else { Some(typed_path(&p)) };
        g.runtime = usize::try_from(w.get_gs_runtime_index() - 1).ok().and_then(|i| runtimes.get(i).cloned());
        g.launcher = if w.get_gs_launcher_index() == 1 { Launcher::Umu } else { Launcher::Proton };
        g.args = w.get_gs_args().split_whitespace().map(String::from).collect();
        g.env = w.get_gs_env().lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect();
        g.launcher_login = if family == "wow" { w.get_gs_launcher_login() } else { g.launcher_login };
        app.cfg.set_settings(&family, g);
    }
    let region = region_code(w.get_own_region_index());
    let moved = !region.eq_ignore_ascii_case(&app.cfg.settings.region);
    app.cfg.settings.region = region;
    app.save();
    app.pump();
    if moved {
        app.region_changed();
    }
}

/// The names of the games to install that hold every one of `words`, without the products in `gone`.
fn games_named(words: &str, gone: &std::collections::BTreeSet<String>) -> Vec<SharedString> {
    let words = words.to_lowercase();
    let mut names: Vec<&str> = bnet_core::catalog::CATALOG.iter().filter(|e| !gone.contains(e.product)).map(|e| e.name).filter(|n| words.split_whitespace().all(|w| n.to_lowercase().contains(w))).collect();
    // Enter takes the first: "Diablo" is not Diablo IV.
    names.sort_by_key(|n| n.to_lowercase() != words.trim());
    names.into_iter().map(ss).collect()
}

/// The game chosen in the add-game dialog.
fn picked_game(win: &MainWindow) -> Option<&'static bnet_core::catalog::Entry> {
    bnet_core::catalog::CATALOG.iter().find(|e| e.name == win.get_inst_game().as_str())
}

/// Opens the install dialog for `name` when it is set up but not installed; false when there is nothing to ask.
fn open_install(app: &Rc<RefCell<App>>, win: &MainWindow, m: &Models, name: &str) -> bool {
    let game = app.borrow().asks_install(name).then(|| app.borrow().cfg.games[name].clone());
    let Some(game) = game else { return false };
    let (product, near) = (game.product.clone(), Some(game.root.clone()));
    open_add(app, win, m, &product, near, Some((name.to_string(), game)));
    true
}

/// A click on the main button of `name`, on its page or on its card.
fn click_main(app: &Rc<RefCell<App>>, win: &MainWindow, m: &Models, name: &str) {
    if open_install(app, win, m, name) {
        return;
    }
    app.borrow_mut().main_action(name);
    sync(&app.borrow(), win, m);
}

/// Opens the add-game dialog on installing `product`, for the set-up game `again` if there is one.
fn open_add(app: &Rc<RefCell<App>>, win: &MainWindow, m: &Models, product: &str, near: Option<std::path::PathBuf>, again: Option<(String, bnet_core::config::Game)>) {
    use bnet_core::catalog::CATALOG;
    // A WoW flavor is installed as WoW; a product the catalog does not know leaves the first game chosen.
    let index = CATALOG.iter().position(|e| e.product == product).unwrap_or(0);
    let product = CATALOG[index].product;
    app.borrow_mut().add_open();
    let region = app.borrow().cfg.settings_of(bnet_core::catalog::family_id(product)).region;
    if let Some(form) = app.borrow_mut().add.as_mut() {
        form.product = product.to_string();
        form.sibling = near.map(|root| (product.to_string(), root));
        form.set_up = again;
    }
    let a = app.borrow();
    let form = a.add.as_ref().expect("just opened");
    set_vec(&m.detected, form.detected.iter().map(|p| SharedString::from(p.display().to_string())).collect());
    set_vec(&m.imports, import_rows(&a));
    win.set_add_name(ss(""));
    win.set_add_root(ss(""));
    win.set_inst_region_index(region_index(&region));
    win.set_add_region_index(region_index(&a.cfg.settings.region));
    win.set_inst_faugus(ss(form.faugus.as_ref().map(|p| p.display().to_string()).unwrap_or_default()));
    refresh_products(win, m, Some(product));
    // Installing is the first choice; the chosen game is looked up right away.
    win.set_inst_game(ss(CATALOG[index].name));
    win.set_add_mode(0);
    list_prefixes(&a, m);
    reset_inst_prefix(&a, win, m);
    reset_add_prefix(&a, win, m);
    win.set_inst_dir(ss(""));
    m.inst_locales.set_vec(vec![]);
    m.inst_packages.set_vec(vec![]);
    drop(a);
    app.borrow_mut().fetch_install_info(product, &region);
    win.set_inst_busy(true);
    win.set_add_open(true);
}

/// Lists the products of the install folder (or the usual WoW ones), keeping the chosen one, or `prefer`, selected.
fn refresh_products(w: &MainWindow, m: &Models, prefer: Option<&str>) {
    let root = typed_path(&w.get_add_root());
    let from_info: Vec<String> = Install::open(&root).map(|i| i.info.rows.iter().map(|r| r.product.clone()).chain(i.unlisted().into_iter().filter(|p| i.info.product(p).is_none())).collect()).unwrap_or_default();
    let ids: Vec<String> = if from_info.is_empty() { PRODUCTS.iter().map(|p| p.to_string()).collect() } else { from_info };
    let chosen = prefer.map(str::to_string).or_else(|| m.product_ids.borrow().get(w.get_add_product_index() as usize).cloned());
    let index = chosen.and_then(|c| ids.iter().position(|p| *p == c)).unwrap_or(0);
    set_vec(&m.products, ids.iter().map(|p| SharedString::from(bnet_core::catalog::product_label(p))).collect());
    *m.product_ids.borrow_mut() = ids;
    w.set_add_product_index(index as i32);
    // Everything that is in the folder (or the folders below it) can be added in one go.
    let found = bnet_core::install::scan_folder(&root);
    let all: Vec<String> = found.iter().flat_map(|f| f.products.iter().map(|p| bnet_core::catalog::product_label(p))).collect();
    w.set_add_found_count(all.len() as i32);
    w.set_add_found(ss(if all.len() > 1 { format!("Found: {}", all.join(", ")) } else { String::new() }));
}

/// The rows of the import list.
fn import_rows(app: &App) -> Vec<ImportRow> {
    let Some(f) = app.add.as_ref() else { return vec![] };
    f.imports.iter().map(|i| ImportRow { title: ss(&i.title), detail: ss(format!("{}  ·  {}", i.source.name(), i.root.display())) }).collect()
}

/// Fills the add-existing form from an install folder: its name, the wine prefix around it and the products in it.
fn fill_existing(app: &App, win: &MainWindow, m: &Models, p: &std::path::Path) {
    win.set_add_root(ss(p.display().to_string()));
    if win.get_add_name().is_empty() {
        win.set_add_name(ss(p.file_name().map(|n| n.to_string_lossy().to_lowercase().replace(' ', "-")).unwrap_or_default()));
    }
    reset_add_prefix(app, win, m);
    refresh_products(win, m, None);
}

/// Lists the Wine prefixes there are: the one for new games, those of the games, Faugus's, and those of removed games.
fn list_prefixes(app: &App, m: &Models) {
    use bnet_core::catalog::{family_id, family_name};
    let mut found: Vec<(std::path::PathBuf, Vec<String>)> = app.cfg.settings.prefix.iter().map(|p| (p.clone(), vec!["for new games".to_string()])).collect();
    let mut note = |p: &std::path::Path, what: &str| match found.iter_mut().find(|(q, _)| q == p) {
        Some((_, notes)) if notes.iter().any(|n| n == what) => {}
        Some((_, notes)) => notes.push(what.into()),
        None => found.push((p.to_path_buf(), vec![what.into()])),
    };
    for n in app.ordered_games() {
        let g = &app.cfg.games[&n];
        if let Some(p) = &g.prefix {
            note(p, family_name(family_id(&g.product)));
        }
    }
    for (family, p) in bnet_core::config::made_prefixes() {
        note(&p, family_name(&family));
    }
    if let Some(p) = app.add.as_ref().and_then(|f| f.faugus.as_ref()) {
        note(p, "Faugus");
    }
    for (family, s) in &app.cfg.game_settings {
        if let Some(p) = s.prefix.as_ref().filter(|p| p.is_dir()) {
            note(p, family_name(family));
        }
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let label = |p: &std::path::Path| p.strip_prefix(&home).map_or(p.display().to_string(), |r| format!("~/{}", r.display()));
    let mut rows = vec![ss("Create a new one")];
    rows.extend(found.iter().map(|(p, notes)| ss(format!("{} ({})", label(p), notes.join(", ")))));
    rows.push(ss("Choose a folder..."));
    set_vec(&m.prefixes, rows);
    *m.prefix_paths.borrow_mut() = std::iter::once(String::new()).chain(found.iter().map(|(p, _)| p.display().to_string())).chain([String::new()]).collect();
}

/// Chooses a Wine prefix for the game to install, or for the install to add; without a path a new one.
fn show_prefix(win: &MainWindow, m: &Models, install: bool, path: Option<&std::path::Path>) {
    let path = path.unwrap_or(std::path::Path::new(""));
    let paths = m.prefix_paths.borrow();
    let index = paths.iter().position(|p| std::path::Path::new(p) == path).unwrap_or(paths.len() - 1) as i32;
    let text = ss(path.display().to_string());
    if install {
        win.set_inst_prefix_index(index);
        win.set_inst_prefix(text);
    } else {
        win.set_add_prefix_index(index);
        win.set_add_prefix(text);
    }
}

/// Goes back to the Wine prefix the chosen game starts with.
fn reset_inst_prefix(app: &App, win: &MainWindow, m: &Models) {
    let product = picked_game(win).map_or("", |e| e.product);
    win.set_inst_prefix_fixed(app.cfg.version_prefix(product).is_some());
    let set_up = app.add.as_ref().and_then(|f| f.again()).and_then(|(_, g)| g.prefix.clone());
    show_prefix(win, m, true, set_up.or_else(|| app.cfg.default_prefix(product)).as_deref());
}

/// The Wine prefix the install to add starts with, and whether it has to keep it. With several games, none decides for the others.
fn start_prefix(app: &App, win: &MainWindow) -> (Option<std::path::PathBuf>, bool) {
    use bnet_core::catalog::family_id;
    let root = typed_path(&win.get_add_root());
    let products: Vec<String> = bnet_core::install::scan_folder(&root).into_iter().flat_map(|f| f.products).collect();
    let game = products.first().filter(|f| products.iter().all(|p| family_id(p) == family_id(f))).map_or("", |p| p.as_str());
    (app.cfg.start_prefix(game, &root), app.cfg.version_prefix(game).is_some())
}

/// Goes back to the Wine prefix the install to add starts with.
fn reset_add_prefix(app: &App, win: &MainWindow, m: &Models) {
    let start = start_prefix(app, win);
    show_prefix(win, m, false, start.0.as_deref());
    win.set_add_prefix_fixed(start.1);
    *m.prefix_start.borrow_mut() = start;
}

fn resize_direction(dir: i32) -> winit::window::ResizeDirection {
    use winit::window::ResizeDirection as D;
    match dir {
        0 => D::North,
        1 => D::South,
        2 => D::East,
        3 => D::West,
        4 => D::SouthEast,
        5 => D::SouthWest,
        6 => D::NorthEast,
        _ => D::NorthWest,
    }
}

/// The compositor takes over the pointer when a move or resize starts, so the button release never reaches the window and
/// Slint would keep the press (and ignore later clicks). Deliver the release ourselves.
fn release_pointer<C: ComponentHandle + 'static>(win: &C, x: f32, y: f32) {
    let weak = win.as_weak();
    slint::Timer::single_shot(Duration::from_millis(1), move || {
        if let Some(w) = weak.upgrade() {
            w.window().dispatch_event(slint::platform::WindowEvent::PointerReleased { position: slint::LogicalPosition::new(x, y), button: slint::platform::PointerEventButton::Left });
        }
    });
}

/// Hides a window. On Wayland that empties Slint's text cache, and a text that changes later would keep its old width and be cut
/// off. A new scale makes every text measure itself again.
pub(crate) fn hide_window(w: &slint::Window) {
    // Nothing else says that the mouse is gone: what it was on would still count as hovered when the window is back.
    w.dispatch_event(slint::platform::WindowEvent::PointerExited);
    let _ = w.hide();
    let scale = w.scale_factor();
    for scale_factor in [scale * 2.0, scale] {
        w.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor });
    }
}

/// Builds the models, connects every callback, and starts the refresh timer. Keep the returned timer alive.
pub(crate) fn wire(w: &MainWindow, app: &Rc<RefCell<App>>) -> slint::Timer {
    let m = Rc::new(Models {
        games: Rc::new(VecModel::default()),
        favorites: Rc::new(VecModel::default()),
        library: Rc::new(VecModel::default()),
        news_featured: Rc::new(VecModel::default()),
        news_more: Rc::new(VecModel::default()),
        panels: Rc::new(VecModel::default()),
        panel_licenses: Rc::new(VecModel::default()),
        view_versions: Rc::new(VecModel::default()),
        versions: Rc::new(VecModel::default()),
        versions_dev: Rc::new(VecModel::default()),
        licenses: Rc::new(VecModel::default()),
        runtimes: Rc::new(VecModel::default()),
        families: Rc::new(VecModel::default()),
        detected: Rc::new(VecModel::default()),
        prefixes: Rc::new(VecModel::default()),
        prefix_paths: RefCell::new(Vec::new()),
        prefix_start: Default::default(),
        imports: Rc::new(VecModel::default()),
        products: Rc::new(VecModel::default()),
        product_ids: RefCell::new(Vec::new()),
        friends: Rc::new(VecModel::default()),
        chats: Rc::new(VecModel::default()),
        pop: RefCell::new(None),
        pop_icon: std::cell::Cell::new(false),
        pop_msgs: Rc::new(VecModel::default()),
        choices: Rc::new(VecModel::default()),
        changes: Rc::new(VecModel::default()),
        groups: Rc::new(VecModel::default()),
        chat: Rc::new(VecModel::default()),
        inst_games: Rc::new(VecModel::default()),
        inst_locales: Rc::new(VecModel::default()),
        inst_packages: Rc::new(VecModel::default()),
        mod_languages: Rc::new(VecModel::default()),
        mod_packages: Rc::new(VecModel::default()),
        dl_rows: Rc::new(VecModel::default()),
    });
    w.set_regions(ModelRc::new(VecModel::from(bnet_core::catalog::REGIONS.iter().map(|r| ss(r.1)).collect::<Vec<_>>())));
    // Before anything can store them: the "What's new" window has a setting too.
    load_settings(&app.borrow(), w, &m);
    w.set_gs_families(ModelRc::from(m.families.clone()));
    w.set_avatar_choices(ModelRc::from(m.choices.clone()));
    w.set_changes(ModelRc::from(m.changes.clone()));
    w.set_avatar_groups(ModelRc::from(m.groups.clone()));
    {
        let soc = w.global::<Social>();
        soc.set_rows(ModelRc::from(m.friends.clone()));
        soc.set_chat_msgs(ModelRc::from(m.chat.clone()));
    }
    w.set_games(ModelRc::from(m.games.clone()));
    w.set_favorites(ModelRc::from(m.favorites.clone()));
    w.set_library(ModelRc::from(m.library.clone()));
    w.set_news_featured(ModelRc::from(m.news_featured.clone()));
    w.set_news_more(ModelRc::from(m.news_more.clone()));
    {
        let st = &app.borrow().cfg.settings;
        w.set_tile_w_val(st.tile_width.clamp(240, 440) as f32);
        w.set_tile_h_val(if st.tile_height == 0 { 640.0 } else { st.tile_height.clamp(420, 1000) as f32 });
        w.set_tile_fit(st.tile_height == 0);
    }
    w.set_panels(ModelRc::from(m.panels.clone()));
    w.set_panel_licenses(ModelRc::from(m.panel_licenses.clone()));
    w.set_view_versions(ModelRc::from(m.view_versions.clone()));
    w.on_open_news(|url| {
        // Only the news site's own pages are opened from here.
        if url.starts_with("https://news.blizzard.com/") {
            bnet_core::launch::open_with_desktop(url.as_str());
        }
    });
    w.set_versions(ModelRc::from(m.versions.clone()));
    w.set_versions_dev(ModelRc::from(m.versions_dev.clone()));
    w.set_licenses(ModelRc::from(m.licenses.clone()));
    w.set_gs_runtimes(ModelRc::from(m.runtimes.clone()));
    w.set_add_detected(ModelRc::from(m.detected.clone()));
    w.set_add_prefixes(ModelRc::from(m.prefixes.clone()));
    w.set_import_rows(ModelRc::from(m.imports.clone()));
    w.set_add_products(ModelRc::from(m.products.clone()));
    w.set_inst_games(ModelRc::from(m.inst_games.clone()));
    w.set_inst_locales(ModelRc::from(m.inst_locales.clone()));
    w.set_inst_packages(ModelRc::from(m.inst_packages.clone()));
    w.set_mod_languages(ModelRc::from(m.mod_languages.clone()));
    w.set_mod_packages(ModelRc::from(m.mod_packages.clone()));
    w.set_dl_rows(ModelRc::from(m.dl_rows.clone()));

    // Runs `$body` with the app and window, then refreshes the view.
    macro_rules! on {
        ($setter:ident, |$a:ident, $win:ident $(, $arg:ident)*| $body:block) => {{
            let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
            w.$setter(move |$($arg),*| {
                let Some($win) = weak.upgrade() else { return };
                {
                    #[allow(unused_mut)]
                    let mut $a = app.borrow_mut();
                    $body
                }
                sync(&app.borrow(), &$win, &m);
            });
        }};
    }

    on!(on_select_game, |a, win, name| {
        a.reopened = None;
        // A name that is no game leaves the page for the library.
        let before = a.page_product();
        a.selected = a.cfg.games.contains_key(name.as_str()).then(|| name.to_string());
        a.virtual_version = None;
        let after = a.page_product();
        a.follow_version(before, after);
    });
    on!(on_pick_version, |a, win, title| {
        a.reopened = None;
        let Some(name) = a.selected.clone().filter(|n| a.cfg.games.contains_key(n)) else { return };
        let family = bnet_core::catalog::family_id(&a.cfg.games[&name].product).to_string();
        let before = a.page_product();
        if let Some((_, game, product)) = a.version_entries(&family).into_iter().find(|(t, _, _)| t == title.as_str()) {
            match game {
                Some(n) => {
                    a.selected = Some(n);
                    a.virtual_version = None;
                }
                None => a.virtual_version = Some((name, product)),
            }
        }
        let after = a.page_product();
        a.follow_version(before, after);
    });
    on!(on_set_lib_filter, |a, win, f| {
        a.lib_filter = f;
    });
    on!(on_lib_search_changed, |a, win, text| {
        a.lib_search = text.to_string();
    });
    on!(on_toggle_favorite, |a, win, name| {
        a.toggle_favorite(&name);
    });
    on!(on_move_favorite, |a, win, name, to| {
        a.move_favorite(&name, to.max(0) as usize);
    });
    on!(on_move_in_library, |a, win, product, target| {
        a.move_in_library(&product, &target);
    });
    on!(on_dl_start_now, |a, win, name| {
        let kind = a.resume_kind(&name);
        a.start_now(&name, kind);
    });
    on!(on_dl_enqueue, |a, win, name| {
        let kind = a.resume_kind(&name);
        a.enqueue(&name, kind);
    });
    on!(on_dl_pause, |a, win, name| {
        a.pause(&name);
    });
    on!(on_dl_pause_all, |a, win| {
        a.pause_all();
    });
    on!(on_dl_start_all, |a, win| {
        a.start_all();
    });
    on!(on_dl_move, |a, win, name, to| {
        a.move_in_queue(&name, to.max(0) as usize);
    });
    on!(on_open_upgrade, |a, win, product| {
        // The shop page of the expansion, in the launcher's own Shop tab.
        let Some(up) = a.upgrades.get(product.as_str()) else { return };
        let region = a.cfg.settings.region.to_lowercase();
        let url = format!("https://{}.shop.battle.net/en-us/product/{}", if region == "cn" { "us" } else { region.as_str() }, up.slug);
        a.shop_go(&url);
        win.set_nav_page(1);
    });
    on!(on_view_option, |a, win, opt| {
        let page = a.page_product().unwrap_or_default();
        match opt.as_str() {
            "news" => a.cfg.settings.page_news = !a.cfg.settings.page_news,
            "featured" => a.cfg.settings.page_featured = !a.cfg.settings.page_featured,
            "art" => a.cfg.settings.page_art = !a.cfg.settings.page_art,
            "grid" => {
                a.cfg.settings.page_grid = !a.cfg.settings.page_grid;
                // Tiles as tall as the window make no grid: start at a size that shows several rows.
                if a.cfg.settings.page_grid && a.cfg.settings.tile_height == 0 {
                    a.cfg.settings.tile_height = 300;
                    win.set_tile_h_val(300.0);
                    win.set_tile_fit(false);
                }
            }
            "versionbox" => a.cfg.settings.page_version_box = !a.cfg.settings.page_version_box,
            "accountbox" => a.cfg.settings.page_account_box = !a.cfg.settings.page_account_box,
            o => {
                if let Some(p) = o.strip_prefix("side:") {
                    let list = &mut a.cfg.settings.side_by_side;
                    match list.iter().position(|x| x == p) {
                        Some(i) => {
                            list.remove(i);
                            // The page's own version alone is no arrangement.
                            if list.iter().all(|x| *x == page) {
                                list.clear();
                            }
                        }
                        None if list.is_empty() => *list = vec![page, p.to_string()],
                        None => list.push(p.to_string()),
                    }
                } else if let Some((p, down)) = o.strip_prefix("up:").map(|p| (p, false)).or_else(|| o.strip_prefix("down:").map(|p| (p, true))) {
                    // Moving one writes down the whole order, the page's version included.
                    let mut shown = a.shown_versions(&page);
                    if let Some(i) = shown.iter().position(|x| x == p) {
                        let j = if down { i + 1 } else { i.wrapping_sub(1) };
                        if j < shown.len() {
                            shown.swap(i, j);
                            a.cfg.settings.side_by_side = shown;
                        }
                    }
                }
            }
        }
        a.save();
    });
    on!(on_tile_changed, |a, win, width, height, fit| {
        // The sliders move on their own while dragged; what is kept is where they were let go, in steps of ten.
        let step = |v: f32| ((v / 10.0).round() * 10.0).max(0.0) as u32;
        a.cfg.settings.tile_width = step(width);
        a.cfg.settings.tile_height = if fit { 0 } else { step(height) };
        a.save();
    });
    on!(on_panel_select, |a, win, product, name| {
        a.reopened = None;
        let before = a.page_product();
        if name.is_empty() {
            if let Some(n) = a.selected.clone() {
                a.virtual_version = Some((n, product.to_string()));
            }
        } else {
            a.selected = Some(name.to_string());
            a.virtual_version = None;
        }
        let after = a.page_product();
        a.follow_version(before, after);
    });
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_panel_action(move |_product, name| {
            let Some(win) = weak.upgrade() else { return };
            let n = name.to_string();
            if open_install(&app, &win, &m, &n) {
                return;
            }
            {
                let mut a = app.borrow_mut();
                // Close it, or what the page's button does; nothing while it closes
                if a.copy(&n).is_some() { a.close_clicked(&n) } else { a.main_action(&n) }
            }
            sync(&app.borrow(), &win, &m);
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_primary_clicked(move || {
            let Some(win) = weak.upgrade() else { return };
            let Some(n) = app.borrow().selected.clone() else { return };
            click_main(&app, &win, &m, &n);
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_quick_start(move |n| {
            let Some(win) = weak.upgrade() else { return };
            click_main(&app, &win, &m, &n);
        });
    }
    on!(on_quick_stop, |a, win, n, account| {
        a.stop_game(&n, Some(account.to_string()).filter(|a| !a.is_empty()));
    });
    on!(on_scan_repair, |a, win| {
        if let Some(n) = a.selected.clone() {
            a.start_now(&n, bnet_core::config::DownloadKind::Repair);
        }
    });
    on!(on_check_updates, |a, win| {
        if let Some(n) = a.selected.clone() {
            a.check(&n);
        }
    });
    {
        let (m, weak) = (m.clone(), w.as_weak());
        w.on_show_changelog(move || {
            if let Some(win) = weak.upgrade() {
                show_changes(&win, &m, &crate::changelog::all(), "Changelog", false);
            }
        });
    }
    on!(on_check_app_update, |a, win| {
        a.check_app_update(true);
    });
    on!(on_update_popup_closed, |a, win| {
        a.update_popup = false;
        a.dismiss_update();
    });
    on!(on_install_app_update, |a, win| {
        a.install_app_update();
    });
    on!(on_about_opened, |a, win| {
        a.want_contributors();
    });
    on!(on_open_release, |a, win| {
        if let crate::controller::AppUpdate::Available(r) = &a.app_update {
            bnet_core::launch::open_with_desktop(&r.page);
        }
    });
    on!(on_open_link, |_a, win, url| {
        // Only the project's own pages: the address comes from the window.
        if url.starts_with(crate::selfupdate::REPOSITORY) {
            bnet_core::launch::open_with_desktop(url.as_str());
        }
    });
    w.on_show_logs(|| bnet_core::launch::open_with_desktop(bnet_core::login::logs_dir()));
    on!(on_report_issue, |a, win| {
        let (url, full, path) = a.issue_report();
        copy_to_clipboard(&full);
        bnet_core::login::open_browser(&url);
        win.set_report_status(ss(format!("The issue page is open. The log, with names and folders replaced, is on your clipboard and saved as {}", path.display())));
    });
    w.on_gs_open_folder(|f| bnet_core::launch::open_with_desktop(f.as_str()));
    on!(on_show_files, |a, win| {
        if let Some(g) = a.selected.as_ref().and_then(|n| a.cfg.games.get(n)) {
            bnet_core::launch::open_with_desktop(&g.root);
        }
    });
    on!(on_close_game, |a, win| {
        if let Some(n) = a.selected.clone() {
            a.close_clicked(&n);
        }
    });
    on!(on_close_outside, |a, win, name| {
        a.close_outside(&name);
    });
    on!(on_cancel_update, |a, win| {
        if let Some(n) = a.selected.clone() {
            a.cancel(&n);
        }
    });
    on!(on_dl_cancel, |a, win, name| {
        a.cancel(&name);
    });
    on!(on_pick_license, |a, win, v| {
        if let Some(n) = a.selected.clone() {
            // The list shows "WoW3 (EU)"; the account itself is "WoW3".
            let product = a.page_product().unwrap_or_default();
            a.set_account(&n, &product, v.rsplit_once(" (").map_or(v.as_str(), |(name, _)| name));
        }
    });
    on!(on_panel_pick_license, |a, win, product, v| {
        if let Some(n) = a.selected.clone() {
            a.set_account(&n, &product, v.rsplit_once(" (").map_or(v.as_str(), |(name, _)| name));
        }
    });
    on!(on_dismiss_error, |a, win| {
        a.error = None;
    });

    // Settings
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_open_settings(move |tab| {
            let Some(win) = weak.upgrade() else { return };
            if tab == 2 {
                let mut a = app.borrow_mut();
                a.gs_open = a.selected.as_ref().and_then(|n| a.cfg.games.get(n)).map(|g| bnet_core::catalog::family_id(&g.product).to_string());
            }
            app.borrow_mut().settings = Some(match tab {
                1 => Tab::Downloads,
                2 => Tab::GameSettings,
                3 => Tab::Interface,
                4 => Tab::About,
                _ => Tab::General,
            });
            load_settings(&app.borrow(), &win, &m);
            win.set_settings_tab(tab);
            win.set_settings_open(true);
            sync(&app.borrow(), &win, &m);
        });
    }
    {
        let weak = w.as_weak();
        let app = app.clone();
        w.on_close_settings(move || {
            if let Some(win) = weak.upgrade() {
                win.set_settings_open(false);
                app.borrow_mut().settings = None;
            }
        });
    }
    {
        let (app, weak) = (app.clone(), w.as_weak());
        w.on_settings_changed(move || {
            if let Some(win) = weak.upgrade() {
                store_settings(&mut app.borrow_mut(), &win);
            }
        });
    }
    on!(on_modify_install, |a, win, name| {
        // The menu of the game's page names none.
        if let Some(n) = Some(name.to_string()).filter(|n| !n.is_empty()).or_else(|| a.selected.clone()) {
            a.open_modify(&n);
        }
    });
    on!(on_mod_language_toggled, |a, win, locale| {
        if let Some(f) = &mut a.modify {
            f.toggle_language(&locale);
        }
    });
    on!(on_mod_package_toggled, |a, win, id| {
        if let Some(f) = &mut a.modify {
            f.toggle_package(&id);
        }
    });
    on!(on_mod_first_picked, |a, win, speech, i| {
        if let Some(f) = &mut a.modify {
            f.pick_language(speech, i.max(0) as usize);
        }
    });
    on!(on_mod_confirm, |a, win| {
        a.modify_confirm();
    });
    on!(on_mod_close, |a, win| {
        a.modify = None;
    });
    {
        let app = app.clone();
        w.on_gs_update_mode(move |name, keep| {
            let mut a = app.borrow_mut();
            let name = name.to_string();
            let Some(g) = a.cfg.games.get_mut(&name) else { return };
            g.update_mode = Some(if keep { UpdateMode::Keep } else { UpdateMode::OnDemand });
            a.save();
            let waiting = matches!(a.states.get(&name).map(|s| &s.check), Some(Check::Done(c)) if !c.up_to_date);
            // One queued or running keeps its place, and a repair stays one.
            let taken = a.cfg.queue.contains(&name) || a.states.get(&name).is_some_and(|s| s.updating.is_some());
            if keep && waiting && !taken && !a.unavailable(&name) {
                a.enqueue(&name, DownloadKind::Update);
            }
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_gs_toggle(move |i| {
            let Some(win) = weak.upgrade() else { return };
            {
                let mut a = app.borrow_mut();
                let list = settings_games(&a);
                let family = list.get(i as usize).cloned();
                a.gs_open = if a.gs_open == family { None } else { family };
            }
            load_family(&app.borrow(), &win);
            sync(&app.borrow(), &win, &m);
        });
    }
    {
        let (app, weak) = (app.clone(), w.as_weak());
        w.on_gs_use_help(move |kind, i| {
            let Some(win) = weak.upgrade() else { return };
            let Some(family) = app.borrow().gs_open.clone() else { return };
            let i = i.max(0) as usize;
            if kind == 0 {
                let Some(e) = crate::help::args(&family).get(i) else { return };
                let mut args = win.get_gs_args().to_string();
                if !args.split_whitespace().any(|a| a == e.text) {
                    if !args.is_empty() {
                        args.push(' ');
                    }
                    args.push_str(e.text);
                    win.set_gs_args(ss(args));
                }
            } else {
                let Some(e) = crate::help::ENV.get(i) else { return };
                let key = e.text.split('=').next().unwrap_or_default();
                let mut env = win.get_gs_env().to_string();
                // Setting a variable again replaces its line.
                let kept: Vec<&str> = env.lines().filter(|l| l.split('=').next().map(str::trim) != Some(key)).collect();
                env = kept.join("\n");
                if !env.is_empty() {
                    env.push('\n');
                }
                env.push_str(e.text);
                env.push('\n');
                win.set_gs_env(ss(env));
            }
            store_settings(&mut app.borrow_mut(), &win);
        });
    }
    on!(on_remove_game, |a, win| {
        if let Some(n) = a.selected.clone().filter(|n| !a.ask_cancel(n, true)) {
            a.remove_game(&n);
            win.set_settings_open(false);
        }
    });
    on!(on_clean_up, |a, win| {
        if let Some(n) = a.selected.clone() {
            a.ask_clean(&n);
        }
    });
    on!(on_delete_game, |a, win| {
        if let Some(n) = a.selected.clone() {
            a.ask_delete(&n);
        }
    });
    on!(on_delete_answer, |a, win, keep, prefix| {
        a.delete_game(keep, prefix);
    });
    on!(on_delete_dismiss, |a, win| {
        a.delete_ask = None;
    });
    on!(on_cancel_answer, |a, win, delete, prefix| {
        a.cancel_install(delete, prefix);
        if a.cancel_ask.is_some() {
            win.set_cancel_changed(true);
        }
    });
    on!(on_unused_answer, |a, win, delete| {
        a.unused_answer(delete);
    });
    on!(on_cancel_dismiss, |a, win| {
        a.cancel_ask = None;
    });
    on!(on_start_login, |a, win| {
        // No game is needed: without one it is the account's login.
        let n = a.selected.clone().or_else(|| a.cfg.games.keys().next().cloned()).unwrap_or_default();
        win.set_settings_open(false);
        win.set_login_paste(ss(""));
        a.open_login(&n);
    });
    on!(on_logout, |a, win| {
        let n = a.selected.clone().unwrap_or_default();
        a.logout(&n);
    });

    // Add-game dialog
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_add_game_open(move || {
            let Some(win) = weak.upgrade() else { return };
            open_add(&app, &win, &m, "wow", None, None);
        });
    }
    {
        // Install a version that is not set up yet, next to the ones that are.
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_install_version(move || {
            let Some(win) = weak.upgrade() else { return };
            let near = {
                let a = app.borrow();
                a.selected.as_ref().and_then(|n| a.cfg.games.get(n)).zip(a.page_product()).map(|(g, p)| (p, g.root.clone()))
            };
            let Some((product, near)) = near else { return };
            open_add(&app, &win, &m, &product, Some(near), None);
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_panel_install(move |product| {
            let Some(win) = weak.upgrade() else { return };
            let near = {
                let a = app.borrow();
                a.selected.as_ref().and_then(|n| a.cfg.games.get(n)).map(|g| g.root.clone())
            };
            open_add(&app, &win, &m, &product, near, None);
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_install_product(move |product| {
            let Some(win) = weak.upgrade() else { return };
            open_add(&app, &win, &m, &product, None, None);
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_inst_use_faugus(move || {
            let Some(win) = weak.upgrade() else { return };
            let a = app.borrow();
            let Some(f) = a.add.as_ref() else { return };
            show_prefix(&win, &m, true, f.faugus.as_deref());
            win.set_inst_dir(ss(default_install_dir(f, &win)));
            show_install_size(&a, f, &win, &m);
        });
    }
    {
        // The dialog blocks until it is answered, so it runs on a thread and the answer comes back to this one.
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_browse(move |kind| {
            let Some(win) = weak.upgrade() else { return };
            let (title, current) = match kind {
                0 => ("Install folder", win.get_inst_dir()),
                1 => ("Existing install folder", win.get_add_root()),
                2 => ("Wine prefix", win.get_add_prefix()),
                5 => ("Wine prefix", win.get_inst_prefix()),
                4 => ("Wine prefix for new games", win.get_new_games_prefix()),
                _ => ("Wine prefix", win.get_gs_prefix()),
            };
            let (tx, rx) = tokio::sync::oneshot::channel();
            let current = current.to_string();
            std::thread::spawn(move || {
                let _ = tx.send(crate::folder::pick(title, &current));
            });
            let (app, weak, m) = (app.clone(), weak.clone(), m.clone());
            let _ = slint::spawn_local(async move {
                let (Ok(Some(dir)), Some(win)) = (rx.await, weak.upgrade()) else { return };
                let text = ss(dir.display().to_string());
                match kind {
                    0 => {
                        win.set_inst_dir(text);
                        win.invoke_inst_changed();
                    }
                    1 => fill_existing(&app.borrow(), &win, &m, &dir),
                    2 | 5 => show_prefix(&win, &m, kind == 5, Some(&dir)),
                    4 => {
                        win.set_new_games_prefix(text);
                        win.invoke_settings_changed();
                    }
                    _ => {
                        win.set_gs_prefix(text);
                        win.invoke_settings_changed();
                    }
                }
            });
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_add_pick_detected(move |i| {
            let Some(win) = weak.upgrade() else { return };
            let a = app.borrow();
            let Some(p) = a.add.as_ref().and_then(|f| f.detected.get(i as usize)) else { return };
            fill_existing(&a, &win, &m, p);
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_add_root_edited(move || {
            if let Some(win) = weak.upgrade() {
                // What was chosen stays while the folder is typed, unless that leads to another prefix.
                if start_prefix(&app.borrow(), &win) != *m.prefix_start.borrow() {
                    reset_add_prefix(&app.borrow(), &win, &m);
                }
                refresh_products(&win, &m, None);
            }
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_add_confirm(move || {
            let Some(win) = weak.upgrade() else { return };
            let form = AddForm {
                name: win.get_add_name().to_string(),
                root: win.get_add_root().to_string(),
                product: m.product_ids.borrow().get(win.get_add_product_index() as usize).cloned().unwrap_or_default(),
                region: region_code(win.get_add_region_index()),
                prefix: win.get_add_prefix().to_string(),
                ..Default::default()
            };
            let ok = app.borrow_mut().add_confirm(form);
            if ok {
                app.borrow_mut().add = None;
                win.set_add_open(false);
            }
            sync(&app.borrow(), &win, &m);
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_add_all(move || {
            let Some(win) = weak.upgrade() else { return };
            let form = AddForm { root: win.get_add_root().to_string(), region: region_code(win.get_add_region_index()), prefix: win.get_add_prefix().to_string(), ..Default::default() };
            let ok = app.borrow_mut().add_all(&form);
            if ok {
                app.borrow_mut().add = None;
                win.set_add_open(false);
            }
            sync(&app.borrow(), &win, &m);
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_import_pick(move |i| {
            let Some(win) = weak.upgrade() else { return };
            app.borrow_mut().import_one(i.max(0) as usize);
            set_vec(&m.imports, import_rows(&app.borrow()));
            // The game brought its prefix along, which another version of it shares.
            list_prefixes(&app.borrow(), &m);
            reset_inst_prefix(&app.borrow(), &win, &m);
            reset_add_prefix(&app.borrow(), &win, &m);
            // Nothing left to import: the dialog has done its job.
            if m.imports.row_count() == 0 {
                app.borrow_mut().add = None;
                win.set_add_open(false);
            }
            sync(&app.borrow(), &win, &m);
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_import_all(move || {
            let Some(win) = weak.upgrade() else { return };
            app.borrow_mut().import_all();
            app.borrow_mut().add = None;
            set_vec(&m.imports, vec![]);
            win.set_add_open(false);
            sync(&app.borrow(), &win, &m);
        });
    }
    on!(on_add_cancel, |a, win| {
        a.add = None;
        win.set_add_open(false);
    });
    {
        let (app, games) = (app.clone(), m.inst_games.clone());
        w.on_inst_game_search(move |words| games.set_vec(games_named(&words, &app.borrow().cfg.settings.unavailable)));
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_inst_game_picked(move || {
            let Some(win) = weak.upgrade() else { return };
            let Some(e) = picked_game(&win) else { return };
            // All versions of a game share one.
            let region = app.borrow().cfg.settings_of(bnet_core::catalog::family_id(e.product)).region;
            win.set_inst_region_index(region_index(&region));
            app.borrow_mut().fetch_install_info(e.product, &region);
            win.set_inst_busy(true);
            reset_inst_prefix(&app.borrow(), &win, &m);
            win.invoke_inst_changed();
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_add_prefix_picked(move |install| {
            let Some(win) = weak.upgrade() else { return };
            let index = if install { win.get_inst_prefix_index() } else { win.get_add_prefix_index() };
            let path = ss(m.prefix_paths.borrow().get(index as usize).cloned().unwrap_or_default());
            if !install {
                return win.set_add_prefix(path);
            }
            // The folder follows into Faugus's prefix and out of it, unless another one was chosen.
            let a = app.borrow();
            let usual = || a.add.as_ref().map(|f| ss(default_install_dir(f, &win)));
            let follows = usual() == Some(win.get_inst_dir());
            win.set_inst_prefix(path);
            if let (true, Some(dir)) = (follows, usual()) {
                win.set_inst_dir(dir);
                drop(a);
                win.invoke_inst_changed();
            }
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_inst_changed(move || {
            let a = app.borrow();
            if let (Some(win), Some(f)) = (weak.upgrade(), &a.add) {
                show_install_size(&a, f, &win, &m);
            }
        });
    }
    {
        let (weak, m) = (w.as_weak(), m.clone());
        w.on_inst_package_toggled(move |i| {
            if let Some(mut row) = m.inst_packages.row_data(i as usize) {
                row.checked = !row.checked;
                m.inst_packages.set_row_data(i as usize, row);
            }
            if let Some(win) = weak.upgrade() {
                win.invoke_inst_changed();
            }
        });
    }
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        w.on_inst_confirm(move || {
            let Some(win) = weak.upgrade() else { return };
            let Some(e) = picked_game(&win) else { return };
            let Some((locale, speech, skip)) = app.borrow().add.as_ref().map(|f| install_choice(f, &win, &m)) else { return };
            let req = InstallRequest { product: e.product.to_string(), locale, speech, root: win.get_inst_dir().to_string(), region: region_code(win.get_inst_region_index()), prefix: win.get_inst_prefix().to_string(), skip };
            let ok = app.borrow_mut().install_confirm(req);
            if ok {
                app.borrow_mut().add = None;
                win.set_add_open(false);
            }
            sync(&app.borrow(), &win, &m);
        });
    }

    on!(on_avatar_group_picked, |a, win, i| {
        if let Some(p) = a.picker.as_mut() {
            p.1 = i.max(0) as usize;
        }
    });
    on!(on_avatar_closed, |a, win| {
        a.picker = None;
    });
    on!(on_avatar_picked, |a, win, id| {
        a.pick_avatar(id.max(0) as u32);
    });

    // Login dialog
    on!(on_login_use_browser, |a, win| {
        a.login_use_browser();
    });
    {
        let (app, weak) = (app.clone(), w.as_weak());
        w.on_login_open_browser(move || {
            if let (Some(win), Some(f)) = (weak.upgrade(), app.borrow().login.as_ref()) {
                let _ = &win;
                login::open_browser(&f.url);
            }
        });
    }
    on!(on_login_save, |a, win| {
        a.login_save(win.get_login_paste().to_string());
    });
    on!(on_login_pasted, |a, win| {
        let text = win.get_login_paste().to_string();
        if text.contains("ST=") && a.login.as_ref().is_some_and(|f| !f.busy) {
            a.login_save(text);
        }
    });
    on!(on_login_cancel, |a, win| {
        win.set_login_paste(ss(""));
        a.login = None;
    });

    // Friends and chat
    {
        let soc = w.global::<Social>();
        // Runs `$body` with the app, then refreshes the panel.
        macro_rules! chat {
            ($setter:ident, |$a:ident $(, $arg:ident)*| $body:block) => {{
                let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
                soc.$setter(move |$($arg),*| {
                    let Some(win) = weak.upgrade() else { return };
                    {
                        #[allow(unused_mut)]
                        let mut $a = app.borrow_mut();
                        $body
                    }
                    sync_chat(&app.borrow(), &win, &m);
                });
            }};
        }
        chat!(on_login, |a| {
            let n = a.selected.clone().or_else(|| a.cfg.games.keys().next().cloned()).unwrap_or_default();
            a.open_login(&n);
        });
        chat!(on_reconnect, |a| {
            a.start_social();
        });
        chat!(on_filter_changed, |a, t| {
            a.chat_filter = t.to_string();
            a.chat.dirty = true;
        });
        chat!(on_pick, |a, id| {
            if let Ok(id) = id.parse::<u64>() {
                for c in a.chat.open_chat(id) {
                    a.chat_send(c);
                }
            }
        });
        chat!(on_back, |a| {
            a.chat.close_chat();
        });
        chat!(on_send, |a, text| {
            if let Some(peer) = a.chat.open {
                a.chat_send(Command::Send { to: peer, text: text.trim().to_string() });
            }
        });
        let typing = Rc::new(std::cell::Cell::new(false));
        chat!(on_typing, |a, on| {
            // Tell the friend once when typing starts and once when it stops, not on every key.
            if let (true, Some(peer)) = (typing.replace(on) != on, a.chat.open) {
                a.chat_send(Command::Typing { peer, typing: on });
            }
        });
        chat!(on_accept, |a, id| {
            if let Ok(id) = id.parse() {
                a.chat_send(Command::Accept { id, level: 1 });
            }
        });
        chat!(on_decline, |a, id| {
            if let Ok(id) = id.parse() {
                a.chat_send(Command::Decline { id });
            }
        });
        chat!(on_withdraw, |a, id| {
            if let Ok(id) = id.parse() {
                a.chat_send(Command::Revoke { id });
            }
        });
        chat!(on_toggle_group, |a, key| {
            let key: &'static str = ["new", "requests", "favorites", "friends"].into_iter().find(|k| *k == key.as_str()).unwrap_or("friends");
            if !a.chat.collapsed.remove(key) {
                a.chat.collapsed.insert(key);
            }
            a.chat.dirty = true;
        });
        chat!(on_copy_tag, |a| {
            if let Some(me) = a.chat.me.clone() {
                copy_to_clipboard(&me);
            }
        });
        {
            let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
            soc.on_account_action(move |action| {
                let Some(win) = weak.upgrade() else { return };
                let region = app.borrow().cfg.settings.region.to_lowercase();
                let shop = |path: &str| format!("https://{}.shop.battle.net{path}", if region == "cn" { "us" } else { &region });
                match action.as_str() {
                    "settings" => login::open_browser("https://account.battle.net/"),
                    "redeem" => login::open_browser("https://account.battle.net/redeem"),
                    "wishlist" => {
                        app.borrow_mut().shop_go(&shop("/en-us/wishlist"));
                        win.set_nav_page(1);
                    }
                    "logout" => {
                        let name = app.borrow().selected.clone().unwrap_or_default();
                        app.borrow_mut().logout(&name);
                    }
                    _ => {}
                }
                sync(&app.borrow(), &win, &m);
            });
        }
        {
            // The picker is a dialog of the main window, so it needs the whole window synced now; waiting for the next change would leave it closed.
            let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
            soc.on_change_avatar(move || {
                let Some(win) = weak.upgrade() else { return };
                app.borrow_mut().open_picker();
                sync(&app.borrow(), &win, &m);
                sync_chat(&app.borrow(), &win, &m);
            });
        }
        {
            let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
            soc.on_toggle_chats(move || show_popout(&app, &weak, &m));
        }
        {
            let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
            soc.on_popout_chat(move || {
                {
                    let mut a = app.borrow_mut();
                    if let Some(peer) = a.chat.open.take() {
                        for c in a.chat.open_popout(peer) {
                            a.chat_send(c);
                        }
                    }
                }
                show_popout(&app, &weak, &m);
            });
        }
        chat!(on_friend_action, |a, id, action| {
            if let Ok(id) = id.parse::<u64>() {
                a.friend_action(id, &action);
            }
        });
        {
            // What was chosen in a friend's menu (drawn by the window itself) goes the same way as before.
            let weak = w.as_weak();
            w.global::<Menu>().on_picked(move |kind, arg, action| {
                if let (true, Some(win)) = (matches!(kind.as_str(), "friend" | "confirm" | "note"), weak.upgrade()) {
                    win.global::<Social>().invoke_friend_action(arg, action);
                }
            });
        }
        chat!(on_add_friend, |a, tag| {
            let tag = tag.trim();
            match tag.split_once('#') {
                Some((n, d)) if !n.is_empty() && !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()) => a.chat_send(Command::AddFriend { battletag: tag.to_string() }),
                _ => a.error = Some("Enter a BattleTag like Name#1234.".into()),
            }
        });
        chat!(on_set_status, |a, i| {
            let st = match i {
                0 => Status::Offline,
                2 => Status::Away,
                3 => Status::Busy,
                _ => Status::Online,
            };
            a.chat.status = st;
            a.chat_send(Command::SetStatus(st));
        });
    }

    // Window chrome of the frameless window.
    {
        let weak = w.as_weak();
        w.on_drag_window(move |x, y| {
            if let Some(win) = weak.upgrade() {
                win.window().with_winit_window(|ww| {
                    let _ = ww.drag_window();
                });
                release_pointer(&win, x, y);
            }
        });
    }
    {
        let weak = w.as_weak();
        w.on_resize_window(move |dir, x, y| {
            let d = resize_direction(dir);
            if let Some(win) = weak.upgrade() {
                win.window().with_winit_window(|ww| {
                    let _ = ww.drag_resize_window(d);
                });
                release_pointer(&win, x, y);
            }
        });
    }
    {
        let news = w.global::<News>();
        let (a, wk, mm) = (app.clone(), w.as_weak(), m.clone());
        news.on_shop_home(move || {
            let mut ap = a.borrow_mut();
            let home = ap.shop_home();
            ap.shop_go(&home);
            drop(ap);
            if let Some(win) = wk.upgrade() {
                sync(&a.borrow(), &win, &mm);
            }
        });
        let a = app.clone();
        news.on_news_home(move || {
            let mut ap = a.borrow_mut();
            let home = ap.news_home();
            ap.news_go(&home);
        });
        let a = app.clone();
        news.on_open_shop(move || a.borrow().open_shop());
        let a = app.clone();
        news.on_open_news(move || login::open_browser(&a.borrow().news_home()));
    }
    {
        let (app, weak) = (app.clone(), w.as_weak());
        w.on_close_window(move || {
            let (to_tray, win) = {
                let a = app.borrow();
                (a.cfg.settings.close_to_tray && a.tray.is_some(), weak.upgrade())
            };
            match win {
                Some(win) if to_tray => hide_window(win.window()),
                _ => {
                    let _ = slint::quit_event_loop();
                }
            }
        });
        let weak = w.as_weak();
        w.window().on_close_requested(move || {
            if let Some(win) = weak.upgrade() {
                win.invoke_close_window();
            }
            slint::CloseRequestResponse::KeepWindowShown
        });
    }

    // The web view: what the pane asks for goes to the helper process.
    {
        let web = w.global::<Web>();
        let (a, wk) = (app.clone(), w.as_weak());
        web.on_resized(move |pw, ph| {
            let scale = wk.upgrade().map_or(1.0, |w| w.window().scale_factor());
            a.borrow_mut().web_resized(pw, ph, scale);
        });
        let a = app.clone();
        web.on_geometry(move |x, y, w, h| {
            let mut a = a.borrow_mut();
            a.web_geom = Some((x, y, w, h));
            a.embed_place();
        });
        let a = app.clone();
        let last_move = std::cell::Cell::new(std::time::Instant::now());
        web.on_mouse(move |kind, x, y, button, state| {
            let a = a.borrow();
            match kind {
                // A mouse reports far more positions than a page can use.
                0 if last_move.get().elapsed() < Duration::from_millis(8) => {}
                0 => {
                    last_move.set(std::time::Instant::now());
                    a.web_command(format!("move {x} {y} {state}"));
                }
                1 => {
                    a.web_command("focus 1".into());
                    a.web_command(format!("down {x} {y} {button} {state}"));
                }
                2 => a.web_command(format!("up {x} {y} {button} {}", state | (256 << (button - 1)))),
                _ => {}
            }
        });
        let a = app.clone();
        // Slint reports pixels (60 to a wheel step) with positive values for "content moves down"; the helper sorts out which are wheel steps.
        web.on_scroll(move |x, y, dx, dy, state| app_web(&a, format!("scroll {x} {y} {dx} {dy} {state}")));
        let a = app.clone();
        web.on_key(move |down, text, state| {
            if let Some(k) = crate::web::keyval(&text) {
                app_web(&a, format!("{} {k} {state}", if down { "keydown" } else { "keyup" }));
            }
        });
        let a = app.clone();
        web.on_back(move || app_web(&a, "back".into()));
        let a = app.clone();
        web.on_forward(move || app_web(&a, "forward".into()));
        let a = app.clone();
        web.on_reload(move || app_web(&a, "reload".into()));
        let a = app.clone();
        web.on_external(move || {
            if let Some(u) = a.borrow().current_web_url() {
                login::open_browser(&u);
            }
        });
    }

    // Background results arrive as messages; refresh when any did, and while a download runs (speed/ETA).
    // The first start after an update: what changed.
    let previous = app.borrow_mut().whats_new.take();
    if let Some(previous) = previous {
        let sections = crate::changelog::since(crate::changelog::all(), &previous, crate::selfupdate::VERSION);
        show_changes(w, &m, &sections, "What's new", true);
    }
    let timer = slint::Timer::default();
    {
        let (app, weak, m) = (app.clone(), w.as_weak(), m.clone());
        // What the window's size was at the last look, and for how many looks it has stayed that.
        let mut seen = (0u32, 0u32, false);
        let mut steady = 0u32;
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
            let Some(win) = weak.upgrade() else { return };
            // The size is kept once it has stopped changing (a drag on the edge is many sizes), not on every step.
            if win.window().is_visible() && !win.window().is_minimized() {
                let size = win.window().size();
                let scale = win.window().scale_factor();
                let now = ((size.width as f32 / scale).round() as u32, (size.height as f32 / scale).round() as u32, win.window().is_maximized());
                if now != seen {
                    (seen, steady) = (now, 0);
                } else if steady < 10 {
                    steady += 1;
                    if steady == 10 {
                        app.borrow_mut().remember_window(now);
                    }
                }
            }
            let changed = {
                let mut a = app.borrow_mut();
                let changed = a.drain();
                a.request_icons();
                a.request_account_status();
                a.request_avatars();
                let want = match win.get_nav_page() {
                    1 => Some(crate::controller::WebCtx::Shop),
                    2 => Some(crate::controller::WebCtx::News),
                    3 => Some(crate::controller::WebCtx::Gifts),
                    _ => None,
                };
                a.web_wanted(want);
                a.embed_tick(want.is_some() && !win.get_overlay_open());
                let changed = a.poll_tray() || changed;
                a.remember_game();
                // Not for the page a launcher in the tray reopened: it would start Wine at login.
                if let Some(n) = a.selected.clone().filter(|_| a.live && win.window().is_visible()) {
                    if a.lookup_due() {
                        a.start_lookup(&n);
                    }
                    a.refresh_account(&n);
                }
                changed || a.states.values().any(|s| s.updating.is_some())
            };
            if changed {
                sync(&app.borrow(), &win, &m);
            }
            // A failed save of the settings or a refused start from the tray redraws nothing itself.
            sync_error(&app.borrow(), &win);
            give_popout_icon(&app.borrow(), &m);
            let chat_dirty = std::mem::take(&mut app.borrow_mut().chat.dirty);
            if chat_dirty {
                sync_chat(&app.borrow(), &win, &m);
            }
        });
    }
    app.borrow_mut().open_start_page();
    sync(&app.borrow(), w, &m);
    sync_chat(&app.borrow(), w, &m);
    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_time_reads_whatever_unit_the_service_counts_in() {
        use bnet_core::social::AccountStatus;
        let now = 1_700_000_000;
        let ends = |t: u64| AccountStatus { play_time_expires: Some(t), ..Default::default() };
        let in_ten_days = now + 10 * 86_400 + 60;
        assert_eq!(gametime_text(&ends(in_ten_days), now), "Game time: 10 days left");
        assert_eq!(gametime_text(&ends(in_ten_days * 1000), now), "Game time: 10 days left");
        assert_eq!(gametime_text(&ends(in_ten_days * 1_000_000), now), "Game time: 10 days left");
        assert_eq!(gametime_text(&ends(now - 5), now), "Game time ended");
        assert_eq!(gametime_text(&AccountStatus { unlimited_time: true, ..Default::default() }, now), "Game time: unlimited");
        assert_eq!(gametime_text(&AccountStatus { play_time_expires: Some(in_ten_days), subscription: true, recurring: true, ..Default::default() }, now), "Subscription renews in 10 days");
        assert_eq!(gametime_text(&AccountStatus::default(), now), "");
    }

    #[test]
    fn the_game_list_follows_the_words_searched() {
        let games_named = |words| super::games_named(words, &Default::default());
        assert_eq!(games_named("").len(), bnet_core::catalog::CATALOG.len());
        assert_eq!(super::games_named("", &["wow_beta".to_string()].into()).len(), bnet_core::catalog::CATALOG.len() - 1, "an ended one is not offered");
        assert_eq!(games_named(" over"), ["Overwatch"]);
        assert_eq!(games_named("anniversary WORLD"), ["World of Warcraft Classic Anniversary"]);
        assert!(games_named("nope").is_empty());
        // Enter takes the first, so every game's own name must lead to it.
        for e in bnet_core::catalog::CATALOG {
            assert_eq!(games_named(e.name)[0], e.name);
        }
    }

    struct NoScreen(Rc<slint::platform::software_renderer::MinimalSoftwareWindow>);

    impl slint::platform::Platform for NoScreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn a_setting_stored_before_the_settings_were_opened_keeps_the_others() {
        let dir = std::env::temp_dir().join(format!("bnet-settings-{}", std::process::id()));
        // No other test here reads these, and the real config and logins stay out of it.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &dir);
            std::env::set_var("XDG_STATE_HOME", &dir);
            std::env::set_var("HOME", &dir);
        }
        std::fs::create_dir_all(dir.join("bnet-client")).unwrap();
        std::fs::write(bnet_core::config::config_path(), "[settings]\nregion = \"kr\"\nlimit_download = true\ndownload_limit_kbps = 5000\nstart_page = \"favorites\"\n").unwrap();
        slint::platform::set_platform(Box::new(NoScreen(slint::platform::software_renderer::MinimalSoftwareWindow::new(Default::default())))).unwrap();
        let w = MainWindow::new().unwrap();
        let app = Rc::new(RefCell::new(App::new(w.as_weak(), false)));
        let _timer = wire(&w, &app);
        assert_eq!(app.borrow().lib_filter, 2, "it starts on the favorites");

        // The checkbox of the "What's new" window.
        w.set_show_whats_new(false);
        w.invoke_settings_changed();
        let s = app.borrow().cfg.settings.clone();
        assert_eq!((s.region.as_str(), s.limit_download, s.download_limit_kbps, s.show_whats_new, s.start_page), ("kr", true, 5000, false, StartPage::Favorites));
        app.borrow_mut().lib_filter = 0;

        // A click on the version line of another version's tile opens that version, as one on its artwork does.
        {
            use slint::platform::WindowEvent as E;
            for (n, product) in [("wow", "wow"), ("era", "wow_classic_era")] {
                app.borrow_mut().cfg.games.insert(n.into(), bnet_core::config::Game { product: product.into(), root: dir.join("wow"), ..crate::controller::account_game("eu".into()) });
                let old = bnet_core::update::Status { local_version: "1".into(), remote_version: "2".into(), up_to_date: false };
                app.borrow_mut().states.entry(n.into()).or_default().check = Check::Done(old);
            }
            app.borrow_mut().cfg.settings.side_by_side = vec!["wow".into(), "wow_classic_era".into()];
            w.window().set_size(slint::PhysicalSize::new(1280, 900));
            w.invoke_select_game("wow".into());
            let (position, button) = (slint::LogicalPosition::new(w.get_tile_w_val() + 40. + 60., 868.), slint::platform::PointerEventButton::Left);
            for e in [E::PointerMoved { position }, E::PointerPressed { position, button }, E::PointerReleased { position, button }] {
                w.window().dispatch_event(e);
            }
            let mut a = app.borrow_mut();
            assert_eq!(a.selected.take().as_deref(), Some("era"));
            a.cfg.settings.side_by_side.clear();
            a.cfg.games.retain(|n, _| n != "wow" && n != "era");
            a.states.retain(|n, _| n != "wow" && n != "era");
        }

        // An error from the friends' panel shows at once, not with the next change elsewhere.
        w.global::<Social>().invoke_add_friend("test".into());
        assert_eq!(w.get_error_text(), "Enter a BattleTag like Name#1234.");

        // Another region does not reopen the shop where the old one left it.
        app.borrow_mut().shop_go("https://kr.shop.battle.net/ko-kr/family/diablo-iv");
        w.set_own_region_index(1);
        w.invoke_settings_changed();
        assert_eq!(app.borrow().cfg.settings.region, "eu");
        assert_eq!(app.borrow().shop_url, None);

        // The free space of the install folder is not waited for, and shown once it is known.
        app.borrow_mut().add = Some(Default::default());
        let free = |dir: &std::path::Path| {
            let a = app.borrow();
            let f = a.add.as_ref().unwrap();
            f.sizes_applied.replace(true).then(|| a.free_space(f, dir))
        };
        app.borrow().add.as_ref().unwrap().sizes_applied.set(true);
        assert_eq!(free(&dir), Some(None));
        assert_eq!(free(std::path::Path::new("/")), Some(None), "typed on while the first is looked up");
        for _ in 0..200 {
            app.borrow_mut().drain();
            if free(std::path::Path::new("/")).is_some_and(|f| f.is_some()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(free(std::path::Path::new("/")).unwrap().is_some());
        app.borrow_mut().add = None;

        // The launcher starts on what the settings say: a tab, or the game open last while it is still there.
        {
            let mut a = app.borrow_mut();
            a.cfg.games.insert("wow".into(), bnet_core::config::Game { product: "wow".into(), root: dir.join("wow"), ..crate::controller::account_game("eu".into()) });
            (a.selected, a.virtual_version) = (Some("wow".into()), Some(("wow".into(), "wow_classic".into())));
            a.remember_game();
            let saved = || bnet_core::config::Config::load(&bnet_core::config::config_path()).unwrap().settings;
            assert_eq!(saved().last_game, None, "nothing to write for a start on My Games");
            (a.cfg.settings.start_page, a.cfg.settings.last_game) = (StartPage::Last, None);
            a.remember_game();
            // Back in the library, the game stays the last one.
            a.selected = None;
            a.remember_game();
            a.cfg.settings = saved();
            let start = |a: &mut App, page| {
                a.cfg.settings.start_page = page;
                (a.lib_filter, a.selected, a.virtual_version) = (3, None, None);
                a.open_start_page();
                (a.lib_filter, a.page_product())
            };
            for (page, shows) in [(StartPage::Mine, (0, None)), (StartPage::Installed, (1, None)), (StartPage::Favorites, (2, None)), (StartPage::Last, (0, Some("wow_classic".into())))] {
                assert_eq!(start(&mut a, page), shows, "{page:?}");
            }
            a.cfg.settings.last_version = Some("gone".into());
            assert_eq!(start(&mut a, StartPage::Last), (0, Some("wow".into())), "the version is gone");
            // The lookup of its accounts leaves the chat's own sign-in alone, but does not wait for a region that never answers.
            use crate::chat::Link;
            let off = |retrying| Link::Offline { reason: "".into(), retrying };
            a.selected = None;
            a.remember_game();
            for (i, (link, region, waits)) in [(Link::Connecting, "us", true), (Link::Verifying, "us", true), (off(true), "eu", true), (off(true), "us", true), (off(true), "tw", false), (off(false), "eu", false), (Link::Online, "eu", false)].into_iter().enumerate() {
                (a.chat.link, a.cfg.settings.region) = (link, region.into());
                assert_eq!(a.lookup_waits(), waits, "case {i}");
            }
            // For a page the launcher opened by itself, no sign-in window opens.
            assert_eq!(start(&mut a, StartPage::Last), (0, Some("wow".into())));
            let record = login::logs_dir().with_file_name("login-wow.json");
            std::fs::write(&record, r#"{"saved_at":0,"account_id":"1","region":"EU"}"#).unwrap();
            (a.chat.link, a.cfg.settings.region) = (Link::Online, "eu".into());
            assert!(!a.lookup_due());
            a.selected = None;
            a.remember_game();
            a.selected = Some("wow".into());
            a.remember_game();
            assert!(a.lookup_due(), "the player opened it");
            a.social_busy = true;
            assert!(!a.lookup_due(), "the chat is getting its login");
            a.social_busy = false;
            std::fs::remove_file(&record).unwrap();
            (a.chat.link, a.cfg.settings.region) = (Link::Off, "kr".into());
            a.cfg.games.remove("wow");
            assert_eq!(start(&mut a, StartPage::Last), (0, None), "the game is gone");
            (a.cfg.settings.last_game, a.cfg.settings.last_version, a.cfg.settings.start_page) = (None, None, StartPage::Mine);
            a.save();
        }

        // The button that says "Updating" pauses, but not with the second click of a double click that started it.
        {
            let mut a = app.borrow_mut();
            a.cfg.games.insert("ow".into(), bnet_core::config::Game { product: "pro".into(), root: dir.join("ow"), ..crate::controller::account_game("eu".into()) });
            let st = a.states.entry("ow".into()).or_default();
            (st.updating, st.switched) = (Some(Default::default()), Some(std::time::Instant::now()));
            st.check = Check::Done(bnet_core::update::Status { local_version: "1".into(), remote_version: "2".into(), up_to_date: false });
            a.enqueue("ow", DownloadKind::Update);
            a.selected = Some("ow".into());
        }
        let button = || (w.get_primary_label().to_string(), w.get_primary_hover().to_string(), w.get_primary_enabled());
        w.invoke_primary_clicked();
        assert_eq!(button(), ("Updating".into(), "Pause".into(), true));
        assert!(!app.borrow().cfg.downloads["ow"].held);
        app.borrow_mut().states.get_mut("ow").unwrap().switched = None;
        w.invoke_panel_action("pro".into(), "ow".into());
        for _ in 0..2 {
            assert!(app.borrow().cfg.downloads["ow"].held && app.borrow().cfg.queue.is_empty());
            assert_eq!(button(), ("Updating".into(), "Pause".into(), false), "it is still stopping");
            w.invoke_primary_clicked();
        }
        // Nor does the second click on "Pause" go on with it, once it has stopped.
        app.borrow().sender()(crate::controller::Msg::UpdateDone("ow".into(), Err("cancelled".into())));
        app.borrow_mut().drain();
        w.invoke_primary_clicked();
        assert_eq!(button(), ("Update".into(), "".into(), true));
        assert!(app.borrow().cfg.queue.is_empty() && app.borrow().states["ow"].copies.is_empty());
        // A game that something else starts can be closed and started until it has ended.
        {
            let root = dir.join(format!("Found Root_{}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(".build.info"), "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|IM Size!DEC:4|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Armadillo!STRING:0|Last Activated!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0\neu|1|aa|bb||0|tpr/wow|h|s|tags||t|1.0||wow\n").unwrap();
            std::fs::write(root.join("Game.exe"), "").unwrap();
            let program = format!("exec -a 'Z:{}\\Game.exe' sleep 60", root.to_string_lossy().replace('/', "\\"));
            let mut other = std::process::Command::new("bash").args(["-c", &program]).spawn().unwrap();
            let game = bnet_core::config::Game { product: "pro".into(), root, exe: Some("Game.exe".into()), ..crate::controller::account_game("eu".into()) };
            app.borrow_mut().cfg.games.insert("found".into(), game.clone());
            let label = |running: bool| {
                let end = std::time::Instant::now() + std::time::Duration::from_secs(15);
                while app.borrow().states.get("found").is_some_and(|s| !s.copies.is_empty()) != running && std::time::Instant::now() < end {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    app.borrow_mut().drain();
                }
                panel_row(&app.borrow(), "found", "", Some("found"), "pro").0.label.to_string()
            };
            let outside = || panel_row(&app.borrow(), "found", "", Some("found"), "pro").0.outside_label.to_string();
            assert_eq!((label(true), outside()), ("Play".into(), "Close Game".into()));
            // The button has only just come up.
            w.invoke_close_outside("found".into());
            assert_eq!(outside(), "Close Game");
            std::thread::sleep(std::time::Duration::from_millis(1100));
            assert!(bnet_core::launch::start_turn(&game).try_lock().is_err(), "it may not have signed in yet");
            // Taken out and added again it is still the same running game, with the one that watches it.
            app.borrow_mut().states.get_mut("found").unwrap().lookup_tried = true;
            app.borrow_mut().remove_game("found");
            app.borrow_mut().cfg.games.insert("found".into(), game.clone());
            let twice = game;
            assert!(!app.borrow().states["found"].copies.is_empty() && !app.borrow().states["found"].lookup_tried, "its account may be another one now");
            w.invoke_close_outside("found".into());
            assert_eq!((label(true), outside()), ("Play".into(), "Closing...".into()));
            other.wait().unwrap();
            assert_eq!((label(false), outside()), ("Play".into(), "".into()));
            app.borrow_mut().remove_game("found");

            // With a second game account it can be started once more.
            use std::os::unix::fs::PermissionsExt;
            let proton = dir.join("proton-fake");
            std::fs::create_dir_all(&proton).unwrap();
            std::fs::write(proton.join("proton"), "#!/bin/bash\n[[ $2 != *Game.exe && -e $0.fails ]] && exit 1\n[[ -e $0.online ]] && exec 3<>/dev/tcp/127.0.0.1/1119\n[[ $2 == *Game.exe ]] && exec -a \"$2\" sleep 60\necho \"${@:3}\" >> \"$0.calls\"\no=${BNET_CLIENT_OUT#Z:}; echo ok > \"${o//\\\\//}\"\n").unwrap();
            std::fs::set_permissions(proton.join("proton"), std::fs::Permissions::from_mode(0o755)).unwrap();
            let game = bnet_core::config::Game { prefix: Some(dir.join("prefix-two")), runtime: Some(proton.display().to_string()), launcher: bnet_core::config::Launcher::Proton, ..twice };
            let record = login::logs_dir().with_file_name("login-two.json");
            std::fs::write(&record, r#"{"saved_at":0,"account_id":"1","region":"EU","licenses":[{"id":1,"name":"WoW1"},{"id":2,"name":"WoW2"},{"id":3,"name":"TooLongToBeSetAsOne"}]}"#).unwrap();
            app.borrow_mut().cfg.games.insert("two".into(), game.clone());
            app.borrow_mut().states.entry("two".into()).or_default().check = Check::Done(bnet_core::update::Status { local_version: "1".into(), remote_version: "1".into(), up_to_date: true });
            let row = || panel_row(&app.borrow(), "two", "", Some("two"), "pro").0;
            let label = || row().label.to_string();
            let games = std::collections::BTreeMap::from([("two".to_string(), game)]);
            let accounts = || bnet_core::launch::running(&games).into_iter().map(|(_, a)| a.unwrap_or_default()).collect::<Vec<_>>();
            let soon = |what: &str, ok: &dyn Fn() -> bool| {
                let end = std::time::Instant::now() + std::time::Duration::from_secs(15);
                while !ok() {
                    assert!(std::time::Instant::now() < end, "{what}: {:?}, {}", accounts(), label());
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    app.borrow_mut().drain();
                }
            };
            let pick = |account: &str| {
                app.borrow_mut().set_account("two", "pro", account);
                soon("picked", &|| row().license_enabled && row().license.starts_with(account));
            };
            let close = |account: &str| app.borrow_mut().stop_game("two", Some(account.into()));
            pick("WoW1");
            // The second click of a double click is none on "Close Game".
            w.invoke_select_game("two".into());
            w.invoke_primary_clicked();
            w.invoke_close_game();
            w.invoke_panel_action("pro".into(), "two".into());
            assert_eq!(label(), "Close Game");
            soon("the first", &|| accounts() == ["WoW1"] && label() == "Close Game");
            assert!(row().license_enabled);
            w.invoke_select_game("two".into());
            assert!(w.get_license_enabled() && w.get_show_close_game());
            w.invoke_select_game("ow".into());
            pick("WoW2");
            assert_eq!(label(), "Play");
            // It waits for the first to sign in, and closing it calls it off.
            app.borrow_mut().play("two");
            app.borrow_mut().play("two");
            assert_eq!(app.borrow().states["two"].copies.len(), 2);
            assert_eq!(label(), "Close Game");
            soon("it says why", &|| label() == "Cancel Start" && row().version_text == WAITS);
            w.invoke_select_game("two".into());
            assert_eq!(w.get_version_text(), WAITS);
            w.invoke_select_game("ow".into());
            close("WoW2");
            assert_eq!(label(), "Closing...");
            soon("called off", &|| label() == "Play");
            assert_eq!(accounts(), ["WoW1"]);
            // Whatever is picked while it waits, it starts with its own account once the first has ended.
            app.borrow_mut().play("two");
            pick("WoW1");
            assert_eq!(label(), "Close Game");
            std::thread::sleep(std::time::Duration::from_secs(1));
            assert_eq!(accounts(), ["WoW1"], "the second waits");
            close("WoW1");
            soon("the second", &|| accounts() == ["WoW2"] && label() == "Play");
            let set = std::fs::read_to_string(proton.join("proton.calls")).unwrap();
            assert!(set.lines().last().is_some_and(|l| l.starts_with("set Pro REGION ") && l.ends_with(" GAME_ACCOUNT WoW2")), "{set}");
            assert_eq!(app.borrow().copy_to_close("two").unwrap().account.as_deref(), Some("WoW2"), "the card closes the one that runs");
            // A launcher started now knows which account it is.
            let watched = std::mem::take(&mut app.borrow_mut().states.get_mut("two").unwrap().copies);
            soon("found again", &|| app.borrow().states["two"].copies.iter().any(|c| c.account.as_deref() == Some("WoW2")));
            assert_eq!((label(), watched.len()), ("Play".into(), 1));
            pick("WoW2");
            assert_eq!(label(), "Close Game");
            close("WoW2");
            soon("closed", &|| label() == "Play" && accounts().is_empty());
            // One the launcher started without knowing the account plays with the one shown, until another one is picked.
            let unknown = crate::controller::GameCopy { started_as: Some(bnet_core::launch::NO_ACCOUNT.into()), ..Default::default() };
            app.borrow_mut().states.get_mut("two").unwrap().copies = vec![unknown];
            assert_eq!(label(), "Close Game");
            pick("WoW1");
            assert_eq!(label(), "Play");
            pick("WoW2");
            assert_eq!(label(), "Close Game");
            // One that something else started is never the one the page is about, whatever is picked.
            app.borrow_mut().states.get_mut("two").unwrap().copies = vec![Default::default()];
            assert_eq!((label(), row().outside_label.as_str()), ("Play".into(), "Close Game"));
            pick("WoW1");
            pick("WoW2");
            assert_eq!((label(), row().outside_label.as_str()), ("Play".into(), "Close Game"));
            assert!(app.borrow().outside("two").unwrap().account.is_none());
            // What is left from the copies above comes in before the next ones.
            std::thread::sleep(std::time::Duration::from_secs(1));
            app.borrow_mut().drain();
            let marked = crate::controller::GameCopy { started_as: Some("WoW2".into()), account: Some("WoW2".into()), stopping: true, ..Default::default() };
            app.borrow_mut().states.get_mut("two").unwrap().copies = vec![Default::default(), marked];
            assert_eq!((label(), row().outside_label.as_str()), ("Closing...".into(), ""));
            // A start that waits for it can be called off, or it closed.
            app.borrow_mut().states.get_mut("two").unwrap().copies[1].stopping = false;
            app.borrow().sender()(crate::controller::Msg::Waits("two".into(), Some("WoW2".into())));
            app.borrow_mut().drain();
            assert_eq!((label(), row().outside_label.as_str()), ("Cancel Start".into(), "Close Game"));
            w.invoke_close_outside("two".into());
            assert!(!app.borrow().outside("two").unwrap().stopping, "the second click of a double click on Play");
            app.borrow_mut().states.get_mut("two").unwrap().copies.clear();

            // When its account cannot be set, a second one is not started: it would play with that of the first.
            let bind = |_| std::net::TcpListener::bind("127.0.0.1:1119").inspect_err(|_| std::thread::sleep(std::time::Duration::from_millis(200))).ok();
            let _server = (0..100).find_map(bind).unwrap();
            std::fs::write(proton.join("proton.online"), "").unwrap();
            app.borrow_mut().play("two");
            soon("one again", &|| accounts() == ["WoW2"] && label() == "Close Game");
            let refused = |name: &str| {
                app.borrow_mut().play(name);
                soon("refused", &|| app.borrow().error.as_deref().is_some_and(|e| e.contains("account could not be set")) && app.borrow().states[name].copies.iter().all(|c| !c.waiting));
                assert_eq!(accounts(), ["WoW2"]);
                app.borrow_mut().error = None;
            };
            pick("TooLongToBeSetAsOne");
            refused("two");
            std::fs::write(proton.join("proton.fails"), "").unwrap();
            pick("WoW1");
            refused("two");
            assert_eq!(label(), "Play");
            // Nor is another version: it would play where the running one does.
            let other = bnet_core::config::Game { root: dir.join("no-such-version"), ..app.borrow().cfg.games["two"].clone() };
            app.borrow_mut().cfg.games.insert("other-two".into(), other);
            app.borrow_mut().save();
            refused("other-two");
            app.borrow_mut().remove_game("other-two");
            close("WoW2");
            soon("closed again", &|| app.borrow().states["two"].copies.is_empty());
            // Without a game account the launcher starts it beside one that something else started, and knows its own later.
            std::fs::remove_file(record.with_file_name("license-choices.json")).unwrap();
            std::fs::remove_file(proton.join("proton.fails")).unwrap();
            app.borrow_mut().states.get_mut("two").unwrap().account = None;
            let mut other = std::process::Command::new("bash").args(["-c", &program]).spawn().unwrap();
            let here = |_: &i32| {
                std::thread::sleep(std::time::Duration::from_millis(50));
                accounts() == [""]
            };
            (0..300).find(here).unwrap();
            app.borrow_mut().play("two");
            soon("without an account", &|| accounts() == ["", bnet_core::launch::NO_ACCOUNT]);
            app.borrow_mut().states.get_mut("two").unwrap().copies.clear();
            soon("both found", &|| app.borrow().states["two"].copies.len() == 2);
            assert_eq!((label(), row().outside_label.as_str()), ("Close Game".into(), ""));
            assert!(app.borrow().copy("two").unwrap().account.is_none());
            std::thread::sleep(std::time::Duration::from_secs(1));
            close(bnet_core::launch::NO_ACCOUNT);
            soon("the other is left", &|| label() == "Play" && row().outside_label == "Close Game");
            // That button, too, has only just come up, though the game was found before.
            w.invoke_close_outside("two".into());
            assert_eq!(row().outside_label, "Close Game");
            other.kill().unwrap();
            other.wait().unwrap();
            soon("closed for good", &|| app.borrow().states["two"].copies.is_empty());
            // A test version asks for its account in the game: the launcher starts it without knowing one.
            let ptr = bnet_core::config::Game { product: "wowt".into(), region: "eu".into(), launch_key: None, ..app.borrow().cfg.games["two"].clone() };
            std::fs::create_dir_all(dir.join("prefix-two")).unwrap();
            app.borrow_mut().cfg.games.insert("ptr".into(), ptr);
            app.borrow_mut().play("ptr");
            assert!(app.borrow().copy("ptr").is_some_and(|c| c.started_as.as_deref() == Some(bnet_core::launch::NO_ACCOUNT) && c.account.is_none()));
            soon("the test version", &|| accounts() == [bnet_core::launch::NO_ACCOUNT]);
            assert!(std::fs::read_to_string(proton.join("proton.calls")).unwrap().ends_with("ask WoW XX\n"));
            app.borrow_mut().stop_game("ptr", Some(bnet_core::launch::NO_ACCOUNT.into()));
            soon("the test version closed", &|| ["ptr", "two"].iter().all(|n| app.borrow().states[*n].copies.is_empty()));
            app.borrow_mut().remove_game("ptr");
            app.borrow_mut().remove_game("two");
            std::fs::remove_file(&record).unwrap();

            // A login token is good for one sign-in: it goes to the one that waits longest.
            app.borrow_mut().token_wait = ["a", "b"].map(|n| (n.to_string(), 7, std::time::Instant::now(), crate::controller::Wanted::Lookup)).into();
            let token = bnet_core::social::Event::GameToken { title: 7, token: Err("none".into()) };
            let run = app.borrow().social_run;
            app.borrow().tx.lock().unwrap().send(crate::controller::Msg::Social(run, token)).unwrap();
            app.borrow_mut().drain();
            assert_eq!(app.borrow_mut().token_wait.drain(..).map(|t| t.0).collect::<Vec<_>>(), ["b"]);
        }
        // Stopping a deletion ends it for good, so there the button is grey and does nothing.
        for (kind, label) in [(DownloadKind::Clean, "Freeing"), (DownloadKind::Delete { keep: true, prefix: false, last: true }, "Deleting")] {
            {
                let mut a = app.borrow_mut();
                a.cfg.downloads.get_mut("ow").unwrap().kind = kind;
                let st = a.states.get_mut("ow").unwrap();
                (st.updating, st.switched) = (Some(Default::default()), None);
            }
            w.invoke_primary_clicked();
            assert_eq!((w.get_primary_label().as_str(), w.get_primary_enabled()), (label, false));
            assert!(!app.borrow().states["ow"].cancelling);
        }
        app.borrow_mut().remove_game("ow");
        app.borrow_mut().states.clear();

        // A game added without a prefix gets a new one, whatever the others use and one of its kind had before.
        {
            let mut a = app.borrow_mut();
            let game = |product: &str, prefix: std::path::PathBuf| bnet_core::config::Game { product: product.into(), prefix: Some(prefix), ..crate::controller::account_game("eu".into()) };
            for (name, product) in [("ow", "pro"), ("w3", "w3")] {
                a.cfg.games.insert(name.into(), game(product, "/shared".into()));
            }
            a.cfg.apply_settings();
            a.cfg.game_settings.get_mut("w3").unwrap().env = [("CACHE", "/shared"), ("SUB", "/shared/x"), ("OTHER", "/shared2")].map(|(k, v)| (k.to_string(), v.to_string())).into();
            a.cfg.games.remove("w3");
            let new = a.cfg.new_prefix("w3");
            assert!(new.ends_with("prefixes/w3"), "{new:?}");
            a.cfg.follow_prefix("w3", &new);
            a.cfg.games.insert("w3".into(), game("w3", new.clone()));
            a.cfg.apply_settings();
            assert_eq!((a.cfg.games["w3"].prefix.as_ref(), a.cfg.games["ow"].prefix.as_deref()), (Some(&new), Some(std::path::Path::new("/shared"))));
            assert_eq!(a.cfg.new_prefix("w3"), new, "another version of it");
            let env = &a.cfg.games["w3"].env;
            assert_eq!((std::path::Path::new(&env["CACHE"]), std::path::Path::new(&env["SUB"]), env["OTHER"].as_str()), (new.as_path(), new.join("x").as_path(), "/shared2"));
            // Its executable is not in the new prefix, so it comes from Blizzard.
            let info = bnet_core::fresh::ProductInfo { exe: Some("x86_64/Warcraft III.exe".into()), args: vec!["-launch".into()], ..Default::default() };
            a.sender()(crate::controller::Msg::Executable("w3".into(), info));
            a.drain();
            assert_eq!((a.cfg.games["w3"].exe.as_deref(), &a.cfg.games["w3"].args[..]), (Some("x86_64/Warcraft III.exe"), &["-launch".to_string()][..]));
            a.cfg.games.clear();
            a.cfg.game_settings.clear();
        }

        // Installing a game that is set up asks for its languages and parts, and cancelling ends the install.
        {
            let root = dir.join("again");
            let game = bnet_core::config::Game { product: "fenris".into(), root: root.clone(), prefix: Some("/shared".into()), locale: Some("deDE".into()), env: [("MINE".to_string(), "1".to_string())].into(), ..crate::controller::account_game("us".into()) };
            {
                let mut a = app.borrow_mut();
                a.cfg.games.insert("my-d4".into(), game);
                a.cfg.apply_settings();
                a.states.entry("my-d4".into()).or_default().check = Check::NotInstalled;
                a.selected = Some("my-d4".into());
            }
            w.invoke_select_game("my-d4".into());
            assert_eq!((w.get_primary_label().as_str(), w.get_show_cancel(), w.get_dl_available()), ("Install", false, 0));
            w.invoke_primary_clicked();
            assert!(w.get_add_open() && app.borrow().cfg.downloads.is_empty(), "it asks first");
            let part = |id: &str, on| bnet_core::fresh::Package { id: id.into(), title: id.into(), tags: vec![id.into()], default_checked: on };
            let info = bnet_core::fresh::ProductInfo { locales: vec!["enUS".into(), "deDE".into()], packages: vec![part("base", true), part("hires", false)], ..Default::default() };
            {
                let mut a = app.borrow_mut();
                a.sender()(crate::controller::Msg::InstallInfo("fenris".into(), Ok((info, vec![("base".into(), 5), ("hires".into(), 5)]))));
                a.drain();
            }
            // A click opens it, also when it was open.
            let clicks: [&dyn Fn(); 3] = [&|| w.invoke_pick_version("".into()), &|| w.invoke_panel_select("fenris".into(), "my-d4".into()), &|| w.invoke_select_game("my-d4".into())];
            for (i, click) in clicks.iter().enumerate() {
                app.borrow_mut().reopened = Some("my-d4".into());
                click();
                assert!(app.borrow().reopened.is_none(), "click {i}");
            }
            assert_eq!((w.get_inst_locale_index(), w.get_inst_dir().as_str(), w.get_inst_prefix().as_str()), (1, root.to_str().unwrap(), "/shared"));
            assert_eq!((region_code(w.get_inst_region_index()), region_code(w.get_add_region_index())), ("us".to_string(), app.borrow().cfg.settings.region.clone()));
            w.set_inst_region_index(region_index("kr"));
            w.invoke_inst_confirm();
            {
                let a = app.borrow();
                let g = &a.cfg.games["my-d4"];
                assert_eq!((a.cfg.games.len(), g.env["MINE"].as_str(), g.root.as_path()), (1, "1", root.as_path()), "{:?}", a.error);
                assert_eq!(g.install.as_ref().unwrap().skip.as_deref(), Some(&["hires".to_string()][..]), "only what the game ticks itself");
                assert_eq!(a.cfg.queue, ["my-d4"]);
                assert_eq!((g.region.as_str(), a.cfg.game_settings["fenris"].region.as_str()), ("kr", "kr"), "it stays after a restart");
            }
            app.borrow_mut().pause("my-d4");
            w.invoke_select_game("my-d4".into());
            assert_eq!((w.get_primary_label().as_str(), w.get_show_cancel(), w.get_dl_available()), ("Resume", true, 1));
            assert!(w.get_dl_rows().iter().any(|r| r.can_cancel));
            w.invoke_primary_clicked();
            assert!(!w.get_add_open() && app.borrow().cfg.queue == ["my-d4"], "a paused one goes on");
            w.invoke_dl_cancel("my-d4".into());
            assert!(app.borrow().cfg.queue.is_empty() && app.borrow().cfg.downloads.is_empty());
            assert_eq!((w.get_primary_label().as_str(), w.get_show_cancel(), w.get_dl_available()), ("Install", false, 0));
            // With a folder of its own it asks about the files. Keeping them ends the install too, and the next one asks about them again.
            let prefix = dir.join("again-prefix");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::create_dir_all(prefix.join("drive_c")).unwrap();
            std::fs::write(root.join(".build.info"), "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|IM Size!DEC:4|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Armadillo!STRING:0|Last Activated!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0\neu|1||bb||0|tpr/x|h|s|tags||t|1.0||fenris\n").unwrap();
            {
                let mut a = app.borrow_mut();
                let g = a.cfg.games.get_mut("my-d4").unwrap();
                g.prefix = Some(prefix);
                let c = g.install.as_mut().unwrap();
                (c.own_folder, c.own_prefix, c.skip) = (true, true, Some(vec!["base".into()]));
                a.enqueue("my-d4", bnet_core::config::DownloadKind::Install);
                // Another version of the same game.
                let other = bnet_core::config::Game { install: None, root: dir.join("other"), ..a.cfg.games["my-d4"].clone() };
                a.cfg.games.insert("other".into(), other);
            }
            w.invoke_dl_cancel("my-d4".into());
            assert!(w.get_cancel_open() && app.borrow().cfg.queue == ["my-d4"], "it asks first");
            assert_eq!(w.get_cancel_entries(), ".build.info");
            w.invoke_cancel_answer(false, false);
            {
                let mut a = app.borrow_mut();
                // Its program is there already: still an install to start again, not an update.
                a.sender()(crate::controller::Msg::NotInstalled("my-d4".into(), true, Some(String::new())));
                a.drain();
            }
            assert!(!w.get_cancel_open() && app.borrow().cfg.queue.is_empty() && app.borrow().cfg.downloads.is_empty());
            assert_eq!((w.get_primary_label().as_str(), w.get_show_cancel(), w.get_dl_available()), ("Install", false, 0));
            w.invoke_primary_clicked();
            {
                let mut a = app.borrow_mut();
                let info = bnet_core::fresh::ProductInfo { locales: vec!["enUS".into(), "deDE".into()], packages: vec![part("base", true), part("hires", false)], ..Default::default() };
                a.sender()(crate::controller::Msg::InstallInfo("fenris".into(), Ok((info, vec![("base".into(), 5), ("hires".into(), 5)]))));
                a.drain();
            }
            w.invoke_select_game("my-d4".into());
            assert_eq!(w.get_inst_packages().iter().map(|p| p.checked).collect::<Vec<_>>(), [false, true], "as picked before");
            {
                // Picked in "Add a game" it is still the one that is set up.
                let mut a = app.borrow_mut();
                a.add.as_mut().unwrap().set_up = None;
                let g = a.cfg.games.get_mut("my-d4").unwrap();
                (g.locale, g.speech, g.installed_tags) = (None, None, Some("Windows deDE? text?:hires?".into()));
                g.install.as_mut().unwrap().skip = None;
            }
            // Looking at another game changes nothing, and any version starts with the region they share.
            for game in ["Diablo III", "Diablo IV"] {
                w.set_inst_game(game.into());
                w.invoke_inst_game_picked();
            }
            assert_eq!((region_code(w.get_inst_region_index()).as_str(), app.borrow().add.as_ref().unwrap().sibling_root()), ("kr", Some(root.as_path())));
            {
                let mut a = app.borrow_mut();
                let info = bnet_core::fresh::ProductInfo { locales: vec!["enUS".into(), "deDE".into()], packages: vec![part("base", true), part("hires", false)], ..Default::default() };
                a.sender()(crate::controller::Msg::InstallInfo("fenris".into(), Ok((info, vec![("base".into(), 5), ("hires".into(), 5)]))));
                a.drain();
            }
            w.invoke_select_game("my-d4".into());
            assert_eq!(w.get_inst_locale_index(), 1);
            assert_eq!(w.get_inst_packages().iter().map(|p| p.checked).collect::<Vec<_>>(), [false, true], "as installed before");
            w.set_inst_region_index(region_index("eu"));
            // Meanwhile the files were deleted and the folder used for something else.
            std::fs::rename(root.join(".build.info"), root.join("mine.txt")).unwrap();
            w.invoke_inst_confirm();
            {
                let mut a = app.borrow_mut();
                assert!(a.clearable("my-d4").is_empty() && a.clearable_prefix("my-d4").is_none(), "never offered for deletion");
                assert_eq!(a.cfg.games["other"].region, "eu", "the versions of a game share the region at once");
                a.cfg.games.remove("other");
                let c = a.cfg.games.get_mut("my-d4").unwrap().install.as_mut().unwrap();
                (c.own, c.own_prefix) = (vec![".build.info".into()], true);
                a.cfg.games.get_mut("my-d4").unwrap().prefix = Some(dir.clone());
                assert!(a.clearable_prefix("my-d4").is_none(), "the game's own folder lies in it");
                a.cfg.games.get_mut("my-d4").unwrap().prefix = Some(dir.join("again-prefix"));
                assert!(a.clearable_prefix("my-d4").is_some());
            }
            std::fs::rename(root.join("mine.txt"), root.join(".build.info")).unwrap();
            w.invoke_dl_cancel("my-d4".into());
            w.invoke_cancel_answer(false, false);
            {
                let mut a = app.borrow_mut();
                assert!(a.cfg.games["my-d4"].install.as_ref().unwrap().cancelled);
                a.sender()(crate::controller::Msg::NotInstalled("my-d4".into(), false, None));
                a.drain();
                assert!(!a.cfg.games["my-d4"].install.as_ref().unwrap().cancelled, "a program that turns up later is not from this install");
            }
            w.invoke_primary_clicked();
            {
                let mut a = app.borrow_mut();
                let info = bnet_core::fresh::ProductInfo { locales: vec!["enUS".into(), "deDE".into()], ..Default::default() };
                a.sender()(crate::controller::Msg::InstallInfo("fenris".into(), Ok((info, vec![]))));
                a.drain();
                // Picked in "Add a game" while its own install runs, it is not added a second time.
                let set_up = a.add.as_mut().unwrap().set_up.take();
                let req = crate::controller::InstallRequest { product: "fenris".into(), locale: "enUS".into(), speech: None, root: root.display().to_string(), region: "eu".into(), prefix: String::new(), skip: vec![] };
                assert!(!a.install_confirm(req) && a.error.take().is_some_and(|e| e.contains("already")) && a.cfg.games.len() == 1);
                a.add.as_mut().unwrap().set_up = set_up;
            }
            w.invoke_select_game("my-d4".into());
            w.invoke_inst_confirm();
            {
                let mut a = app.borrow_mut();
                assert!(a.cfg.queue == ["my-d4"], "{:?}", a.error);
                assert!(a.clearable_prefix("my-d4").is_none(), "empty, but the game had it before");
                a.cancel("my-d4");
                assert_eq!(a.cancel_ask.as_ref().unwrap().2, [root.join(".build.info")], "kept files are offered again");
                // Not a prefix with a game in it, installed there without the launcher, which does not know it.
                let (prefix, mut before) = (dir.join("again-prefix"), a.cfg.games["my-d4"].clone());
                let g = a.cfg.games.get_mut("my-d4").unwrap();
                (g.prefix, g.install.as_mut().unwrap().own_prefix) = (Some(prefix.clone()), true);
                std::fs::create_dir_all(prefix.join("drive_c/users/Other")).unwrap();
                assert!(a.ask_cancel("my-d4", false) && a.cancel_ask.as_ref().unwrap().3.as_ref() == Some(&prefix));
                std::fs::write(prefix.join("drive_c/users/Other/.build.info"), "").unwrap();
                assert!(a.ask_cancel("my-d4", false) && a.cancel_ask.as_ref().unwrap().3.is_none());
                std::fs::remove_dir_all(prefix.join("drive_c")).unwrap();
                std::mem::swap(a.cfg.games.get_mut("my-d4").unwrap(), &mut before);
                std::fs::create_dir(root.join("Data")).unwrap();
                a.sender()(crate::controller::Msg::New("my-d4".into(), vec!["Data".into()]));
                a.drain();
                drop(a);
                assert!(!w.get_cancel_changed());
                w.invoke_cancel_answer(true, false);
                assert!(w.get_cancel_open() && w.get_cancel_changed() && w.get_cancel_entries() == ".build.info, Data", "it says why it asks again");
                let mut a = app.borrow_mut();
                assert_eq!(a.cancel_ask.take().unwrap().2, [root.join(".build.info"), root.join("Data")], "the list grew meanwhile, so it asks again");
                assert!(root.join(".build.info").exists() && a.cfg.games.contains_key("my-d4"));

                // While another launcher works there its files cannot go: then its Wine prefix stays as well.
                let (busy, prefix) = (dir.join("busy"), dir.join("busy-prefix"));
                std::fs::create_dir(&busy).unwrap();
                std::fs::create_dir_all(prefix.join("drive_c/users")).unwrap();
                std::fs::copy(root.join(".build.info"), busy.join(".build.info")).unwrap();
                let mut g = bnet_core::config::Game { root: busy.clone(), prefix: Some(prefix.clone()), ..a.cfg.games["my-d4"].clone() };
                let c = g.install.as_mut().unwrap();
                (c.own_prefix, c.own) = (true, vec![".build.info".into()]);
                a.cfg.games.insert("busy".into(), g);
                a.cancel("busy");
                assert_eq!(a.cancel_ask.as_ref().unwrap().3.as_ref(), Some(&prefix));
                let lock = bnet_core::update::lock_folder(&busy).unwrap();
                a.cancel_install(true, true);
                let start = std::time::Instant::now();
                while a.states.get("busy").is_some_and(|s| s.updating.is_some()) {
                    assert!(start.elapsed().as_secs() < 20, "never done");
                    a.drain();
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                drop(lock);
                assert!(a.error.take().is_some() && busy.join(".build.info").exists() && prefix.join("drive_c/users").exists());

                // Two versions install in one folder and both are deleted: all goes but what the user put there.
                let both = dir.join("both");
                std::fs::create_dir_all(both.join("Data")).unwrap();
                std::fs::write(both.join("mine.txt"), "x").unwrap();
                std::fs::copy(root.join(".build.info"), both.join(".build.info")).unwrap();
                for (name, version, own) in [("one", "wow", vec![".build.info", "Data"]), ("two", "wowt", vec![])] {
                    std::fs::create_dir_all(both.join(format!("_{name}_"))).unwrap();
                    std::fs::write(both.join(format!("_{name}_/.flavor.info")), format!("Product Flavor!STRING:0\n{version}\n")).unwrap();
                    let mut g = bnet_core::config::Game { product: version.into(), root: both.clone(), prefix: None, ..a.cfg.games["my-d4"].clone() };
                    g.install.as_mut().unwrap().own = own.into_iter().map(String::from).collect();
                    a.cfg.games.insert(name.into(), g);
                    a.enqueue(name, bnet_core::config::DownloadKind::Install);
                    a.sender()(crate::controller::Msg::New(name.into(), vec![format!("_{name}_")]));
                }
                let info = std::fs::read_to_string(both.join(".build.info")).unwrap();
                std::fs::write(both.join(".build.info"), info.replace("fenris", "wow")).unwrap();
                a.drain();
                a.cancel("one");
                assert_eq!(a.cancel_ask.take().unwrap().2, [both.join("_one_")]);
                // The second one has begun, but has nothing there yet: what both use stays.
                std::fs::rename(both.join("_two_"), dir.join("later")).unwrap();
                a.cancel("one");
                assert_eq!(a.cancel_ask.take().unwrap().2.len(), 3);
                let st = a.states.entry("two".into()).or_default();
                (st.updating, st.download_folder) = (Some(Default::default()), Some(crate::downloads::folder_key(&both)));
                a.cancel("one");
                assert_eq!(a.cancel_ask.take().unwrap().2, [both.join("_one_")]);
                for (name, goes) in [("one", vec!["_one_"]), ("two", vec![".build.info", "Data", "_two_"])] {
                    // From an earlier version of the launcher all in the folder counts as its own, but not what comes later.
                    a.cfg.games.get_mut(name).unwrap().install.as_mut().unwrap().own_folder = name == "two";
                    if name == "two" {
                        std::fs::remove_file(both.join("mine.txt")).unwrap();
                    }
                    a.cancel(name);
                    assert_eq!(a.cancel_ask.as_ref().unwrap().2, goes.iter().map(|n| both.join(n)).collect::<Vec<_>>());
                    a.cancel_install(true, false);
                    std::fs::write(both.join("mine.txt"), "x").unwrap();
                    let start = std::time::Instant::now();
                    while a.states.get(name).is_some_and(|s| s.updating.is_some()) {
                        assert!(start.elapsed().as_secs() < 20, "never done");
                        a.drain();
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    assert!(goes.iter().all(|n| !both.join(n).exists()) && !a.cfg.games.contains_key(name) && a.error.is_none());
                    if name == "one" {
                        assert!(both.join("Data").exists() && both.join(".build.info").exists(), "the second one is using them");
                        let own = &a.cfg.games["two"].install.as_ref().unwrap().own;
                        assert!([".build.info", "Data"].iter().all(|n| own.iter().any(|o| o == n)), "they go with the last one");
                        a.states.remove("two");
                        std::fs::rename(dir.join("later"), both.join("_two_")).unwrap();
                    }
                }
                assert_eq!(std::fs::read_dir(&both).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>(), ["mine.txt"]);
                a.sender()(crate::controller::Msg::UpdateDone("my-d4".into(), Ok(())));
                a.sender()(crate::controller::Msg::Status("my-d4".into(), Err("offline".into()), String::new()));
                a.drain();
                assert!(a.cfg.games["my-d4"].install.is_none() && a.cfg.downloads.is_empty(), "installed, it is not to be cleared");
                std::fs::remove_dir_all(&root).unwrap();
            }
            // An update only pauses: one that is kept up to date would start again.
            let mut a = app.borrow_mut();
            a.enqueue("my-d4", bnet_core::config::DownloadKind::Update);
            a.cancel("my-d4");
            assert!(a.cfg.downloads["my-d4"].held);
            // So does the update of a version `.build.info` leaves out, which runs as an install.
            for unlisted in [true, false] {
                let st = a.states.get_mut("my-d4").unwrap();
                let before = std::mem::replace(&mut st.check, Check::NotInstalled);
                st.unlisted = unlisted;
                a.cfg.games.get_mut("my-d4").unwrap().install = None;
                a.enqueue("my-d4", bnet_core::config::DownloadKind::Install);
                a.cancel("my-d4");
                assert_eq!(a.cfg.downloads.get("my-d4").is_some_and(|p| p.held), unlisted, "an install ends, even without a saved choice");
                a.states.get_mut("my-d4").unwrap().check = before;
            }
            // An install without a saved choice gets one when it starts, also while the folder is still being checked.
            {
                let g = a.cfg.games["my-d4"].clone();
                a.states.get_mut("my-d4").unwrap().unlisted = true;
                a.choice_for("my-d4", &g, bnet_core::config::DownloadKind::Update);
                assert!(a.cfg.games["my-d4"].install.is_none());
                let choice = a.choice_for("my-d4", &g, bnet_core::config::DownloadKind::Install);
                assert_eq!(a.cfg.games["my-d4"].install.as_ref().map(|c| &c.locale), Some(&choice.locale));
                a.cfg.games.get_mut("my-d4").unwrap().install = None;
                a.states.get_mut("my-d4").unwrap().unlisted = false;
            }
            // The game was deleted while its update was paused: nothing is left to go on with.
            a.enqueue("my-d4", bnet_core::config::DownloadKind::Update);
            a.pause("my-d4");
            assert!(a.available().contains(&"my-d4".to_string()));
            // Not taken along by "Start all", also if its drive may only be missing.
            a.states.get_mut("my-d4").unwrap().check = Check::NotInstalled;
            assert!(a.asks_install("my-d4") && a.available().is_empty());
            a.sender()(crate::controller::Msg::NotInstalled("my-d4".into(), true, None));
            a.drain();
            assert!(a.cfg.downloads.is_empty());
            a.cfg.games.clear();
            a.cfg.game_settings.clear();
            a.states.remove("my-d4");
            a.selected = None;
        }

        // The Wine prefix of a new game: its own, one that is there, or any folder. Versions of a game share one.
        {
            let game = |product: &str, prefix: &str| bnet_core::config::Game { product: product.into(), prefix: Some(prefix.into()), ..crate::controller::account_game("eu".into()) };
            app.borrow_mut().cfg.games.extend([("wow".to_string(), game("wow", "/shared")), ("ow".to_string(), game("pro", "/shared"))]);
            let picked = || (w.get_inst_prefix_index(), w.get_inst_prefix().to_string(), w.get_inst_prefix_fixed());
            let added = || (w.get_add_prefix_index(), w.get_add_prefix().to_string());
            w.invoke_install_product("fenris".into());
            assert_eq!(w.get_add_prefixes().iter().take(2).collect::<Vec<_>>(), ["Create a new one", "/shared (World of Warcraft, Overwatch)"]);
            assert_eq!(picked(), (0, String::new(), false));
            w.set_inst_prefix_index(1);
            w.invoke_add_prefix_picked(true);
            assert_eq!(picked(), (1, "/shared".into(), false));
            w.invoke_install_product("wow_classic".into());
            assert_eq!(picked(), (1, "/shared".into(), true));
            assert_eq!(app.borrow().add.as_ref().unwrap().sibling_root(), Some(app.borrow().cfg.games["wow"].root.as_path()), "it goes in the same folder");
            // A slash at the end is the same prefix, and one of a removed game can be had again.
            app.borrow_mut().cfg.games.get_mut("wow").unwrap().prefix = Some("/shared/".into());
            w.invoke_install_product("wow_classic".into());
            assert_eq!((picked().0, picked().2), (1, true));
            let made = dir.join(".local/share/bnet-client/prefixes");
            let (kept, second) = (made.join("w3"), made.join("w3-2"));
            std::fs::create_dir_all(&kept).unwrap();
            w.invoke_install_product("w3".into());
            assert_eq!((picked().1, picked().2), (kept.display().to_string(), false));
            assert!(w.get_add_prefixes().iter().any(|p| p == "~/.local/share/bnet-client/prefixes/w3 (Warcraft III: Reforged)"), "{:?}", w.get_add_prefixes().iter().collect::<Vec<_>>());
            // Also one elsewhere, if it is still there.
            let old = dir.join("old");
            std::fs::create_dir_all(&old).unwrap();
            app.borrow_mut().cfg.game_settings.insert("w3".into(), bnet_core::config::GameSettings { prefix: Some(old.clone()), ..Default::default() });
            w.invoke_install_product("fenris".into());
            assert!(w.get_add_prefixes().iter().any(|p| p == "~/old (Warcraft III: Reforged)"));
            w.invoke_install_product("w3".into());
            assert_eq!(picked().1, old.display().to_string());
            // A new one is really new. Of several, the last one is offered.
            assert_eq!(app.borrow().cfg.new_prefix("w3"), second);
            std::fs::create_dir_all(&second).unwrap();
            assert_eq!(app.borrow().cfg.new_prefix("w3"), made.join("w3-3"));
            for p in [&kept, &second] {
                app.borrow_mut().cfg.game_settings.insert("w3".into(), bnet_core::config::GameSettings { prefix: Some(p.clone()), ..Default::default() });
                assert_eq!(app.borrow().cfg.default_prefix("w3").as_ref(), Some(p));
            }
            app.borrow_mut().cfg.settings.prefix = Some("/all".into());
            w.invoke_install_product("fenris".into());
            assert_eq!(picked(), (1, "/all".into(), false));
            w.set_add_mode(1);
            assert_eq!(added(), (1, "/all".into()));
            // One that was chosen stays while the folder is typed.
            w.set_add_prefix_index(2);
            w.invoke_add_prefix_picked(false);
            w.set_add_root("/nowhere".into());
            w.invoke_add_root_edited();
            assert_eq!((added().0, picked()), (2, (1, "/all".into(), false)));
            // Typed, a folder in a prefix finds it too. What is chosen then counts for "Add all" as well.
            let around = dir.join("around");
            let root = around.join("drive_c/w3");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(".build.info"), "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0\neu|1|aa|bb||p|h|s|t|1.0||w3\n").unwrap();
            w.set_add_root(ss(root.display().to_string()));
            w.invoke_add_root_edited();
            assert_eq!(w.get_add_prefix(), around.display().to_string());
            // A folder outside of a prefix finds the one made for its game, if none is set for new games.
            let moved = dir.join("moved/w3");
            std::fs::create_dir_all(&moved).unwrap();
            std::fs::copy(root.join(".build.info"), moved.join(".build.info")).unwrap();
            let all = app.borrow_mut().cfg.settings.prefix.take();
            w.set_add_root(ss(moved.display().to_string()));
            w.invoke_add_root_edited();
            assert_eq!((w.get_add_prefix().to_string(), w.get_add_prefix_fixed()), (second.display().to_string(), false));
            // So does the folder above it, with no other game in there.
            w.set_add_root("".into());
            w.invoke_add_root_edited();
            w.set_add_root(ss(dir.join("moved").display().to_string()));
            w.invoke_add_root_edited();
            assert_eq!(w.get_add_prefix(), second.display().to_string());
            // Another version of the game decides, even over the prefix around the folder.
            app.borrow_mut().cfg.games.insert("w3".into(), game("w3", "/shared"));
            w.set_add_root(ss(root.display().to_string()));
            w.invoke_add_root_edited();
            assert_eq!((w.get_add_prefix().to_string(), w.get_add_prefix_fixed()), ("/shared".to_string(), true));
            // The install folder goes into Faugus's prefix and out of it with the choice.
            w.invoke_install_product("fenris".into());
            app.borrow_mut().add.as_mut().unwrap().faugus = Some("/shared".into());
            w.invoke_inst_use_faugus();
            assert!(w.get_inst_dir().starts_with("/shared/drive_c/"), "{}", w.get_inst_dir());
            w.set_inst_prefix_index(0);
            w.invoke_add_prefix_picked(true);
            assert!(w.get_inst_dir().starts_with(dir.join("Games").to_str().unwrap()), "{}", w.get_inst_dir());
            app.borrow_mut().cfg.settings.prefix = all;
            w.set_add_open(false);
            let mut a = app.borrow_mut();
            let mut add = |folder: &std::path::Path, prefix: &str| {
                a.cfg.games.retain(|_, g| g.product != "w3");
                assert!(a.add_all(&crate::controller::AddForm { root: folder.display().to_string(), prefix: prefix.into(), region: "eu".into(), ..Default::default() }), "{:?}", a.error);
                a.cfg.games.values().find(|g| g.product == "w3").unwrap().prefix.clone().unwrap()
            };
            assert_eq!(add(&root, ""), made.join("w3-3"));
            // Not "/all": adding creates the folder, which only root can do there, and one that is there is kept.
            let last = dir.join("last");
            assert_eq!(add(&root, last.to_str().unwrap()), last);
            // Several games at once: each gets the one it had.
            let other = dir.join("moved/ow");
            std::fs::create_dir_all(&other).unwrap();
            std::fs::write(other.join(".build.info"), std::fs::read_to_string(root.join(".build.info")).unwrap().replace("||w3", "||pro")).unwrap();
            assert_eq!(add(&dir.join("moved"), ""), last);
            assert_eq!(a.cfg.games.values().find(|g| g.product == "pro").unwrap().prefix, Some("/shared".into()));
            (a.add, a.cfg.settings.prefix, a.selected) = (None, None, None);
            a.cfg.games.clear();
            a.cfg.game_settings.clear();
        }

        // A game the account does not have is under "All Games" only, until another account may have it.
        {
            use bnet_core::social::{Event, Possessions};
            let families = bnet_core::catalog::families();
            let count = |filter| {
                w.invoke_set_lib_filter(filter);
                assert_eq!(w.get_lib_all(), families.len() as i32);
                (families.len() - w.get_library().row_count(), families.len() as i32 - w.get_lib_mine())
            };
            let tell = |m| {
                app.borrow().sender()(m);
                app.borrow_mut().drain();
            };
            let offer = |beta_ended: bool| {
                let rules = serde_json::json!({"X": {"run_each_rule": [{"match": {"license_id": 7}, "actions": [{"add_product": {"product_id": {"type": "retail"}}}]}]}});
                let frag = serde_json::json!({"program_configuration": rules, "installs": {"wow_beta": {"tact_product": "wow_beta", "deprecated": beta_ended}}});
                crate::controller::Msg::Offer(families[0].into(), crate::official::offer_of(&frag).unwrap())
            };
            let run = app.borrow().social_run;
            let has = |licenses: &[u64]| crate::controller::Msg::Social(run, Event::Possessions(Ok(Possessions { licenses: licenses.iter().copied().collect(), ..Default::default() })));
            tell(offer(false));
            assert_eq!(count(0), (0, 0), "what the account has is not known yet");
            tell(has(&[1]));
            assert_eq!((count(0), count(3)), ((1, 1), (0, 1)));
            tell(crate::controller::Msg::Social(run, Event::Possessions(Err("no".into()))));
            assert_eq!(count(0), (1, 1), "no answer changes nothing");
            tell(has(&[1, 7]));
            assert_eq!(count(0), (0, 0), "bought");
            tell(has(&[1]));
            app.borrow_mut().drop_social();
            assert_eq!(count(0), (0, 0), "logged out");

            // An ended version that is still on disk is listed, but not started or updated; without files it is not offered.
            let offered = || app.borrow().version_entries("wow").iter().any(|(_, _, p)| p == "wow_beta");
            let page = || {
                w.invoke_select_game("beta".into());
                (w.get_version_text() == super::NOT_AVAILABLE, w.get_primary_enabled())
            };
            assert!(offered());
            app.borrow_mut().cfg.games.insert("beta".into(), bnet_core::config::Game { product: "wow_beta".into(), ..crate::controller::account_game("eu".into()) });
            assert_eq!(page(), (false, true));
            let queue = |kind| {
                let mut a = app.borrow_mut();
                a.enqueue("beta", kind);
                assert!(a.cfg.queue.contains(&"beta".to_string()) && a.error.is_none());
            };
            queue(bnet_core::config::DownloadKind::Update);
            tell(offer(true));
            assert!(app.borrow().cfg.queue.is_empty() && !app.borrow().cfg.downloads.contains_key("beta"), "its update ends too");
            tell(offer(false));
            queue(bnet_core::config::DownloadKind::Update);
            app.borrow_mut().pause("beta");
            tell(offer(true));
            assert!(app.borrow().cfg.downloads["beta"].held, "a paused update must not start by itself later");
            app.borrow_mut().cfg.downloads.clear();
            app.borrow_mut().states.entry("beta".into()).or_default().check = Check::Done(bnet_core::update::Status { local_version: "1".into(), remote_version: "2".into(), up_to_date: false });
            app.borrow_mut().cfg.games.get_mut("beta").unwrap().update_mode = Some(UpdateMode::Keep);
            tell(offer(false));
            assert_eq!(app.borrow().cfg.queue, ["beta"], "back again, it gets the update it missed");
            app.borrow_mut().states.remove("beta");
            queue(bnet_core::config::DownloadKind::Install);
            tell(offer(true));
            assert!(app.borrow().cfg.downloads.is_empty(), "the update of a version without its entry ends as well");
            tell(offer(false));
            let choice = bnet_core::config::InstallChoice { locale: "deDE".into(), speech: None, skip: None, own_folder: true, own: vec![], own_prefix: false, cancelled: false };
            app.borrow_mut().cfg.games.get_mut("beta").unwrap().install = Some(choice);
            queue(bnet_core::config::DownloadKind::Install);
            tell(offer(true));
            assert!(app.borrow().cfg.queue.is_empty() && app.borrow().cfg.downloads["beta"].held, "an unfinished install can still be deleted");
            app.borrow_mut().cfg.downloads.clear();
            app.borrow_mut().cfg.games.get_mut("beta").unwrap().install = None;
            {
                // What it is installed with is known after its row in `.build.info` goes.
                let mut a = app.borrow_mut();
                let ended = std::mem::take(&mut a.cfg.settings.unavailable);
                let tell = |a: &mut App, msg| {
                    a.sender()(msg);
                    a.drain();
                    a.cfg.games["beta"].installed_tags.clone().unwrap()
                };
                assert_eq!(tell(&mut a, crate::controller::Msg::NotInstalled("beta".into(), true, Some("Windows deDE HighRes".into()))), "Windows deDE HighRes");
                assert_eq!(tell(&mut a, crate::controller::Msg::NotInstalled("beta".into(), true, Some(String::new()))), "Windows deDE HighRes");
                // An update that is about to fail for the missing row is left alone until it has.
                a.enqueue("beta", bnet_core::config::DownloadKind::Update);
                a.states.get_mut("beta").unwrap().updating = Some(Default::default());
                tell(&mut a, crate::controller::Msg::NotInstalled("beta".into(), true, Some(String::new())));
                assert!(a.cfg.downloads["beta"].kind == bnet_core::config::DownloadKind::Update);
                a.sender()(crate::controller::Msg::UpdateDone("beta".into(), Err("not in .build.info".into())));
                tell(&mut a, crate::controller::Msg::NotInstalled("beta".into(), true, Some(String::new())));
                a.error = None;
                let p = &a.cfg.downloads["beta"];
                assert!(p.kind == bnet_core::config::DownloadKind::Install && !p.held && p.error.is_none());
                assert_eq!(a.cfg.queue, ["beta"], "it goes on by itself");
                assert!(a.outdated("beta"));
                a.pause("beta");
                a.cfg.downloads.get_mut("beta").unwrap().full = 10;
                assert!(a.outdated("beta"), "paused half way, it still needs its update");
                // The official launcher finished what was paused here.
                a.enqueue("beta", bnet_core::config::DownloadKind::Install);
                a.pause("beta");
                assert!(a.cfg.downloads["beta"].held);
                let done = bnet_core::update::Status { local_version: "2".into(), remote_version: "2".into(), up_to_date: true };
                assert_eq!(tell(&mut a, crate::controller::Msg::Status("beta".into(), Ok(done), "Windows frFR".into())), "Windows frFR");
                assert_eq!(tell(&mut a, crate::controller::Msg::Status("beta".into(), Err("offline".into()), "Windows deDE".into())), "Windows deDE", "known offline too");
                assert!(a.cfg.downloads.is_empty());
                // Diablo IV's and Call of Duty's optional parts are kept for the next install as well.
                a.cfg.games.get_mut("beta").unwrap().product = "fenris".into();
                assert_eq!(tell(&mut a, crate::controller::Msg::Status("beta".into(), Err("offline".into()), "Windows enUS HighRes".into())), "Windows enUS HighRes");
                a.cfg.games.get_mut("beta").unwrap().product = "wow_beta".into();
                let st = a.states.get_mut("beta").unwrap();
                (st.check, st.unlisted, st.updating) = (Check::NotInstalled, true, Some(Default::default()));
                assert_eq!(super::panel_row(&a, "", "", Some("beta"), "wow_beta").0.label, "Updating");
                a.cfg.settings.unavailable = ended;
            }
            page();
            assert_eq!(w.get_primary_label(), "Updating", "the page says the same");
            app.borrow_mut().states.remove("beta");
            {
                let mut a = app.borrow_mut();
                let (dir, games) = (std::env::temp_dir().join("bnet-ended-install"), a.cfg.games.len());
                let folder = |d: &str| dir.join(d).display().to_string();
                let req = crate::controller::InstallRequest { product: "wow_beta".into(), locale: "enUS".into(), speech: None, root: folder("game"), region: "eu".into(), prefix: folder("prefix"), skip: vec![] };
                assert!(!a.install_confirm(req) && a.error.take().is_some_and(|e| e.ends_with("is not available right now.")));
                assert!(a.cfg.games.len() == games && !dir.exists(), "nothing is made for it");
            }
            app.borrow_mut().drop_social();
            assert_eq!(page(), (true, false), "ended for every account");
            let offers = std::mem::take(&mut app.borrow_mut().offers);
            app.borrow_mut().drop_social();
            assert_eq!(page(), (true, false), "offline it stays ended");
            app.borrow_mut().offers = offers;
            {
                let mut a = app.borrow_mut();
                a.play("beta");
                assert!(!a.states.get("beta").is_some_and(|s| !s.copies.is_empty()) && a.error.take().is_some_and(|e| e.ends_with("is not available right now.")));
                a.enqueue("beta", bnet_core::config::DownloadKind::Update);
                assert!(a.cfg.queue.is_empty() && a.error.take().is_some());
                // It can be deleted; here that waits for the game to close.
                a.cfg.games.get_mut("beta").unwrap().root = std::env::temp_dir().join("bnet-no-such-beta");
                a.states.entry("beta".into()).or_default().copies = vec![Default::default()];
                a.enqueue("beta", bnet_core::config::DownloadKind::Delete { keep: true, prefix: false, last: false });
                assert!(a.error.is_none() && a.cfg.queue == ["beta"] && a.states["beta"].updating.is_none());
                a.cfg.queue.clear();
                a.cfg.downloads.clear();
                a.states.remove("beta");
            }
            assert!(offered());
            app.borrow_mut().cfg.games.clear();
            assert!(!offered());
            tell(offer(false));
            assert!(offered(), "back again");
            app.borrow_mut().selected = None;
        }

        // A moved game takes the place of the one it was dropped on, with games hidden between them too.
        let shown = || w.get_library().iter().map(|r| r.product.to_string()).collect::<Vec<_>>();
        w.invoke_set_lib_filter(0);
        w.invoke_lib_search_changed("".into());
        let all = shown();
        w.invoke_move_in_library(all[3].as_str().into(), all[1].as_str().into());
        assert_eq!(shown()[..4], [0, 3, 1, 2].map(|i| all[i].clone()));
        w.invoke_move_in_library(all[3].as_str().into(), all[2].as_str().into());
        assert_eq!(shown(), all);
        w.invoke_lib_search_changed("craft".into());
        let found = shown();
        let (first, last) = (&found[0], &found[found.len() - 1]);
        let place = all.iter().position(|p| p == first).unwrap();
        assert!(all.iter().position(|p| p == last).unwrap() - place >= found.len(), "a hidden game is between them");
        w.invoke_move_in_library(last.as_str().into(), first.as_str().into());
        assert_eq!((&shown()[0], &shown()[1]), (last, first));
        w.invoke_lib_search_changed("".into());
        assert_eq!((&shown()[place], &shown()[place + 1]), (last, first));

        // A game the stored order does not know comes last.
        let family = app.borrow().library_families()[0].clone();
        app.borrow_mut().cfg.settings.library_order.retain(|f| *f != family);
        assert_eq!(app.borrow().library_families().last(), Some(&family));

        // What an update left behind: one question per folder, none about nothing, and nothing is deleted while a
        // download there is unfinished.
        let mut a = app.borrow_mut();
        let game = |product: &str, folder: &str| bnet_core::config::Game { product: product.into(), root: dir.join(folder), ..crate::controller::account_game("eu".into()) };
        let games = [("wow", game("wow", "w")), ("classic", game("wow_classic", "w")), ("ow", game("pro", "o"))];
        a.cfg.games.extend(games.map(|(n, g)| (n.to_string(), g)));
        let tell = a.sender();
        for (n, bytes) in [("wow", 900_000_000), ("ow", 700_000_000), ("classic", 800_000_000), ("ow", 0)] {
            tell(crate::controller::Msg::Unused(n.into(), Ok((bytes, vec![])), false));
        }
        a.drain();
        assert_eq!(a.unused_ask, [("classic".to_string(), Some((800_000_000, vec![])))]);
        // Asked for in the menu: the dialog waits for the count, tells when it is nothing or fails, and an answer
        // that comes after it was closed is dropped. A version that is not installed asks through one that is.
        let told = |a: &mut App, found: Result<u64, String>, asked| {
            tell(crate::controller::Msg::Unused("classic".into(), found.map(|bytes| (bytes, vec![])), asked));
            a.drain();
            std::mem::take(&mut a.unused_ask)
        };
        a.unused_ask = vec![("classic".into(), None)];
        assert_eq!(told(&mut a, Ok(0), true), [("classic".to_string(), Some((0, vec![])))]);
        assert_eq!(told(&mut a, Ok(5), true), []);
        assert_eq!(told(&mut a, Err("x".into()), false), []);
        assert!(a.error.is_none());
        a.unused_ask = vec![("classic".into(), None)];
        assert_eq!(told(&mut a, Err("x".into()), true), []);
        assert!(a.error.take().is_some());
        let done = || Check::Done(bnet_core::update::Status { local_version: "1.2".into(), remote_version: "1.2".into(), up_to_date: true });
        assert!(!a.can_clean("wow"), "nothing is installed");
        let wow = a.states.entry("wow".into()).or_default();
        (wow.check, wow.copies) = (Check::NotInstalled, vec![Default::default()]);
        a.states.entry("classic".into()).or_default().check = done();
        assert!(!a.can_clean("classic"), "a version in the folder runs");
        a.states.get_mut("wow").unwrap().copies.clear();
        assert!(a.can_clean("wow") && a.can_clean("classic") && !a.can_clean("ow"));
        a.states.get_mut("wow").unwrap().copies = vec![Default::default()];
        a.cfg.downloads.insert("wow".into(), bnet_core::config::Partial { kind: DownloadKind::Install, held: true, error: None, build: String::new(), full: 0, done: 0, started: 0 });
        a.ask_clean("wow");
        assert!(a.error.take().is_some_and(|e| e.contains("unfinished download")) && a.unused_ask.is_empty());
        a.cfg.downloads.clear();
        a.unused_ask = vec![("classic".to_string(), Some((800_000_000, vec!["wowt".into()])))];
        a.unused_answer(true);
        assert!(a.cleans("classic") && a.cfg.queue == ["classic"] && a.unused_ask.is_empty());
        assert_eq!(a.states["classic"].asked, ["wowt"], "only what the question named is given up");
        // Meanwhile the version is all its line says, and the bar tells how much is freed.
        let old = bnet_core::update::Status { local_version: "1.2".into(), remote_version: "1.2".into(), up_to_date: false };
        let st = a.states.entry("classic".into()).or_default();
        (st.check, st.updating, st.progress) = (Check::Done(old), Some(Default::default()), Some((2 << 30, 4 << 30, 0, 0)));
        let row = panel_row(&a, "classic", "", Some("classic"), "wow_classic").0;
        assert_eq!((row.version_text.as_str(), row.version_warn, row.label.as_str(), row.enabled), ("Version 1.2", false, "Freeing", false));
        // The other versions wait for it too, one that is not in the launcher included.
        a.states.get_mut("wow").unwrap().copies.clear();
        for (n, product) in [(Some("wow"), "wow"), (None, "wowt")] {
            let row = panel_row(&a, "classic", "", n, product).0;
            assert_eq!((row.label.as_str(), row.enabled, row.progress_visible), ("Freeing", false, true));
            assert_eq!(row.progress_text.as_str(), "Freeing  2.0 GB / 4.0 GB  50%");
        }
        a.states.get_mut("wow").unwrap().copies = vec![Default::default()];
        assert_eq!(download_progress(&a, "classic", a.states.get("classic")), (0.5, "Freeing  2.0 GB / 4.0 GB  50%".to_string()));
        a.states.remove("classic");
        a.pause("classic");
        assert!(a.cfg.downloads.is_empty() && a.cfg.queue.is_empty(), "stopped for good, not paused");
        a.unused_ask = vec![("classic".into(), Some((800_000_000, vec![])))];
        a.enqueue("wow", DownloadKind::Update);
        a.unused_answer(true);
        assert!(!a.cleans("classic") && a.cfg.queue == ["wow"]);
        assert!(a.error.take().is_some_and(|e| e.contains("unfinished download")), "the answer is not dropped silently");

        // Deleting a game: asked about, not while something else needs its folder, and it can be installed again afterwards.
        a.pause("wow");
        a.cfg.downloads.clear();
        let header = "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0";
        for v in ["wow", "wow_classic"] {
            std::fs::create_dir_all(dir.join("w").join(v)).unwrap();
            std::fs::write(dir.join("w").join(v).join(".flavor.info"), format!("Product Flavor!STRING:0\n{v}\n")).unwrap();
        }
        let installed = |products: &[&str]| {
            let rows: String = products.iter().map(|p| format!("eu|1|aa|bb||p|h|s|t|1.0||{p}\n")).collect();
            std::fs::write(dir.join("w/.build.info"), format!("{header}\n{rows}")).unwrap();
        };
        installed(&["wow", "wow_classic"]);
        // A paused download of another version does not block it, but keeps the data they share.
        a.enqueue("wow", DownloadKind::Install);
        a.pause("wow");
        a.ask_delete("classic");
        assert_eq!(a.delete_ask.take().map(|(_, what, _)| what.waiting), Some(vec!["Retail".to_string()]), "{:?}", a.error);
        // As the last finished one it would take the unfinished one along.
        std::fs::rename(dir.join("w/wow"), dir.join("away")).unwrap();
        installed(&["wow_classic"]);
        a.ask_delete("classic");
        assert!(a.delete_ask.is_none() && a.error.take().is_some_and(|e| e.contains("unfinished download")));
        std::fs::rename(dir.join("away"), dir.join("w/wow")).unwrap();
        installed(&["wow", "wow_classic"]);
        a.cfg.downloads.clear();
        // Nor may what an unfinished install left go unsaid. With the last version everything goes, which is listed.
        for (others, waiting) in [(["wow_classic", "wow_beta"].as_slice(), vec!["Retail".to_string()]), (&["wow_classic"], vec![])] {
            installed(others);
            assert_eq!(a.kept_beside("classic"), ["wow"]);
            a.ask_delete("classic");
            assert_eq!(a.delete_ask.take().map(|(_, what, _)| what.waiting), Some(waiting), "{:?}", a.error);
        }
        // With its program there it waits for an update, unless its install was cancelled.
        let program = dir.join("w/wow/Wow.exe");
        std::fs::write(&program, "").unwrap();
        for (cancelled, kept) in [(false, vec![]), (true, vec!["wow".to_string()])] {
            a.cfg.games.get_mut("wow").unwrap().install = Some(bnet_core::config::InstallChoice { locale: "enUS".into(), speech: None, skip: None, own_folder: false, own: vec![], own_prefix: false, cancelled });
            assert_eq!(a.kept_beside("classic"), kept);
        }
        std::fs::remove_file(program).unwrap();
        // Without a folder of its own only the launcher knows of it, until it is finished.
        std::fs::rename(dir.join("w/wow"), dir.join("away")).unwrap();
        assert_eq!(a.kept_beside("classic"), ["wow"]);
        installed(&["wow", "wow_classic"]);
        assert!(a.kept_beside("classic").is_empty());
        installed(&["wow_classic"]);
        std::fs::rename(dir.join("away"), dir.join("w/wow")).unwrap();
        a.cfg.games.get_mut("wow").unwrap().install = None;
        installed(&["wow", "wow_classic"]);
        // A paused update may go, once it has stopped.
        a.enqueue("classic", DownloadKind::Install);
        a.states.entry("classic".into()).or_default().updating = Some(Default::default());
        a.pause("classic");
        a.ask_delete("classic");
        a.delete_game(true, false);
        assert_eq!(a.cfg.downloads["classic"].kind, DownloadKind::Install, "still stopping");
        // A new build frees the paused download, but does not call the deletion off.
        a.cfg.games.get_mut("classic").unwrap().update_mode = Some(UpdateMode::Keep);
        for build in ["2", "3"] {
            let old = bnet_core::update::Status { local_version: "1".into(), remote_version: build.into(), up_to_date: false };
            tell(crate::controller::Msg::Status("classic".into(), Ok(old), String::new()));
            a.drain();
        }
        assert!(!a.cfg.downloads["classic"].held && a.states["classic"].delete.is_some());
        a.cfg.games.get_mut("classic").unwrap().update_mode = None;
        // Deleting both would take more than either question said.
        a.ask_delete("wow");
        assert!(a.delete_ask.is_none() && a.error.take().is_some_and(|e| e.contains("being deleted")));
        // Going on with it after all calls the deletion off.
        a.enqueue("classic", DownloadKind::Install);
        a.pause("classic");
        a.ask_delete("wow");
        assert!(a.delete_ask.take().is_some(), "{:?}", a.error);
        a.ask_delete("classic");
        a.delete_game(true, true);
        // Not the prefix the question named.
        a.cfg.games.get_mut("classic").unwrap().prefix = Some(dir.join("another"));
        assert_eq!((a.cfg.games["classic"].locale.is_some(), a.cfg.games["classic"].install.is_none()), (true, true), "no choice is made up");
        tell(crate::controller::Msg::UpdateDone("classic".into(), Err("cancelled".into())));
        a.drain();
        assert_eq!(a.cfg.downloads["classic"].kind, DownloadKind::Delete { keep: true, prefix: false, last: false });
        a.cfg.games.get_mut("classic").unwrap().prefix = None;
        a.pause("classic");
        a.states.remove("classic");
        a.cfg.downloads.clear();
        a.cfg.games.get_mut("classic").unwrap().install = Some(bnet_core::config::InstallChoice { locale: "enUS".into(), speech: None, skip: Some(vec!["hd".into()]), own_folder: false, own: vec![], own_prefix: false, cancelled: false });
        for (inside, refused) in [("w/wow_classic/prefix", true), ("w/prefix", false)] {
            a.cfg.games.get_mut("ow").unwrap().prefix = Some(dir.join(inside));
            a.ask_delete("classic");
            assert_eq!((a.delete_ask.take().is_none(), a.error.take().is_some()), (refused, refused), "{inside}");
        }
        a.cfg.games.get_mut("ow").unwrap().prefix = None;
        a.ask_delete("classic");
        assert!(a.delete_ask.as_ref().is_some_and(|(n, what, _)| n == "classic" && !what.last), "{:?}", a.error);
        let names: Vec<String> = (1..27).map(|n| n.to_string()).collect();
        assert!(first_names(&names[..24]).ends_with(", 23, 24") && first_names(&names).ends_with(", 23, 24 and 2 more"));
        a.states.entry("classic".into()).or_default().updating = Some(Default::default());
        a.delete_game(true, true);
        assert!(a.delete_ask.is_none() && a.error.take().is_some(), "an update started meanwhile");
        a.states.remove("classic");
        a.ask_delete("classic");
        a.delete_game(true, true);
        assert_eq!(a.cfg.downloads["classic"].kind, DownloadKind::Delete { keep: true, prefix: false, last: false }, "the question named no prefix");
        // It says what it waits for: another version runs from the same folder.
        a.states.entry("wow".into()).or_default().copies = vec![Default::default()];
        let line = |a: &App| panel_row(a, "classic", "", Some("classic"), "wow_classic").0.version_text.to_string();
        assert_eq!(line(&a), "Will be deleted once the game is closed");
        a.states.get_mut("wow").unwrap().copies.clear();
        assert_eq!(line(&a), "Queued to be deleted");
        a.selected = Some("classic".into());
        tell(crate::controller::Msg::UpdateDone("classic".into(), Ok(())));
        a.drain();
        assert!(a.cfg.games.contains_key("wow") && a.cfg.queue.is_empty() && a.cfg.downloads.is_empty());
        assert_eq!((a.selected.as_deref(), line(&a).as_str()), (Some("classic"), "Not installed"), "its page stays");
        assert!(a.cfg.games["classic"].install.as_ref().is_some_and(|c| !c.own_folder) && !a.available().contains(&"classic".to_string()), "Start all leaves it alone");
        // A choice left from an install lets nobody delete the folder, not even when the version is not listed.
        let mut choice = a.cfg.games["classic"].install.clone();
        choice.as_mut().unwrap().own_folder = true;
        a.cfg.games.get_mut("classic").unwrap().install = choice.clone();
        tell(crate::controller::Msg::NotInstalled("classic".into(), true, Some(String::new())));
        a.drain();
        assert!(a.cfg.games["classic"].install.as_ref().is_none_or(|c| !c.own_folder), "cancelling must not offer to delete the folder");
        // Also when an update that failed is still on record, but an unfinished install keeps the right to be cleaned up.
        for (kind, own) in [(DownloadKind::Update, false), (DownloadKind::Install, true)] {
            a.cfg.games.get_mut("classic").unwrap().install = choice.clone();
            a.enqueue("classic", kind);
            tell(crate::controller::Msg::NotInstalled("classic".into(), true, Some(String::new())));
            a.drain();
            assert_eq!(a.cfg.games["classic"].install.as_ref().is_some_and(|c| c.own_folder), own);
            a.pause("classic");
            a.cfg.downloads.clear();
        }
        a.start_now("classic", DownloadKind::Delete { keep: true, prefix: false, last: false });
        // Its entry goes before its folder: a check in between finds just that.
        tell(crate::controller::Msg::NotInstalled("classic".into(), true, Some(String::new())));
        a.drain();
        assert!(matches!(a.resume_kind("classic"), DownloadKind::Delete { .. }), "Start now goes on deleting");
        a.pause("classic");
        assert_eq!((line(&a).as_str(), a.available().contains(&"classic".to_string())), (super::UPDATE, true));
        // Behind it are the version it has and the new one, once both are known.
        let builds = |a: &App| panel_row(a, "classic", "", Some("classic"), "wow_classic").0.version_builds.replace('\u{a0}', " ");
        assert_eq!(builds(&a), "");
        let found = |region: &str, old: &str| tell(crate::controller::Msg::Builds("classic".into(), region.into(), old.into(), "1.2".into()));
        found(&a.cfg.games["classic"].region, "1.1");
        a.drain();
        assert_eq!(builds(&a), "1.1 \u{2192} 1.2");
        // Another region has its own newest version, and an answer for the one before can still come after that.
        let region = std::mem::replace(&mut a.cfg.games.get_mut("classic").unwrap().region, "another".into());
        assert_eq!((line(&a).as_str(), builds(&a).as_str()), (super::UPDATE, ""));
        found("another", "1.1");
        found(&region, "1.2");
        a.drain();
        assert_eq!((line(&a).as_str(), builds(&a).as_str(), a.has_update("classic")), (super::UPDATE, "1.1 \u{2192} 1.2", true));
        a.cfg.games.get_mut("classic").unwrap().region = region;
        // Its program can be the newest already. Only the button says then that there is something to do.
        found(&a.cfg.games["classic"].region, "1.2");
        a.drain();
        let row = panel_row(&a, "classic", "", Some("classic"), "wow_classic").0;
        assert_eq!((line(&a).as_str(), builds(&a).as_str(), row.version_warn, row.label.as_str()), ("Version 1.2", "", false, "Update"));
        assert!(!a.has_update("classic") && a.available().contains(&"classic".to_string()), "the Download Manager still has it");
        // Paused, or stopped for another download, and then it goes on by itself.
        for held in [true, false] {
            let unfinished = bnet_core::config::Partial { kind: DownloadKind::Update, held, error: None, build: String::new(), full: 0, done: 0, started: 0 };
            a.cfg.downloads.insert("classic".into(), unfinished);
            assert_eq!((line(&a).as_str(), builds(&a).as_str(), a.has_update("classic")), (super::UPDATE, "", true), "not all of it may be written");
            a.cfg.downloads.clear();
        }
        // The other places say the same, until a new check has to find out again.
        let favorites = std::mem::replace(&mut a.cfg.settings.favorites, vec!["classic".into()]);
        for newest in [true, false] {
            if !newest {
                tell(crate::controller::Msg::NotInstalled("classic".into(), true, Some(String::new())));
                a.drain();
            }
            drop(a);
            w.invoke_select_game("classic".into());
            let card = w.get_library().iter().find(|r| r.product == "wow").unwrap().status;
            let row = w.get_dl_rows().iter().find(|r| r.name == "classic").unwrap().status;
            let shown = [w.get_favorites().row_data(0).unwrap().status, w.get_version_text(), row];
            assert_eq!(shown.each_ref().map(|s| s.as_str()), if newest { ["1.2", "Version 1.2", "Version 1.2"] } else { ["Update available", super::UPDATE, "Update Available"] });
            assert_eq!((card == "Update available", w.get_version_warn(), w.get_dl_updates()), (!newest, !newest, !newest));
            a = app.borrow_mut();
        }
        a.cfg.settings.favorites = favorites;
        let waits = std::mem::take(&mut a.states.get_mut("classic").unwrap().check);
        for (local, up_to_date, shows) in [("2", false, "2 \u{2192} 3"), ("3", false, ""), ("3", true, "")] {
            a.states.get_mut("classic").unwrap().check = Check::Done(bnet_core::update::Status { local_version: local.into(), remote_version: "3".into(), up_to_date });
            assert_eq!(builds(&a), shows, "{}", line(&a));
        }
        a.states.get_mut("classic").unwrap().check = waits;
        // It is deleted once its own files are, also when the shared data could not be or that was stopped for good.
        // Stopped for another download, it goes on later.
        for (error, stopped, files_gone, deleted) in [("offline", false, false, false), ("offline", false, true, true), ("cancelled", true, true, true), ("cancelled", true, false, false), ("cancelled", false, true, false)] {
            a.cfg.games.insert("classic".into(), game("wow_classic", "w"));
            installed(if files_gone { &["wow"] } else { &["wow", "wow_classic"] });
            let mark = dir.join("w/wow_classic/.flavor.info");
            let _ = std::fs::remove_file(&mark);
            if !files_gone {
                std::fs::write(&mark, "Product Flavor!STRING:0\nwow_classic\n").unwrap();
            }
            a.states.remove("classic");
            a.start_now("classic", DownloadKind::Delete { keep: true, prefix: false, last: false });
            a.states.entry("classic".into()).or_default().updating = Some(Default::default());
            if stopped {
                a.pause("classic");
                assert!(!matches!(a.resume_kind("classic"), DownloadKind::Delete { .. }));
                a.start_all();
                assert!(a.cfg.queue.is_empty(), "only a new question starts it again");
            }
            tell(crate::controller::Msg::UpdateDone("classic".into(), Err(error.into())));
            a.drain();
            let case = (error, stopped, files_gone);
            let gone = matches!(a.states["classic"].check, Check::NotInstalled);
            assert_eq!((gone, a.error.take().is_some()), (deleted, error == "offline" || (stopped && !deleted)), "{case:?}");
            assert_eq!(a.cfg.queue.is_empty() && a.cfg.downloads.is_empty(), case != ("cancelled", false, true), "{case:?}");
        }
        // The last version has no data folder left that a repair could use.
        installed(&["wow_classic"]);
        std::fs::write(dir.join("w/wow_classic/.flavor.info"), "Product Flavor!STRING:0\nwow_classic\n").unwrap();
        for (last, says) in [(true, "install it anew"), (false, "repair the game")] {
            a.start_now("classic", DownloadKind::Delete { keep: true, prefix: false, last });
            a.states.entry("classic".into()).or_default().updating = Some(Default::default());
            a.pause("classic");
            tell(crate::controller::Msg::UpdateDone("classic".into(), Err("cancelled".into())));
            a.drain();
            assert!(a.error.take().is_some_and(|e| e.contains(says)), "{says}");
        }
        // A check that began before the deletion does not bring the game back; one that finds it installed does.
        for there in [false, true] {
            installed(if there { &["wow_classic"] } else { &["wow"] });
            std::fs::rename(dir.join("w/wow_classic"), dir.join("away")).unwrap();
            a.states.entry("classic".into()).or_default().check = Check::NotInstalled;
            let old = bnet_core::update::Status { local_version: "1".into(), remote_version: "2".into(), up_to_date: false };
            tell(crate::controller::Msg::Status("classic".into(), Ok(old), String::new()));
            a.drain();
            assert_eq!(matches!(a.states["classic"].check, Check::Done(_)), there);
            std::fs::rename(dir.join("away"), dir.join("w/wow_classic")).unwrap();
        }
        a.pause("classic");
        a.cfg.downloads.clear();
        // Removed while it is being deleted, it still says that not all is gone.
        a.start_now("classic", DownloadKind::Delete { keep: true, prefix: false, last: true });
        a.states.entry("classic".into()).or_default().updating = Some(Default::default());
        a.remove_game("classic");
        assert!(a.error.take().is_some_and(|e| e.contains("The deletion was stopped")));
        a.remove_game("classic");
        assert!(a.error.is_none());
        // Only a prefix the launcher made goes, and only when no other game uses it and the game itself is not in it.
        let ours = std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join(".local/share/bnet-client/prefixes/x");
        a.cfg.games.get_mut("ow").unwrap().prefix = Some(dir.join("lutris"));
        assert_eq!(a.own_prefix("ow"), None);
        a.cfg.games.get_mut("ow").unwrap().prefix = Some(ours.clone());
        assert_eq!(a.own_prefix("ow"), Some(ours.clone()));
        // The saves of a game that was removed may be in it, and new games may get it.
        let saved = |p: &std::path::PathBuf| bnet_core::config::GameSettings { prefix: Some(p.clone()), ..Default::default() };
        let family = bnet_core::catalog::family_id(&a.cfg.games["ow"].product).to_string();
        a.cfg.game_settings.insert(family, saved(&ours));
        assert_eq!(a.own_prefix("ow"), Some(ours.clone()), "its own");
        a.cfg.game_settings.insert("w3".into(), saved(&ours));
        assert_eq!(a.own_prefix("ow"), None);
        a.cfg.game_settings.remove("w3");
        let before = a.cfg.settings.prefix.replace(ours.clone());
        assert_eq!(a.own_prefix("ow"), None);
        a.cfg.settings.prefix = before;
        let made = ours.parent().unwrap().parent().unwrap();
        for other in [made.to_path_buf(), made.join("prefixes"), made.join("prefixes/.."), made.join("../x")] {
            a.cfg.games.get_mut("ow").unwrap().prefix = Some(other.clone());
            assert_eq!(a.own_prefix("ow"), None, "{}", other.display());
        }
        a.cfg.games.get_mut("ow").unwrap().prefix = Some(ours.clone());
        a.cfg.games.get_mut("ow").unwrap().root = ours.join("drive_c/ow");
        assert_eq!(a.own_prefix("ow"), None);
        a.cfg.games.get_mut("ow").unwrap().root = dir.join("o");
        a.cfg.games.get_mut("wow").unwrap().prefix = Some(ours);
        assert_eq!(a.own_prefix("ow"), None);
        drop(a);
        // With the mouse: only the left button drags, and letting go of any button ends it.
        {
            use slint::platform::{PointerEventButton as B, WindowEvent as E};
            w.window().set_size(slint::PhysicalSize::new(1280, 900));
            let at = |x: f32| slint::LogicalPosition::new(300. + x, 400.);
            let press = |button, x| {
                w.window().dispatch_event(E::PointerMoved { position: at(x) });
                w.window().dispatch_event(E::PointerPressed { position: at(x), button });
            };
            let release = |button, x| w.window().dispatch_event(E::PointerReleased { position: at(x), button });
            let drag = |button, to| {
                press(button, 0.);
                w.window().dispatch_event(E::PointerMoved { position: at(to / 2.) });
                w.window().dispatch_event(E::PointerMoved { position: at(to) });
            };
            let next = 210.; // the card beside it
            let moves = |act: &dyn Fn()| {
                // A click opened the game, or the dialog to install it, over the library; that fades out.
                w.set_add_open(false);
                w.set_nav_page(0);
                w.invoke_select_game("".into());
                while w.get_overlay_open() {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    slint::platform::update_timers_and_animations();
                }
                let before = shown();
                act();
                shown() != before
            };
            assert!(moves(&|| { drag(B::Left, next); release(B::Left, next); }));
            assert!(!moves(&|| { drag(B::Left, 4.); release(B::Left, 4.); }), "a click with a shaking hand");
            assert!(!moves(&|| { drag(B::Right, next); release(B::Right, next); press(B::Left, 0.); release(B::Left, 0.); }));
            assert!(moves(&|| { drag(B::Left, next); press(B::Right, next); release(B::Right, next); }));
            assert!(!moves(&|| { release(B::Left, next); press(B::Left, 0.); release(B::Left, 0.); }), "it has ended");

            // Down a row and back up.
            let to = |y: f32| w.window().dispatch_event(E::PointerMoved { position: slint::LogicalPosition::new(300., 400. + y) });
            let up = |y: f32| w.window().dispatch_event(E::PointerReleased { position: slint::LogicalPosition::new(300., 400. + y), button: B::Left });
            let before = shown();
            assert!(moves(&|| { press(B::Left, 0.); to(200.); to(320.); up(320.); }));
            let first = (0..before.len()).find(|i| shown()[*i] != before[*i]).unwrap();
            let columns = shown().iter().position(|p| *p == before[first]).unwrap() - first;
            assert!(columns > 1, "it went to the row below");

            // The same in the strip of the favorites, where the right button has a menu.
            let game = |product: &str| bnet_core::config::Game { product: product.into(), ..crate::controller::account_game("eu".into()) };
            app.borrow_mut().cfg.games.extend([("one".to_string(), game("pro")), ("two".to_string(), game("w3"))]);
            w.invoke_toggle_favorite("one".into());
            w.invoke_toggle_favorite("two".into());
            assert!(!moves(&|| {}));
            let fav = |e: fn(slint::LogicalPosition, B) -> E, button, x: f32, y: f32| w.window().dispatch_event(e(slint::LogicalPosition::new(x, y), button));
            let (down, up): (fn(_, _) -> _, fn(_, _) -> _) = (|position, button| E::PointerPressed { position, button }, |position, button| E::PointerReleased { position, button });
            let hover: fn(_, _) -> _ = |position, _| E::PointerMoved { position };
            let menu = w.global::<crate::Menu>();
            let menu_at = |x, y| {
                menu.set_arg("".into());
                fav(hover, B::Right, x, y);
                fav(down, B::Right, x, y);
                fav(up, B::Right, x, y);
                if menu.get_open() {
                    menu.set_open(false);
                    // It covers the window until it has faded out.
                    for _ in 0..12 {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        slint::platform::update_timers_and_animations();
                    }
                }
                menu.get_arg()
            };
            let (x, y) = (0..60).flat_map(|x| [60., 80., 100., 120.].map(|y| (x as f32 * 10., y))).find(|(x, y)| menu_at(*x, *y) == "one").expect("the first favorite");
            let order = || w.get_favorites().iter().map(|f| f.name.to_string()).collect::<Vec<_>>();
            assert_eq!(order(), ["one", "two"]);
            fav(hover, B::Left, x, y);
            fav(down, B::Left, x, y);
            fav(hover, B::Left, x + 30., y);
            fav(hover, B::Left, x + 58., y);
            assert_eq!(menu_at(x + 58., y), "", "no menu for the one that moved in there");
            assert_eq!(order(), ["two", "one"]);
        }
        // The button on a game's card: the version played last, as its main button would, and grey while the game is busy.
        {
            use slint::platform::{PointerEventButton, WindowEvent as E};
            // Closing looks for programs by the name of this folder: no real game's.
            let root = |product: &str| dir.join(format!("no-such-{}", bnet_core::catalog::family_id(product)));
            let game = |product: &str| bnet_core::config::Game { product: product.into(), root: root(product), ..crate::controller::account_game("eu".into()) };
            let done = |up_to_date| Check::Done(bnet_core::update::Status { local_version: "1".into(), remote_version: "2".into(), up_to_date });
            let set = |name: &str, check| app.borrow_mut().states.entry(name.into()).or_default().check = check;
            let kept = std::mem::take(&mut app.borrow_mut().cfg.games);
            app.borrow_mut().cfg.games.extend([("live".to_string(), game("wow")), ("era".to_string(), game("wow_classic_era")), ("quick".to_string(), game("w3"))]);
            set("live", done(true));
            set("era", done(true));
            set("quick", Check::NotInstalled);
            let quick = |family: &str| {
                w.invoke_set_lib_filter(3);
                let row = w.get_library().iter().find(|r| bnet_core::catalog::family_id(&r.product) == family).unwrap();
                (row.quick.to_string(), row.quick_name.to_string(), row.quick_on)
            };
            let grey = |family: &str, label: &str| assert_eq!((quick(family).0.as_str(), quick(family).2), (label, false));
            // What the second click would do, and to which version.
            let close = || {
                w.invoke_set_lib_filter(3);
                let row = w.get_library().iter().find(|r| bnet_core::catalog::family_id(&r.product) == "wow").unwrap();
                (row.quick_close.to_string(), row.quick_name.to_string())
            };
            let own = || crate::controller::GameCopy { started_as: Some(bnet_core::launch::NO_ACCOUNT.into()), ..Default::default() };
            let state = |name: &str, running, stopping| {
                let mut a = app.borrow_mut();
                let st = a.states.get_mut(name).unwrap();
                st.switched = None;
                st.copies = if running { vec![crate::controller::GameCopy { stopping, ..own() }] } else { vec![] };
            };
            let title = |n: &str| game_title(&app.borrow(), n, &app.borrow().cfg.games[n].product);
            assert_eq!(close().0, "");
            assert_eq!(quick("wow"), ("Play Retail".into(), "live".into(), true));
            app.borrow_mut().play("era");
            grey("wow", "Game running");
            // A second start, for a click on a button that has not heard of the first, is none.
            app.borrow_mut().cfg.settings.last_played.clear();
            app.borrow_mut().play("era");
            assert!(app.borrow().cfg.settings.last_played.is_empty());
            let saved = bnet_core::config::Config::load(&bnet_core::config::config_path()).unwrap().settings.last_played;
            assert_eq!(saved.get("wow").map(String::as_str), Some("era"));
            app.borrow_mut().cfg.settings.last_played = saved;
            assert_eq!(close(), ("Close Game".into(), "era".into()));
            // Of two it says which one: the last one started, then the one that is left.
            state("live", true, false);
            assert_eq!(close(), ("Close Classic Era".into(), "era".into()));
            state("era", true, true);
            grey("wow", "Game running");
            assert_eq!(close(), ("Close Retail".into(), "live".into()));
            state("live", true, true);
            grey("wow", "Closing...");
            assert_eq!(close().0, "");
            state("live", false, false);
            state("era", false, false);
            assert_eq!(quick("wow"), ("Play Classic Era".into(), "era".into(), true));
            set("era", done(false));
            assert_eq!(quick("wow").0, "Update Classic Era");
            app.borrow_mut().cfg.queue.push("live".into());
            grey("wow", "Queued");
            app.borrow_mut().cfg.queue.clear();
            app.borrow_mut().states.get_mut("live").unwrap().updating = Some(Default::default());
            grey("wow", "Updating");
            app.borrow_mut().states.get_mut("live").unwrap().updating = None;
            set("era", Check::NotInstalled);
            assert_eq!(quick("wow"), ("Play".into(), "live".into(), true), "the one played last is gone");
            app.borrow_mut().states.get_mut("live").unwrap().copies = vec![own()];
            grey("wow", "Game running");
            // Beside one that something else started it can be started once more.
            let running = || {
                w.invoke_set_lib_filter(3);
                w.get_library().iter().find(|r| bnet_core::catalog::family_id(&r.product) == "wow").unwrap().quick_running.to_string()
            };
            assert_eq!(running(), "");
            app.borrow_mut().states.get_mut("live").unwrap().copies = vec![Default::default()];
            assert_eq!((quick("wow"), running(), close()), (("Play".into(), "live".into(), true), "Game running".into(), ("Close Game".into(), "live".into())));
            app.borrow_mut().cfg.queue.push("live".into());
            assert_eq!((quick("wow"), running(), close()), (("Game running".into(), "live".into(), false), "".into(), ("Close Game".into(), "live".into())));
            app.borrow_mut().cfg.queue.clear();
            app.borrow_mut().states.get_mut("live").unwrap().copies = vec![own()];
            assert_eq!(quick("w3"), ("Install".into(), "quick".into(), true));
            // Without one that is set up it is an install, unless Blizzard does not offer the game now.
            assert_eq!(quick("pro"), ("Install".into(), "".into(), true));
            app.borrow_mut().cfg.settings.unavailable.insert("pro".into());
            grey("pro", "Install");
            app.borrow_mut().cfg.settings.unavailable.insert("w3".into());
            grey("w3", "Install");
            ["pro", "w3"].iter().for_each(|p| assert!(app.borrow_mut().cfg.settings.unavailable.remove(*p)));

            // With the mouse: it opens the install dialog, not the game's page.
            w.set_nav_page(0);
            w.invoke_select_game("".into());
            w.invoke_lib_search_changed(title("quick").into());
            assert_eq!(w.get_library().iter().count(), 1);
            let settle = || {
                for _ in 0..12 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    slint::platform::update_timers_and_animations();
                }
            };
            settle();
            let click = |y: i32| {
                let (position, button) = (slint::LogicalPosition::new(60., y as f32), PointerEventButton::Left);
                for e in [E::PointerMoved { position }, E::PointerPressed { position, button }, E::PointerReleased { position, button }] {
                    w.window().dispatch_event(e);
                }
            };
            // Down the card, whose picture opens the page, to the button at its lower end.
            let mut pages = 0;
            let spot = (340..700).step_by(20).find(|y| {
                click(*y);
                if w.get_selected() >= 0 {
                    pages += 1;
                    w.invoke_select_game("".into());
                    settle();
                }
                w.get_add_open()
            });
            let spot = spot.expect("the button is on the card");
            assert!(pages > 0);
            // It started meanwhile, under the mouse: the second click of a double click does not open the page.
            w.set_add_open(false);
            while w.get_overlay_open() {
                settle();
            }
            settle();
            // The first move onto the card shows the button, the next one is on it.
            for x in [60., 61.] {
                w.window().dispatch_event(E::PointerMoved { position: slint::LogicalPosition::new(x, spot as f32) });
            }
            app.borrow_mut().states.get_mut("quick").unwrap().copies = vec![own()];
            w.invoke_set_lib_filter(3);
            click(spot);
            assert_eq!((w.get_add_open(), w.get_selected()), (false, -1));
            // Nor at the end of a longer label than the one that comes with the start.
            w.invoke_lib_search_changed("world of warcraft".into());
            state("live", false, false);
            state("era", false, false);
            set("era", done(true));
            assert_eq!(quick("wow").0, "Play Classic Era");
            let click = |x: i32| {
                let (position, button) = (slint::LogicalPosition::new(x as f32, spot as f32), PointerEventButton::Left);
                for e in [E::PointerMoved { position }, E::PointerMoved { position }, E::PointerPressed { position, button }, E::PointerReleased { position, button }] {
                    w.window().dispatch_event(e);
                }
            };
            let end = (60..170).rev().step_by(4).find(|x| {
                click(*x);
                if w.get_selected() >= 0 {
                    w.invoke_select_game("".into());
                    settle();
                }
                !app.borrow().states["era"].copies.is_empty()
            });
            let end = end.expect("the button is on the card");
            let stopping = || app.borrow().states["era"].copies.iter().any(|c| c.stopping);
            // Longer than between the clicks of a double click.
            let pause = || std::thread::sleep(std::time::Duration::from_millis(550));
            pause();
            state("era", false, false);
            assert_eq!(quick("wow").0, "Play Classic Era");
            let first = std::time::Instant::now();
            click(end);
            click(end);
            // On a slow machine they are two single clicks.
            let double = first.elapsed() < std::time::Duration::from_millis(500);
            grey("wow", "Game running");
            assert_eq!(w.get_selected(), -1);
            pause();
            click(end);
            assert!(!stopping() || !double, "the double click that started it did not ask");
            // The second click has to be the next one: not after the mouse was elsewhere.
            let away = || {
                w.window().dispatch_event(E::PointerMoved { position: slint::LogicalPosition::new(60., spot as f32 - 100.) });
                settle();
            };
            away();
            state("era", true, false);
            grey("wow", "Game running");
            click(60);
            assert!(!stopping());
            click(60);
            assert!(stopping());
            grey("wow", "Closing...");
            click(60);
            assert_eq!(w.get_selected(), -1);
            // Hidden to the tray in between: the mouse is gone.
            pause();
            state("era", true, false);
            grey("wow", "Game running");
            click(60);
            hide_window(w.window());
            settle();
            pause();
            state("era", true, false);
            grey("wow", "Game running");
            click(60);
            assert!(!stopping());
            // The game has ended by the second click, which does not start it again; the next one does.
            pause();
            state("era", false, false);
            assert_eq!(quick("wow").0, "Play Classic Era");
            click(60);
            assert!(app.borrow().states["era"].copies.is_empty());
            click(60);
            assert!(!app.borrow().states["era"].copies.is_empty());
            // Another game is under the mouse by then, after a search: its button works at once.
            pause();
            grey("wow", "Game running");
            click(60);
            state("quick", false, false);
            w.invoke_lib_search_changed(title("quick").into());
            settle();
            click(60);
            assert!(w.get_add_open());
            w.set_add_open(false);
            while w.get_overlay_open() {
                settle();
            }
            w.invoke_lib_search_changed("world of warcraft".into());
            settle();
            // A start from the tray shows at once.
            state("era", false, false);
            let (tray, rx) = std::sync::mpsc::channel();
            app.borrow_mut().tray_rx = rx;
            assert!(!app.borrow_mut().poll_tray());
            tray.send(crate::tray::TrayEvent::Play("era".into())).unwrap();
            assert!(app.borrow_mut().poll_tray() && !app.borrow().states["era"].copies.is_empty());
            // Another version runs by the second click: that one is asked about first.
            pause();
            grey("wow", "Game running");
            click(60);
            pause();
            state("era", false, false);
            state("live", true, false);
            grey("wow", "Game running");
            click(60);
            assert!(!app.borrow().states["live"].copies.iter().any(|c| c.stopping));
            click(60);
            assert!(app.borrow().states["live"].copies.iter().any(|c| c.stopping));
            // It had not started yet, so there was nothing to close: it can still be closed once it has.
            for _ in 0..100 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                app.borrow_mut().drain();
                if !app.borrow().states["live"].copies.iter().any(|c| c.stopping) {
                    break;
                }
            }
            assert_eq!((!app.borrow().states["live"].copies.is_empty(), app.borrow().states["live"].copies.iter().any(|c| c.stopping)), (true, false));
            state("live", false, false);
            state("era", true, false);
            // Once the mouse was elsewhere, the button is as short as its label again.
            away();
            // The start failed meanwhile, as there is no such game.
            state("era", true, false);
            grey("wow", "Game running");
            click(end);
            assert!(w.get_selected() >= 0, "beside the button");
            w.invoke_select_game("".into());
            settle();
            // One that something else started has two buttons: the upper one closes it, the lower one starts it once more.
            let found = || {
                pause();
                state("era", false, false);
                app.borrow_mut().states.get_mut("era").unwrap().copies = vec![Default::default()];
                assert_eq!((quick("wow"), running()), (("Play Classic Era".into(), "era".into(), true), "Game running".into()));
            };
            let upper = || {
                let (position, button) = (slint::LogicalPosition::new(60., spot as f32 - 34.), PointerEventButton::Left);
                for e in [E::PointerMoved { position }, E::PointerMoved { position }, E::PointerPressed { position, button }, E::PointerReleased { position, button }] {
                    w.window().dispatch_event(e);
                }
            };
            found();
            upper();
            assert!(!stopping());
            upper();
            assert!(stopping() && app.borrow().states["era"].copies.len() == 1);
            found();
            click(60);
            assert!(!stopping() && app.borrow().copy("era").is_some() && app.borrow().outside("era").is_some());
            assert_eq!(running(), "");
            click(60);
            assert_eq!(w.get_selected(), -1, "the second click of a double click");
            w.invoke_lib_search_changed("".into());
            let mut a = app.borrow_mut();
            a.states.retain(|n, _| !["live", "era", "quick"].contains(&n.as_str()));
            a.cfg.settings.last_played.clear();
            a.cfg.games = kept;
        }
        // A game the stored order does not know comes last.
        let family = app.borrow().library_families()[0].clone();
        app.borrow_mut().cfg.settings.library_order.retain(|f| *f != family);
        assert_eq!(app.borrow().library_families().last(), Some(&family));

        // The list of games: words and Enter choose the first match, Enter alone nothing, and it opens at the chosen game.
        {
            use slint::platform::{Key, PointerEventButton, WindowEvent as E};
            w.window().set_size(slint::PhysicalSize::new(1280, 900));
            w.invoke_install_product("fenris".into());
            let chosen = w.get_inst_game();
            let click = |y: f32| {
                let (position, button) = (slint::LogicalPosition::new(640., y), PointerEventButton::Left);
                for e in [E::PointerMoved { position }, E::PointerPressed { position, button }, E::PointerReleased { position, button }] {
                    w.window().dispatch_event(e);
                }
            };
            let keys = |text: &str| {
                for c in text.chars() {
                    w.window().dispatch_event(E::KeyPressed { text: c.into() });
                    w.window().dispatch_event(E::KeyReleased { text: c.into() });
                }
            };
            let enter = char::from(Key::Return).to_string();
            let settle = || {
                for _ in 0..12 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    slint::platform::update_timers_and_animations();
                }
            };
            settle();
            // The field, then what is typed, then a click on a row that far below the field.
            let choose = |text: &str, row: Option<f32>| {
                click(256.);
                keys(text);
                if let Some(y) = row {
                    settle();
                    click(256. + y);
                }
                settle();
                w.get_inst_game().to_string()
            };
            assert_eq!(choose(&enter, None), chosen.as_str());
            assert_eq!(choose(&format!(" {enter}"), None), chosen.as_str());
            assert_eq!(choose(&format!("nope{enter}{}", char::from(Key::Escape)), None), chosen.as_str());
            assert_eq!(choose(&format!("warcraft iii{enter}"), None), "Warcraft III: Reforged");
            // The arrow keys go on from the first match, or from the chosen game, and stop at the ends.
            let (up, down) = (char::from(Key::UpArrow), char::from(Key::DownArrow));
            let found = super::games_named("warcraft iii", &Default::default());
            assert_eq!(choose(&format!("warcraft iii{down}{enter}"), None), found[1].as_str());
            assert_eq!(choose(&format!("warcraft iii{down}{up}{up}{enter}"), None), found[0].as_str());
            let place = |name: &str| bnet_core::catalog::CATALOG.iter().position(|e| e.name == name).unwrap();
            let from = place(&found[0]);
            click(256.);
            settle();
            keys(&format!("{down}{down}{up}{enter}"));
            settle();
            assert_eq!(place(&w.get_inst_game()), from + 1);
            let all = bnet_core::catalog::CATALOG;
            let last = all[all.len() - 1].name;
            assert_eq!(choose(&format!("{last}{enter}"), None), last);
            // The Wine prefix follows the game picked by name: a version of one that is set up uses the same.
            let wow = bnet_core::config::Game { prefix: Some("/shared".into()), ..crate::controller::account_game("eu".into()) };
            app.borrow_mut().cfg.games.insert("wow".into(), wow);
            assert_eq!(choose(&format!("world of warcraft classic{enter}"), None), "World of Warcraft Classic");
            assert_eq!((w.get_inst_prefix_fixed(), w.get_inst_prefix().as_str()), (true, "/shared"));
            assert_eq!(choose(&format!("{last}{enter}"), None), last);
            assert!(!w.get_inst_prefix_fixed());
            app.borrow_mut().cfg.games.clear();
            // The settings show where a game is: once for versions that share a folder.
            for (name, product, root) in [("wow", "wow", "/games/wow"), ("era", "wow_classic_era", "/games/wow"), ("ptr", "wowt", "/games/ptr"), ("d4", "fenris", "/games/d4")] {
                let game = bnet_core::config::Game { product: product.into(), root: root.into(), ..crate::controller::account_game("eu".into()) };
                app.borrow_mut().cfg.games.insert(name.into(), game);
            }
            app.borrow_mut().gs_open = Some("wow".into());
            load_family(&app.borrow(), &w);
            assert_eq!(w.get_gs_folders().iter().collect::<Vec<_>>(), ["/games/ptr", "/games/wow"]);
            app.borrow_mut().gs_open = None;
            app.borrow_mut().cfg.games.clear();
            let near = choose("", Some(200.));
            assert!(all.iter().position(|e| e.name == near).unwrap() > all.len() - 12, "{near}");
            choose(&format!("{last}{enter}"), None);
            assert_eq!(choose("warcraft iii", Some(84.)), "Warcraft III: Reforged", "the matches are in view");
            app.borrow_mut().add = None;
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
