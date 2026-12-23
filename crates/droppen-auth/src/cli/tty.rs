//! Terminal detection ([`stdin_is_a_terminal`]), stdin line reading
//! ([`read_line`]), and secret prompting ([`read_secret`]).

/// Whether standard input is a terminal, which a prompt for a secret needs.
#[cfg(unix)]
pub fn stdin_is_a_terminal() -> bool {
    // SAFETY: `isatty` only inspects a file descriptor and cannot fail unsafely.
    unsafe { libc::isatty(libc::STDIN_FILENO) == 1 }
}

/// Whether standard input is a terminal, which a prompt for a secret needs.
#[cfg(not(unix))]
pub fn stdin_is_a_terminal() -> bool {
    false
}

pub(super) fn read_line() -> std::io::Result<String> {
    use std::io::BufRead;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

/// Prompt and read a line with the terminal's echo switched off.
///
/// The terminal state is restored whatever happens to the read, including a
/// `^D` at the prompt: leaving a shell with `ECHO` off is the kind of damage a
/// password prompt has no business doing.
#[cfg(unix)]
pub fn read_secret(prompt: &str) -> std::io::Result<String> {
    use std::io::Write;

    // Echo off before the prompt shows: whatever is typed (or pasted) the
    // moment it appears must not be echoed. And back on however this ends —
    // a return, an error, or a signal that kills the process.
    let echo = EchoOff::new();
    print!("{prompt}");
    std::io::stdout().flush()?;
    let line = read_line();
    drop(echo);
    // The newline the user typed was not echoed, so the next output would
    // otherwise start on the prompt's line.
    println!();
    line
}

/// The terminal's echo, off for as long as this lives: put back when it is
/// dropped, and — through [`echo_restore`] — when SIGINT, SIGTERM or SIGHUP
/// ends the process first, which a drop never sees.
#[cfg(unix)]
struct EchoOff {
    original: Option<libc::termios>,
    _armed: Option<echo_restore::Armed>,
}

#[cfg(unix)]
impl EchoOff {
    fn new() -> Self {
        let original = echo_off();
        Self {
            original,
            _armed: original.map(echo_restore::arm),
        }
    }
}

#[cfg(unix)]
impl Drop for EchoOff {
    fn drop(&mut self) {
        if let Some(original) = self.original {
            // SAFETY: `original` came from `tcgetattr` on this same descriptor.
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &original) };
        }
        // `_armed` is dropped after this: the handlers stay until echo is back.
    }
}

/// A signal that kills the process while echo is off would leave the shell
/// that ran it with echo off too. While [`echo_restore::Armed`] lives, SIGINT, SIGTERM and
/// SIGHUP first put the terminal back, then end the process as they would
/// have (default action, raised again).
#[cfg(unix)]
mod echo_restore {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;

    const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

    /// The terminal as first found: what a signal puts back.
    static SAVED: OnceLock<libc::termios> = OnceLock::new();
    static ARMED: AtomicBool = AtomicBool::new(false);

