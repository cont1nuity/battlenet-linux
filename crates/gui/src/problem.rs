//! Turns technical errors into words for the window; the full error goes to the log.

/// Ends every message whose details are only in the logs; the window offers "Show logs" with it.
pub(crate) const LOG_HINT: &str = "The logs have the details.";

pub(crate) const UNKNOWN: &str = "Something unexpected happened.";

/// Errors that already say what to do, kept as they are.
const CLEAR: &[&str] = &[
    "close the game first",
    "the game is running",
    "not enough space in ",
    "this game is not available in ",
    "choose at least one part of the game",
    "the install has to finish first",
    "is already installed in ",
    "belongs to another version of the game",
    "cannot read this game's list of files yet",
    "looking up accounts is not supported",
    "the service does not allow",
    "bnet-client is working in ",
    "and install it again from there",
    "the game is not installed",
    "another game or program is installed in it",
    "unmount it first",
    "account could not be set while the game runs",
];

/// What errors contain (in lower case), and what they mean for the user. The first match counts: the token helper's
/// error carries lines of its log, which can hold any of the other words.
const CAUSES: &[(&[&str], &str)] = &[
    (&["has no token helper"], "This build of the launcher cannot log games in. Use the official release."),
    (&["token helper"], "The login helper did not work inside the game's Wine prefix. Try again."),
    (&["security check"], "Blizzard asks for a security check. Log in again and finish it."),
    (&["no space left", "disk quota exceeded"], "The disk is full. Free some space and try again."),
    (&["input/output error", "transport endpoint"], "The drive does not respond. Check that it is connected, then try again."),
    (&["permission denied", "read-only file system"], "The launcher is not allowed to use a file or folder it needs. Check the permissions."),
    (&[".build.info", "opening the game folder"], "The game was not found in this folder. Check the folder, and that its drive is connected."),
    (&["no proton runtime", "proton runtime '"], "Proton was not found. Install it, or choose another Proton runtime in the settings."),
    (&["no game executable"], "The game's program was not found. Try \"Scan and Repair\"."),
    (&["no prefix configured"], "The game has no Wine prefix. Choose one in its settings."),
    (
        &["not logged in", "no login saved", "login cannot be read", "login has expired", "login may have expired", "refused the saved login", "no account number", "different account"],
        "Your login is missing or no longer valid. Log in again.",
    ),
    (&["not a battle.net login token"], "This is not the address from the browser. Copy the whole address and paste it again."),
    (&["which blizzard's key ring"], "Blizzard has locked part of this game. It may not be released yet, or your account does not own it."),
    (&["no version for "], "Blizzard does not offer this game in this region."),
    (&["the service closed the connection"], "Blizzard ended the connection."),
    (
        &[
            "network error",
            "error sending request",
            "error decoding response",
            "dns error",
            "connecting to ",
            "tls handshake",
            "connection refused",
            "connection reset",
            "connection to the service closed",
            "sending to the service",
            "not connected",
            "took too long",
            "timed out",
        ],
        "The server could not be reached. Check your internet connection and try again.",
    ),
    (&["(status ", "http ", "the service refused"], "The server refused the request. Try again later."),
    (&["install path too long"], "The path of the install folder is too long. Choose a shorter one."),
    (&["inconsistent storage", "corrupt data", "archive is truncated"], "The game's files are damaged or missing. Check that the drive is connected, then try \"Scan and Repair\". If that does not help, delete the game and all its versions in this folder, and install it again."),
    (&["mismatch", "does not match its"], "Some of the downloaded data was damaged. Try again."),
];

/// `what` went wrong and what to do about it, for the window. `detail` is the full technical error.
pub(crate) fn plain(what: &str, detail: &str) -> String {
    let lower = detail.to_lowercase();
    if CLEAR.iter().any(|c| lower.contains(c)) {
        return format!("{what}. {}.", capital(detail.trim_end_matches('.')));
    }
    let cause = CAUSES.iter().find(|(words, _)| words.iter().any(|w| lower.contains(w))).map_or(UNKNOWN, |(_, c)| c);
    format!("{what}. {cause} {LOG_HINT}")
}

