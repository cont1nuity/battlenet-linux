//! One launcher at a time: a second start asks the running one to show its window and exits.
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

fn socket_path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(crate::controller::state_dir).join("bnet-client.sock")
}

pub(crate) enum Claim {
    /// Another launcher is running (and has been told to show itself, unless the start was a quiet one).
    Running,
    /// This one is the launcher; the listener (when it could be made) takes the next start's request.
    Mine(Option<UnixListener>),
}

pub(crate) fn claim(show: bool) -> Claim {
    let path = socket_path();
    if let Ok(mut other) = UnixStream::connect(&path) {
        // The login start-up must not pop up the window of a launcher that is already there.
        if show {
            let _ = other.write_all(b"show\n");
        }
        return Claim::Running;
    }
    // Nobody answers: the file is left over from a launcher that did not clean up.
    let _ = std::fs::remove_file(&path);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    Claim::Mine(UnixListener::bind(&path).ok())
}

/// Calls `on_show` for every later start of the launcher, on its own thread.
pub(crate) fn serve(listener: UnixListener, on_show: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            let mut buf = [0u8; 16];
            // A quiet start connects and says nothing.
            if conn.read(&mut buf).is_ok_and(|n| n > 0) {
                on_show();
            }
        }
    });
}

pub(crate) fn release() {
    let _ = std::fs::remove_file(socket_path());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_claim_reaches_the_first() {
        let dir = std::env::temp_dir().join(format!("bnet-client-instance-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: this is the only test touching the environment.
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", &dir) };
        let Claim::Mine(Some(listener)) = claim(true) else { panic!("the first start owns the launcher") };
        let (tx, rx) = std::sync::mpsc::channel();
        serve(listener, move || {
            let _ = tx.send(());
        });
        assert!(matches!(claim(false), Claim::Running));
        assert!(rx.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "a quiet start leaves the window alone");
        assert!(matches!(claim(true), Claim::Running));
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("the running launcher was asked to show itself");
        // A leftover socket file with nobody behind it does not block a start.
        release();
        std::fs::write(socket_path(), b"").unwrap();
        assert!(matches!(claim(true), Claim::Mine(Some(_))));
        let _ = std::fs::remove_dir_all(dir);
    }
}