    extern "C" fn put_back_and_die(sig: libc::c_int) {
        if ARMED.swap(false, Ordering::SeqCst) {
            if let Some(original) = SAVED.get() {
                // SAFETY: `tcsetattr` is async-signal-safe, and `original`
                // came from `tcgetattr` on this descriptor.
                unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, original) };
            }
        }
        // SAFETY: `signal` and `raise` are async-signal-safe: die of the
        // signal as if this handler had never been installed.
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
    }

    /// The handlers installed by [`arm`]; dropping it puts the previous ones back.
    pub(super) struct Armed {
        previous: [libc::sigaction; 3],
    }

    pub(super) fn arm(original: libc::termios) -> Armed {
        let _ = SAVED.set(original);
        ARMED.store(true, Ordering::SeqCst);
        // SAFETY: zeroed `sigaction`s are valid to fill in; each call is given
        // a handler of the plain `fn(c_int)` shape `sa_flags = 0` asks for.
        let mut previous: [libc::sigaction; 3] = unsafe { std::mem::zeroed() };
        for (signal, previous) in SIGNALS.iter().zip(previous.iter_mut()) {
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = put_back_and_die as extern "C" fn(libc::c_int) as libc::sighandler_t;
                libc::sigemptyset(&mut action.sa_mask);
                libc::sigaction(*signal, &action, previous);
                // A signal this process was started ignoring (`nohup`, a
                // shell's `trap '' INT`) stays ignored.
                if previous.sa_sigaction == libc::SIG_IGN {
                    libc::sigaction(*signal, previous, std::ptr::null_mut());
                }
            }
        }
        Armed { previous }
    }

    impl Drop for Armed {
        fn drop(&mut self) {
            ARMED.store(false, Ordering::SeqCst);
            for (signal, previous) in SIGNALS.iter().zip(self.previous.iter()) {
                // SAFETY: `previous` is what `sigaction` gave back for this signal.
                unsafe { libc::sigaction(*signal, previous, std::ptr::null_mut()) };
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn handler(signal: libc::c_int) -> libc::sighandler_t {
            // SAFETY: reading the current action into a zeroed struct.
            unsafe {
                let mut current: libc::sigaction = std::mem::zeroed();
                libc::sigaction(signal, std::ptr::null(), &mut current);
                current.sa_sigaction
            }
        }

        #[test]
        fn arming_puts_the_handlers_in_and_dropping_puts_the_previous_ones_back() {
            let ours = put_back_and_die as extern "C" fn(libc::c_int) as libc::sighandler_t;
            // What this process started with: a test run in the background
            // starts with SIGINT ignored, and that stays so.
            let before: Vec<_> = SIGNALS.iter().map(|s| handler(*s)).collect();
            // SAFETY: a zeroed termios is only stored, never applied here (the
            // handlers are not triggered).
            let armed = arm(unsafe { std::mem::zeroed() });
            for (signal, was) in SIGNALS.iter().zip(&before) {
                let expected = if *was == libc::SIG_IGN { libc::SIG_IGN } else { ours };
                assert_eq!(handler(*signal), expected, "signal {signal}");
            }
            assert!(ARMED.load(Ordering::SeqCst));
            drop(armed);
            assert!(!ARMED.load(Ordering::SeqCst));
            assert_eq!(SIGNALS.iter().map(|s| handler(*s)).collect::<Vec<_>>(), before);

            // An ignored signal stays ignored, and one that is not is taken,
            // whatever this process started with. One test, not two: signal
            // dispositions are the whole process's.
            // SAFETY: SIGHUP ignored and SIGTERM at its default for the length
            // of this check only.
            let (hup, term) = unsafe { (libc::signal(libc::SIGHUP, libc::SIG_IGN), libc::signal(libc::SIGTERM, libc::SIG_DFL)) };
            // SAFETY: as above.
            let armed = arm(unsafe { std::mem::zeroed() });
            assert_eq!(handler(libc::SIGHUP), libc::SIG_IGN, "an ignored signal stays ignored");
            assert_eq!(handler(libc::SIGTERM), ours);
            drop(armed);
            assert_eq!((handler(libc::SIGHUP), handler(libc::SIGTERM)), (libc::SIG_IGN, libc::SIG_DFL));
            // SAFETY: putting back what `signal` returned above.
            unsafe {
                libc::signal(libc::SIGHUP, hup);
                libc::signal(libc::SIGTERM, term);
            }
        }
    }
}

/// Prompt and read a line; without a unix terminal there is no echo to switch off.
#[cfg(not(unix))]
pub fn read_secret(prompt: &str) -> std::io::Result<String> {
    use std::io::Write;
    print!("{prompt}");
    std::io::stdout().flush()?;
    read_line()
}

/// Switch `ECHO` off, returning the settings to put back.
#[cfg(unix)]
fn echo_off() -> Option<libc::termios> {
    // SAFETY: a zeroed `termios` is a valid one to read into, and both calls are
    // given a descriptor this process owns.
    unsafe {
        let mut term: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(libc::STDIN_FILENO, &mut term) != 0 {
            return None;
        }
        let original = term;
        term.c_lflag &= !libc::ECHO;
        if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &term) != 0 {
            return None;
        }
        Some(original)
    }
}
