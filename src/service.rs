//! Keeps nr relay and nr share running after a log-out and a restart: as a
//! systemd service on Linux, by launchd on a Mac.

use crate::{
    ui::{yes, Ui},
    util,
};
use std::{fs::File, path::Path, thread, time::Duration};

type R<T> = Result<T, String>;

/// The mark that nr relay or nr share is running with this folder. What it
/// is doing stands in the same file, for a second one to show.
pub struct Running(File);

impl Running {
    /// Err has what the one already running last wrote.
    pub fn start(dir: &Path, what: &str) -> R<Result<Running, String>> {
        let path = dir.join(format!("{what}.lock"));
        match util::lock(&path) {
            Ok(Some(f)) => Ok(Ok(Running(f))),
            Ok(None) => Ok(Err(std::fs::read_to_string(&path).unwrap_or_default().trim_end().into())),
            Err(e) => Err(format!("{}: {e}", util::short(&path))),
        }
    }

    pub fn note(&mut self, text: &str) {
        use std::io::{Seek, Write};
        let f = &mut self.0;
        let _ = f.set_len(0).and_then(|_| f.rewind()).and_then(|_| f.write_all(text.as_bytes()));
    }
}

/// Asks whether to keep what running for good. It then does so by itself;
/// else the mark comes back, to run it here.
pub fn offer(ui: &dyn Ui, what: &str, dir: &Path, mark: Running) -> R<Option<Running>> {
    if !system::there() || !crate::plain::terminal() {
        return Ok(Some(mark));
    }
    if !yes(ui, "Keep it running in the background, also after a restart?", true)? {
        return Ok(Some(mark));
    }
    drop(mark);
    match add(ui, what, dir) {
        Ok(()) => Ok(None),
        Err(e) => {
            ui.say(&format!("  {e}\n  It runs here for now, while this window is open."));
            Ok(Some(Running::start(dir, what)?.map_err(|_| "it is running already")?))
        }
    }
}