/// An error from chat; those with a status name what failed. The chat log has it already.
pub(crate) fn chat(detail: &str) -> String {
    let what = detail.split_once(" (status ").map_or("Something in chat did not work".into(), |(what, _)| capital(what));
    plain(&what, detail)
}

/// Like `plain`, and writes the full error to the launcher's log.
pub(crate) fn explain(what: &str, detail: &str) -> String {
    bnet_core::login::note_launcher(&format!("{what}: {detail}"));
    plain(what, detail)
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().to_string()).unwrap_or_default() + c.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_put_in_plain_words() {
        let t = plain("The game could not be started", "token helper timed out: err:ntdll 0x7f | permission denied | (status 3)");
        assert_eq!(t, format!("The game could not be started. The login helper did not work inside the game's Wine prefix. Try again. {LOG_HINT}"));
        // What we wrote for the user already stays, without a pointer to logs that add nothing.
        let t = plain("The install cannot start", "not enough space in /games: 90.0 GiB needed, 12.5 GiB free");
        assert_eq!(t, "The install cannot start. Not enough space in /games: 90.0 GiB needed, 12.5 GiB free.");
        assert_eq!(chat("opening chat failed (status 3)"), format!("Opening chat failed. The server refused the request. Try again later. {LOG_HINT}"));
        // Anything unknown shows nothing technical.
        let t = plain("Download failed", "varint too long");
        assert_eq!(t, format!("Download failed. Something unexpected happened. {LOG_HINT}"));
        for (detail, part) in [
            ("network error: error sending request for url (http://eu.patch.battle.net/x)", "internet connection"),
            ("HTTP 503 from http://cdn/x", "refused"),
            ("I/O error: No space left on device (os error 28)", "disk is full"),
            ("encrypted with key 00FF, which Blizzard's key ring for this game does not hold", "locked"),
            ("the service refused the login (status 3); the saved login may have expired", "Log in again"),
            ("this launcher cannot read this game's list of files yet", "cannot read this game's list"),
            ("this build has no token helper (x86_64-w64-mingw32-gcc was missing when it was compiled)", "official release"),
            ("the security check was not completed: the window was closed", "finish it"),
            ("connecting to eu.actual.battle.net: No route to host (os error 113)", "internet connection"),
            ("Transport endpoint is not connected (os error 107)", "Check that it is connected"),
            ("I/O error: Input/output error (os error 5)", "Check that it is connected"),
            ("reading /games/x/.build.info: No such file or directory (os error 2)", "drive is connected"),
            ("the service refused the saved login (status 3)", "Log in again"),
            ("the sign-in took too long", "internet connection"),
            ("inconsistent storage: read shmem: No such file or directory (os error 2)", "Check that the drive is connected"),
            ("inconsistent storage: install path too long for shmem", "Choose a shorter one"),
            ("the saved login cannot be read: that is not a Battle.net login token", "Log in again"),
            ("that is not a Battle.net login token", "paste it again"),
            ("the service closed the connection: maintenance", "Blizzard ended the connection"),
            ("opening the game folder /games/x: No such file or directory (os error 2)", "drive is connected"),
            ("starting the game: Permission denied (os error 13)", "not allowed to use"),
            ("/x/y is mounted from another place; unmount it first", "unmount it first"),
            ("another launcher or bnet-client is working in /games/x, wait until it is done", "wait until it is done"),
            ("choose at least one language: remove it from the launcher and install it again from there", "install it again from there"),
            ("another game or program is installed in it", "Another game or program"),
            ("the game is not installed", "The game is not installed"),
        ] {
            assert!(plain("x", detail).contains(part), "{detail}");
        }
    }
}
