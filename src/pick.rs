//! The system's own folder window: Finder, File Explorer, or the Linux
//! desktop's. nr and the page are on one machine, so it opens where the user is.

use crate::stop;
use std::{
    env,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

const TITLE: &str = "Folder for nr to work in";

const MAC: &str = r#"on run argv
tell me to activate
return POSIX path of (choose folder with prompt "Folder for nr to work in" default location (POSIX file (item 1 of argv)))
end run"#;

// The start folder comes in a variable, never as part of the script. The
// hidden topmost owner keeps the window from opening behind the browser.
const WINDOWS: &str = r#"[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -AssemblyName System.Windows.Forms
$o = New-Object System.Windows.Forms.Form -Property @{TopMost=$true; ShowInTaskbar=$false}
$d = New-Object System.Windows.Forms.FolderBrowserDialog
$d.Description = 'Folder for nr to work in'
$d.SelectedPath = $env:NR_PICK_AT
if ($d.ShowDialog($o) -eq 'OK') { [Console]::Out.Write($d.SelectedPath) } else { exit 1 }"#;

fn set(k: &str) -> bool {
    env::var_os(k).is_some_and(|v| !v.is_empty())
}

fn has(bin: &str) -> bool {
    env::var_os("PATH").is_some_and(|p| env::split_paths(&p).any(|d| d.join(bin).is_file()))
}

/// What the window is called here; None when there is none, as on a server.
pub fn name() -> Option<&'static str> {
    if set("SSH_CONNECTION") {
        None
    } else if cfg!(target_os = "macos") {
        Some("Finder")
    } else if cfg!(windows) {
        Some("File Explorer")
    } else {
        ((set("DISPLAY") || set("WAYLAND_DISPLAY")) && (has("zenity") || has("kdialog"))).then_some("the file manager")
    }
}

/// Opens the window at at and waits for a choice; None when it was closed
/// without one.
pub fn folder(at: &Path) -> Result<Option<PathBuf>, String> {
    let mut c;
    if cfg!(target_os = "macos") {
        c = Command::new("osascript");
        c.args(["-e", MAC]).arg(at);
    } else if cfg!(windows) {
        c = Command::new("powershell");
        c.args(["-NoProfile", "-STA", "-Command", WINDOWS]).env("NR_PICK_AT", at);
    } else if has("zenity") {
        c = Command::new("zenity");
        c.args(["--file-selection", "--directory", &format!("--title={TITLE}"), &format!("--filename={}/", at.display())]);
    } else {
        c = Command::new("kdialog");
        c.arg("--getexistingdirectory").arg(at);
    }
    let mut p = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let status = loop {
        if let Some(s) = p.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        if stop::check().is_err() {
            let _ = p.kill();
            let _ = p.wait();
            return Err(stop::STOPPED_TEXT.into());
        }
        thread::sleep(Duration::from_millis(50));
    };
    let read = |r: Option<&mut dyn Read>| {
        let mut b = Vec::new();
        r.map(|r| r.read_to_end(&mut b));
        String::from_utf8_lossy(&b).into_owned()
    };
    let out = read(p.stdout.as_mut().map(|r| r as _));
    let said = read(p.stderr.as_mut().map(|r| r as _));
    let out = out.trim_end_matches(['\r', '\n']);
    if status.success() {
        return Ok(Some(out).filter(|o| !o.is_empty()).map(|o| crate::util::clean(Path::new(o))));
    }
    // Closing the window exits 1 everywhere; on macOS so does a failure,
    // told apart by its error number.
    if status.code() == Some(1) && (!cfg!(target_os = "macos") || said.contains("-128")) {
        return Ok(None);
    }
    Err(format!("the folder window did not open: {}", said.trim()))
}
