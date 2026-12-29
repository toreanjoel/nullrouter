//! Ends nr when the drive it runs from is pulled out. A program is read from
//! its file as it runs, so with the drive gone nr can neither go on nor stop:
//! on macOS it would spin on whole processor cores, deaf to Ctrl-C. It can't
//! see to that itself, for the same reason, so the system's own shell does.

use std::path::Path;

/// Waits until nr ($1) ends or its file ($2) is gone, twice in a row so a
/// rebuild is not taken for it, then ends nr and leaves the full screen.
#[cfg(unix)]
const SCRIPT: &str = r#"trap '' INT
gone=0
while kill -0 "$1" 2>/dev/null; do
  if [ -e "$2" ]; then gone=0; else gone=$((gone+1)); fi
  if [ $gone -ge 2 ]; then
    kill -9 "$1"
    [ -t 1 ] && printf '\033[?1000l\033[?1006l\033[?2004l\033[?1049l\033[?25h\033[0m\033]111\007\033]110\007' && stty sane 2>/dev/null <&1
    printf '\nnr: the drive it ran from is gone, so it was stopped.\n'
    exit
  fi
  sleep 2
done"#;

/// Watches nr's file when it is on another drive than the user's home; on
/// the same one there is nothing to pull out.
#[cfg(unix)]
pub fn start(exe: &Path) {
    use std::thread;
    if !on_another_drive(exe) {
        return;
    }
    if let Ok(mut c) = command(std::process::id(), exe).spawn() {
        thread::spawn(move || c.wait());
    }
}

/// Whether p is on another drive than the user's home.
pub fn on_another_drive(p: &Path) -> bool {
    #[cfg(unix)]
    let drive = |p: &Path| std::fs::metadata(p).ok().map(|m| std::os::unix::fs::MetadataExt::dev(&m));
    #[cfg(windows)]
    let drive = |p: &Path| p.components().next().map(|c| c.as_os_str().to_ascii_lowercase());
    crate::util::user_home().and_then(|h| drive(&h)).is_some_and(|h| drive(p) != Some(h))
}

#[cfg(unix)]
fn command(pid: u32, exe: &Path) -> std::process::Command {
    let mut c = std::process::Command::new("/bin/sh");
    // In /, not on the drive, or it could not be ejected after nr ends.
    c.args(["-c", SCRIPT, "nr-watch", &pid.to_string()]).arg(exe).current_dir("/").stdin(std::process::Stdio::null());
    c
}

/// Windows ends a program that needs a part of its file it can no longer
/// read, but one that is idle could stay.
#[cfg(windows)]
pub fn start(exe: &Path) {
    use std::{thread, time::Duration};
    if !on_another_drive(exe) {
        return;
    }
    let exe = exe.to_path_buf();
    thread::spawn(move || {
        let mut gone = 0;
        while gone < 2 {
            gone = if exe.exists() { 0 } else { gone + 1 };
            thread::sleep(Duration::from_secs(2));
        }
        std::process::exit(1);
    });
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, process::Command, thread, time::Duration};

    #[test]
    fn ends_a_program_whose_file_is_gone() {
        let f = crate::util::temp("watch").join("nr");
        fs::write(&f, "").unwrap();
        let mut p = Command::new("sleep").arg("30").spawn().unwrap();
        let mut w = command(p.id(), &f).spawn().unwrap();
        thread::sleep(Duration::from_millis(2500));
        assert!(p.try_wait().unwrap().is_none(), "ended while its file was there");
        fs::remove_file(&f).unwrap();
        let ended = (0..80).any(|_| {
            thread::sleep(Duration::from_millis(100));
            p.try_wait().unwrap().is_some()
        });
        let _ = p.kill();
        let _ = w.wait();
        assert!(ended, "still running with its file gone");
    }
}
