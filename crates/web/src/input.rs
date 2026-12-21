//! The launcher's mouse and keyboard, as one-line commands, turned into WPE events.
use wpe_platform::{Event, EventType, InputSource, Modifiers, View, ViewExt};

#[derive(Debug, PartialEq)]
pub enum Cmd {
    /// The page area in logical pixels and the display scale.
    Size(i32, i32, f64),
    Go(String),
    Back,
    Forward,
    Reload,
    Button { down: bool, x: f64, y: f64, button: u32, state: u32 },
    Motion { x: f64, y: f64, state: u32 },
    Scroll { x: f64, y: f64, dx: f64, dy: f64, state: u32 },
    Key { down: bool, keyval: u32, state: u32 },
    Focus(bool),
    Visible(bool),
    /// A new login ticket for the next sign-in.
    Ticket(String),
    Quit,
}

pub fn parse(line: &str) -> Option<Cmd> {
    let mut p = line.split_whitespace();
    let f = |s: Option<&str>| s?.parse::<f64>().ok();
    let u = |s: Option<&str>| s?.parse::<u32>().ok();
    Some(match p.next()? {
        "size" => Cmd::Size(f(p.next())? as i32, f(p.next())? as i32, f(p.next()).unwrap_or(1.0)),
        "go" => Cmd::Go(line.strip_prefix("go ")?.trim().to_string()),
        "back" => Cmd::Back,
        "forward" => Cmd::Forward,
        "reload" => Cmd::Reload,
        "down" | "up" => Cmd::Button { down: line.starts_with("down"), x: f(p.next())?, y: f(p.next())?, button: u(p.next())?, state: u(p.next()).unwrap_or(0) },
        "move" => Cmd::Motion { x: f(p.next())?, y: f(p.next())?, state: u(p.next()).unwrap_or(0) },
        "scroll" => Cmd::Scroll { x: f(p.next())?, y: f(p.next())?, dx: f(p.next())?, dy: f(p.next())?, state: u(p.next()).unwrap_or(0) },
        "keydown" | "keyup" => Cmd::Key { down: line.starts_with("keydown"), keyval: u(p.next())?, state: u(p.next()).unwrap_or(0) },
        "focus" => Cmd::Focus(p.next()? == "1"),
        "visible" => Cmd::Visible(p.next()? == "1"),
        "ticket" => Cmd::Ticket(p.next()?.to_string()),
        "quit" => Cmd::Quit,
        _ => return None,
    })
}

/// GTK's keyboard modifier bits, as the launcher sends them, in WPE's. The mouse buttons are not taken from there: see `pressed`.
fn modifiers(state: u32) -> Modifiers {
    let mut m = Modifiers::empty();
    for (bit, to) in [(1, Modifiers::KEYBOARD_SHIFT), (4, Modifiers::KEYBOARD_CONTROL), (8, Modifiers::KEYBOARD_ALT), (64, Modifiers::KEYBOARD_META)] {
        if state & bit != 0 {
            m |= to;
        }
    }
    m
}

thread_local! {
    static PRESSED: std::cell::Cell<Modifiers> = const { std::cell::Cell::new(Modifiers::empty()) };
}

fn button_bit(button: u32) -> Modifiers {
    match button {
        1 => Modifiers::POINTER_BUTTON1,
        2 => Modifiers::POINTER_BUTTON2,
        3 => Modifiers::POINTER_BUTTON3,
        _ => Modifiers::empty(),
    }
}

/// What a pointer event carries: the keys held, and the buttons held once this event is done. A page tells a button
/// going up from a mouse moving by that set changing; with a stale one a release arrives as a move and `pointerup` never fires.
fn pointer_modifiers(state: u32, change: Option<(u32, bool)>) -> Modifiers {
    let mut held = PRESSED.get();
    if let Some((button, down)) = change {
        held.set(button_bit(button), down);
    }
    PRESSED.set(held);
    modifiers(state) | held
}

fn now_ms() -> u32 {
    (glib::monotonic_time() / 1000) as u32
}