pub fn add(ui: &dyn Ui, what: &str, dir: &Path) -> R<()> {
    let exe = crate::binary()?;
    if !system::installed(what) && Running::start(dir, what)?.is_err() {
        return Err(format!("nr {what} is running already, in another window or for another user: stop it there first"));
    }
    // Once it runs it writes here how it is doing.
    let note = dir.join(format!("{what}.lock"));
    let _ = std::fs::write(&note, "");
    system::add(ui, what, &exe, dir)?;
    for _ in 0..100 {
        if std::fs::metadata(&note).is_ok_and(|m| m.len() > 0) {
            ui.say(&format!("✓ nr {what} is running in the background, and starts again after a restart."));
            ui.hint(&format!(
                "nr {what} shows how it is doing; nr {what} uninstall stops it.\n\
                 It uses this file: {}. Don't move it.",
                util::short(&exe)
            ));
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(format!("installed, but it did not start: {}", system::log(what, dir)))
}

pub fn remove(ui: &dyn Ui, what: &str) -> R<()> {
    if !system::remove(what)? {
        return Err(format!("nr {what} is not installed for this user (one installed with sudo is removed with sudo)"));
    }
    ui.say(&format!("nr {what} is stopped and does not start by itself any more. Its settings stay."));
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run(program: &str, args: &[&str]) -> R<String> {
    let mut c = std::process::Command::new(program);
    // systemctl --user finds the user's services by it, and su leaves it out.
    if cfg!(target_os = "linux") && std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        c.env("XDG_RUNTIME_DIR", format!("/run/user/{}", unsafe { libc::getuid() }));
    }
    let o = c.args(args).output().map_err(|e| format!("{program}: {e}"))?;
    if o.status.success() {
        return Ok(String::from_utf8_lossy(&o.stdout).trim().into());
    }
    let said = String::from_utf8_lossy(&o.stderr);
    Err(format!("{program} {}: {}", args.join(" "), said.trim()))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

/// Who a service installed with sudo runs as: whoever owns the folder. Root
/// there would be more than it needs.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn owner(dir: &Path) -> R<String> {
    let m = std::fs::metadata(dir).map_err(|e| format!("{}: {e}", util::short(dir)))?;
    run("id", &["-un", &std::os::unix::fs::MetadataExt::uid(&m).to_string()])
}

#[cfg(target_os = "linux")]
mod system {
    use super::*;
    use std::{fs, path::PathBuf};

    pub fn there() -> bool {
        Path::new("/run/systemd/system").is_dir()
    }

    fn file(what: &str) -> R<PathBuf> {
        if root() {
            return Ok(format!("/etc/systemd/system/nr-{what}.service").into());
        }
        Ok(util::user_home().ok_or("no home folder")?.join(format!(".config/systemd/user/nr-{what}.service")))
    }

    pub fn installed(what: &str) -> bool {
        file(what).is_ok_and(|f| f.exists())
    }

    fn ctl(args: &[&str]) -> R<String> {
        let mut all = if root() { vec![] } else { vec!["--user"] };
        all.extend(args);
        run("systemctl", &all)
    }

    /// p as one word in a unit file.
    fn word(p: &str) -> String {
        format!("\"{}\"", p.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%").replace('$', "$$"))
    }

    pub fn unit(what: &str, exe: &Path, dir: &Path, user: Option<&str>) -> String {
        let (exe, dir) = (exe.display().to_string(), dir.display().to_string());
        // $ is only special in ExecStart.
        let plain = |s: String| word(&s).replace("$$", "$");
        let mut s = format!(
            "[Unit]\nDescription=NullRouter {what}\nWants=network-online.target\nAfter=network-online.target\n\n\
             [Service]\nExecStart={} {what}\nEnvironment={}\nRestart=always\nRestartSec=5\n",
            word(&exe),
            plain(format!("NR_HOME={dir}"))
        );
        if let Some(u) = user {
            // It needs its own folder and the network, and gets no more.
            s += &format!(
                "User={u}\nNoNewPrivileges=yes\nCapabilityBoundingSet=CAP_NET_BIND_SERVICE\nAmbientCapabilities=CAP_NET_BIND_SERVICE\n\
                 ProtectSystem=strict\nReadWritePaths={}\nPrivateDevices=yes\nProtectKernelTunables=yes\nProtectKernelModules=yes\n\
                 ProtectControlGroups=yes\nRestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX AF_NETLINK\n",
                plain(dir)
            );
        }
        s + &format!("\n[Install]\nWantedBy={}\n", if user.is_some() { "multi-user.target" } else { "default.target" })
    }

    pub fn add(ui: &dyn Ui, what: &str, exe: &Path, dir: &Path) -> R<()> {
        if !there() {
            return Err(format!("no systemd here: have this system start \"{} {what}\" its own way", exe.display()));
        }
        if root() && fs::read_to_string("/sys/fs/selinux/enforce").is_ok_and(|s| s.trim() == "1") && (exe.starts_with("/root") || exe.starts_with("/home")) {
            return Err(format!(
                "SELinux on this system lets no service run from a home folder. Move nr and {what}.json to a folder like /opt/nr \
                 and install it from there"
            ));
        }
        let user = if root() { Some(owner(dir)?) } else { None };
        let path = file(what)?;
        fs::create_dir_all(path.parent().unwrap_or(Path::new("/"))).map_err(|e| e.to_string())?;
        fs::write(&path, unit(what, exe, dir, user.as_deref())).map_err(|e| format!("{}: {e}", path.display()))?;
        // This starts the user's services at boot, and now if none run yet.
        if user.is_none() && run("loginctl", &["enable-linger"]).is_err() {
            ui.say("  It stops when you log out, until you also run this once: sudo loginctl enable-linger $USER");
        }
        let name = format!("nr-{what}");
        for wait in (0..20).rev() {
            match ctl(&["daemon-reload"]) {
                Err(_) if wait > 0 => thread::sleep(Duration::from_millis(100)),
                Err(e) => return Err(e),
                Ok(_) => break,
            }
        }
        ctl(&["enable", &name])?;
        ctl(&["restart", &name])?;
        Ok(())
    }

    pub fn remove(what: &str) -> R<bool> {
        if !installed(what) {
            return Ok(false);
        }
        let path = file(what)?;
        ctl(&["disable", "--now", &format!("nr-{what}")])?;
        fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        ctl(&["daemon-reload"])?;
        Ok(true)
    }

    pub fn log(what: &str, _: &Path) -> String {
        format!("journalctl {}-u nr-{what} shows why", if root() { "" } else { "--user " })
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::*;
    use std::{fs, path::PathBuf};

    pub fn there() -> bool {
        true
    }

    fn name(what: &str) -> String {
        format!("dev.nullrouter.{what}")
    }

    fn file(what: &str) -> R<PathBuf> {
        let f = format!("{}.plist", name(what));
        if root() {
            return Ok(Path::new("/Library/LaunchDaemons").join(f));
        }
        Ok(util::user_home().ok_or("no home folder")?.join("Library/LaunchAgents").join(f))
    }

    pub fn installed(what: &str) -> bool {
        file(what).is_ok_and(|f| f.exists())
    }

    /// Where launchd runs it: for the whole Mac, on this user's screen, or for
    /// this user without one (logged in over SSH).
    fn domains() -> Vec<String> {
        if root() {
            return vec!["system".into()];
        }
        let id = unsafe { libc::getuid() };
        vec![format!("gui/{id}"), format!("user/{id}")]
    }

    pub fn plist(what: &str, exe: &Path, dir: &Path, user: Option<&str>) -> String {
        let text = |s: &str| format!("<string>{}</string>", s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"));
        let (exe, log) = (exe.display().to_string(), dir.join(format!("{what}.log")).display().to_string());
        let mut args = vec![exe.as_str(), what];
        if what == "share" {
            args.splice(0..0, ["/usr/bin/caffeinate", "-i"]); // a Mac asleep answers no one
        }
        let args: String = args.into_iter().map(text).collect();
        let user = user.map(|u| format!("<key>UserName</key>{}\n", text(u))).unwrap_or_default();
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\"><dict>\n<key>Label</key>{}\n<key>ProgramArguments</key><array>{args}</array>\n\
             <key>EnvironmentVariables</key><dict><key>NR_HOME</key>{}</dict>\n{user}\
             <key>RunAtLoad</key><true/>\n<key>KeepAlive</key><true/>\n\
             <key>StandardOutPath</key>{log}\n<key>StandardErrorPath</key>{log}\n</dict></plist>\n",
            text(&name(what)),
            text(&dir.display().to_string()),
            log = text(&log)
        )
    }

    pub fn add(ui: &dyn Ui, what: &str, exe: &Path, dir: &Path) -> R<()> {
        let user = if root() { Some(owner(dir)?) } else { None };
        let path = file(what)?;
        fs::create_dir_all(path.parent().unwrap_or(Path::new("/"))).map_err(|e| e.to_string())?;
        let _ = stop(what);
        fs::write(&path, plist(what, exe, dir, user.as_deref())).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut r = Err(String::new());
        for d in domains() {
            r = run("launchctl", &["bootstrap", &d, &path.display().to_string()]);
            if r.is_ok() {
                break;
            }
        }
        r?;
        if user.is_none() {
            ui.hint(&format!("It starts when you log in. For a Mac that no one logs in to: sudo nr {what} install"));
        }
        if what == "share" {
            ui.hint("This Mac doesn't go to sleep by itself while it runs.");
        }
        Ok(())
    }

    fn stop(what: &str) -> R<()> {
        let mut r = Err(String::new());
        for d in domains() {
            let job = format!("{d}/{}", name(what));
            r = r.or(run("launchctl", &["bootout", &job]));
            // It is gone only once its program has ended, and can't be started
            // again before.
            for _ in 0..50 {
                if run("launchctl", &["print", &job]).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
        r.map(|_| ())
    }

    pub fn remove(what: &str) -> R<bool> {
        if !installed(what) {
            return Ok(false);
        }
        let path = file(what)?;
        let _ = stop(what); // it may not be loaded
        fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(true)
    }

    pub fn log(what: &str, dir: &Path) -> String {
        format!("{} says why", util::short(&dir.join(format!("{what}.log"))))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod system {
    use super::*;

    pub fn there() -> bool {
        false
    }
    pub fn installed(_: &str) -> bool {
        false
    }
    pub fn add(_: &dyn Ui, what: &str, exe: &Path, _: &Path) -> R<()> {
        Err(format!(
            "nr can install itself on Linux and Macs only. On Windows, Task Scheduler does it: Create Task, trigger At startup, \
             program {}, argument {what}",
            exe.display()
        ))
    }
    pub fn remove(_: &str) -> R<bool> {
        Ok(false)
    }
    pub fn log(_: &str, _: &Path) -> String {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_one_sees_the_first() {
        let d = util::temp("running");
        let mut one = Running::start(&d, "share").unwrap().expect("nothing runs yet");
        one.note("a longer text than the next");
        one.note("ready");
        assert_eq!(Running::start(&d, "share").unwrap().err().unwrap(), "ready");
        assert!(Running::start(&d, "relay").unwrap().is_ok(), "another one");
        drop(one);
        // A program another test starts just now may hold it for a moment.
        assert!((0..100).any(|_| Running::start(&d, "share").unwrap().is_ok() || {
            thread::sleep(Duration::from_millis(20));
            false
        }));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn names_with_spaces_stay_whole() {
        let u = system::unit("relay", Path::new("/opt/my 100% $x/nr"), Path::new("/opt/my 100% $x"), Some("root"));
        assert!(u.contains("ExecStart=\"/opt/my 100%% $$x/nr\" relay\nEnvironment=\"NR_HOME=/opt/my 100%% $x\"\n"), "{u}");
        assert!(u.contains("ReadWritePaths=\"/opt/my 100%% $x\"\n") && u.contains("WantedBy=multi-user.target"), "{u}");
        assert!(!system::unit("relay", Path::new("/nr"), Path::new("/"), None).contains("User="));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn launchd_reads_the_file() {
        let d = util::temp("plist");
        let p = d.join("a.plist");
        for (what, first) in [("share", "/usr/bin/caffeinate"), ("relay", "/opt/a & <b>/nr")] {
            std::fs::write(&p, system::plist(what, Path::new("/opt/a & <b>/nr"), Path::new("/opt/a & <b>"), Some("me"))).unwrap();
            let get = |k: &str| run("plutil", &["-extract", k, "raw", &p.display().to_string()]).unwrap();
            assert_eq!(get("ProgramArguments.0"), first);
            assert_eq!(get("EnvironmentVariables.NR_HOME"), "/opt/a & <b>");
            assert_eq!(get("UserName"), "me");
        }
    }
}
