//! Stopping: Ctrl-C stops the turn that is running; with none running it
//! leaves nr. Closing the terminal leaves too, and gives a borrowed key back.

use std::{
    cell::Cell,
    io,
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    thread,
    time::{Duration, Instant},
};

static BUSY: AtomicBool = AtomicBool::new(false);
static STOPPED: AtomicBool = AtomicBool::new(false);
static LEAVING: AtomicBool = AtomicBool::new(false);
/// Ctrl-C always leaves: the page has its own way to stop a turn.
pub static CTRL_C_LEAVES: AtomicBool = AtomicBool::new(false);
/// Waiting for a line on stdin, which nothing can interrupt.
pub static AT_STDIN: AtomicBool = AtomicBool::new(false);

thread_local!(static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) });

/// What a stopped call says.
pub const STOPPED_TEXT: &str = "stopped";

pub fn stopped() -> bool {
    STOPPED.load(SeqCst) || leaving()
}

pub fn leaving() -> bool {
    LEAVING.load(SeqCst)
}

/// An error once the turn was stopped, or the time set with within is over.
pub fn check() -> io::Result<()> {
    if stopped() {
        return Err(io::Error::other(STOPPED_TEXT));
    }
    if DEADLINE.get().is_some_and(|d| Instant::now() >= d) {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "no answer in time"));
    }
    Ok(())
}

/// Waits, but no longer than until the turn is stopped.
pub fn sleep(time: Duration) -> io::Result<()> {
    let end = Instant::now() + time;
    loop {
        check()?;
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        thread::sleep(left.min(Duration::from_millis(50)));
    }
}

/// Runs f as a turn: Ctrl-C stops it and not nr.
pub fn turn<T>(f: impl FnOnce() -> T) -> T {
    STOPPED.store(false, SeqCst);
    BUSY.store(true, SeqCst);
    let r = f();
    BUSY.store(false, SeqCst);
    STOPPED.store(false, SeqCst);
    r
}

/// Whether a turn is running, which can be stopped.
pub fn busy() -> bool {
    BUSY.load(SeqCst)
}

/// Stops the running turn; false when there is none.
pub fn interrupt() -> bool {
    let busy = BUSY.load(SeqCst);
    if busy {
        STOPPED.store(true, SeqCst);
    }
    busy
}

/// Runs f with most time for its calls.
pub fn within<T>(most: Duration, f: impl FnOnce() -> T) -> T {
    let was = DEADLINE.replace(Some(Instant::now() + most));
    let r = f();
    DEADLINE.set(was);
    r
}

fn ctrl_c() {
    if CTRL_C_LEAVES.load(SeqCst) || !interrupt() {
        LEAVING.store(true, SeqCst);
    }
}

/// Sets the handlers. They only set flags; nr then ends by itself, saving
/// the chat. If it does not in 3 seconds, a thread here runs cleanup and ends it.
pub fn watch(cleanup: impl Fn() + Send + 'static) {
    system::handle();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(100));
        if leaving() {
            let end = Instant::now() + Duration::from_secs(3);
            while Instant::now() < end && (BUSY.load(SeqCst) || !AT_STDIN.load(SeqCst)) {
                thread::sleep(Duration::from_millis(20));
            }
            cleanup();
            std::process::exit(130);
        }
    });
}

#[cfg(unix)]
mod system {
    extern "C" fn on(sig: libc::c_int) {
        if sig == libc::SIGINT {
            super::ctrl_c()
        } else {
            super::LEAVING.store(true, super::SeqCst)
        }
    }

    pub fn handle() {
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            unsafe { libc::signal(sig, on as extern "C" fn(libc::c_int) as libc::sighandler_t) };
        }
    }
}

#[cfg(windows)]
mod system {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(f: extern "system" fn(u32) -> i32, add: i32) -> i32;
    }

    extern "system" fn on(event: u32) -> i32 {
        if event < 2 {
            super::ctrl_c(); // Ctrl-C, Ctrl-Break
        } else {
            super::LEAVING.store(true, super::SeqCst); // closed: Windows ends nr once this returns
            std::thread::sleep(std::time::Duration::from_secs(4));
        }
        1
    }

    pub fn handle() {
        unsafe { SetConsoleCtrlHandler(on, 1) };
    }
}