/// Mouse wheels come as whole steps of 60 pixels (see the launcher); anything else is a touchpad's exact distance.
/// The launcher sends Slint's deltas, which are positive when the content moves down; WPE's are positive for up as well.
fn scroll_event(view: &View, x: f64, y: f64, dx: f64, dy: f64, state: u32) -> Event {
    let step = |d: f64| d != 0.0 && d.fract() == 0.0 && d % 60.0 == 0.0;
    let wheel = (dx == 0.0 || step(dx)) && (dy == 0.0 || step(dy));
    let (dx, dy) = if wheel { (dx / 60.0, dy / 60.0) } else { (dx, dy) };
    Event::scroll_new(view, InputSource::Mouse, now_ms(), pointer_modifiers(state, None), dx, dy, !wheel, false, x, y)
}

/// The hardware key code (evdev + 8, as xkb numbers them) of the keys that are not letters, which the launcher only knows by symbol.
fn keycode(keyval: u32) -> u32 {
    match keyval {
        0xff08 => 22,  // BackSpace
        0xff09 => 23,  // Tab
        0xff0d => 36,  // Return
        0xff1b => 9,   // Escape
        0xffff => 119, // Delete
        0xff50 => 110, // Home
        0xff51 => 113, // Left
        0xff52 => 111, // Up
        0xff53 => 114, // Right
        0xff54 => 116, // Down
        0xff55 => 112, // Page_Up
        0xff56 => 117, // Page_Down
        0xff57 => 115, // End
        0x20 => 65,    // space
        _ => 0,
    }
}

/// Delivers a mouse or keyboard command to the page. Anything else is not for the view.
pub fn deliver(view: &View, cmd: &Cmd) {
    let t = now_ms();
    match *cmd {
        Cmd::Motion { x, y, state } => view.event(&Event::pointer_move_new(EventType::PointerMove, view, InputSource::Mouse, t, pointer_modifiers(state, None), x, y, 0.0, 0.0)),
        Cmd::Button { down, x, y, button, state } => {
            let count = if down { view.compute_press_count(x, y, button, t) } else { 0 };
            let ty = if down { EventType::PointerDown } else { EventType::PointerUp };
            view.event(&Event::pointer_button_new(ty, view, InputSource::Mouse, t, pointer_modifiers(state, Some((button, down))), button, x, y, count));
        }
        Cmd::Scroll { x, y, dx, dy, state } => view.event(&scroll_event(view, x, y, dx, dy, state)),
        Cmd::Key { down, keyval, state } => {
            let ty = if down { EventType::KeyboardKeyDown } else { EventType::KeyboardKeyUp };
            view.event(&Event::keyboard_new(ty, view, InputSource::Keyboard, t, modifiers(state), keycode(keyval), keyval));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_read_from_lines() {
        assert_eq!(parse("size 800 500 1.5"), Some(Cmd::Size(800, 500, 1.5)));
        assert_eq!(parse("go https://a.example/x y"), Some(Cmd::Go("https://a.example/x y".into())));
        assert!(matches!(parse("down 10 20 1 0"), Some(Cmd::Button { down: true, button: 1, .. })));
        assert_eq!(parse("keyup 65 4"), Some(Cmd::Key { down: false, keyval: 65, state: 4 }));
        assert_eq!(parse("visible 0"), Some(Cmd::Visible(false)));
        assert!(parse("nonsense").is_none() && parse("move 1").is_none());
    }

    #[test]
    fn navigation_keys_have_hardware_codes() {
        assert_eq!((keycode(0xff56), keycode(0xff55), keycode(0x61)), (117, 112, 0));
    }

    #[test]
    fn launcher_modifier_bits_map_to_wpe_ones() {
        assert_eq!(modifiers(1 | 4), Modifiers::KEYBOARD_SHIFT | Modifiers::KEYBOARD_CONTROL);
        assert_eq!(modifiers(0), Modifiers::empty());
    }

    #[test]
    fn a_button_is_held_from_its_press_to_its_release() {
        // The launcher's own button bits are ignored: its release still says the button is down.
        assert_eq!(pointer_modifiers(256, None), Modifiers::empty());
        assert_eq!(pointer_modifiers(0, Some((1, true))), Modifiers::POINTER_BUTTON1);
        assert_eq!(pointer_modifiers(0, None), Modifiers::POINTER_BUTTON1, "a drag keeps the button down");
        assert_eq!(pointer_modifiers(256, Some((1, false))), Modifiers::empty());
    }
}
