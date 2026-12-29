//! nr: a small terminal harness for models on your own hardware. Its
//! settings (nr.json), keys, chats and tunnel live next to the binary, so a
//! flash drive carries all of it.

mod chat;
mod code;
mod commands;
mod config;
mod http;
mod images;
mod keys;
mod llm;
mod mark;
mod net;
mod pick;
mod plain;
mod relay;
mod safe;
mod service;
mod setup;
mod share;
mod stop;
mod store;
mod tasks;
mod text;
mod tools;
mod tui;
mod ui;
mod util;
mod vault;
mod watch;
mod web;
mod wg;
#[cfg(test)]
mod tests;

use chat::Session;
use commands::End;
use config::Config;
use keys::Manager;
use plain::{History, Plain};
use std::{cell::Cell, env, fs, path::PathBuf, process::ExitCode, sync::Arc};
use store::{Chats, Usage};
use tools::Workspace;
use ui::Ui;
use web::Server;

const USAGE: &str = "nr [options]      chat; the first time it asks what it needs
nr share          on the machine with the model: let your devices reach it from anywhere (nr share help)
nr relay          on a small server with a public address: the way in for nr share (nr relay help)

  -C <folder>   folder the model works in (default: the project nr is started in, else the work folder)
  -web          open the interface in a browser on this device (or /web, once running)
  -port <n>     port for -web and /web (default 7117)
  -plain        plain line interface instead of the full one
  -resume       carry on the latest chat in this folder
  -chat         chat only: no file or command tools
  -yes          allow writes, edits and commands without asking
  -setup        run setup again
  -wireguard    set up, change or remove the WireGuard tunnel
  -version      print the version";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nr: {e}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Default)]
struct Flags {
    work: Option<PathBuf>,
    port: Option<u16>,
    web: bool,
    plain: bool,
    resume: bool,
    chat: bool,
    yes: bool,
    setup: bool,
    wireguard: bool,
}

/// The options; None when they only asked for a text, which was printed.
fn flags(args: impl Iterator<Item = String>) -> Result<Option<Flags>, String> {
    let mut f = Flags::default();
    let mut args = args.peekable();
    while let Some(a) = args.next() {
        let (name, mut value) = match a.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (a.clone(), None),
        };
        let mut need = || value.take().or_else(|| args.next()).ok_or(format!("{a} needs a value"));
        match name.strip_prefix("--").or(name.strip_prefix('-')).unwrap_or("") {
            "C" => f.work = Some(need()?.into()),
            "port" => f.port = Some(need()?.parse().map_err(|_| "-port needs a number")?),
            "web" => f.web = true,
            "plain" => f.plain = true,
            "resume" => f.resume = true,
            "chat" => f.chat = true,
            "yes" => f.yes = true,
            "setup" => f.setup = true,
            "wireguard" => f.wireguard = true,
            "version" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "h" | "help" => {
                println!("{USAGE}");
                return Ok(None);
            }
            _ => return Err(format!("no option {a}\n{USAGE}")),
        }
    }
    Ok(Some(f))
}

/// nr's own file.
fn binary() -> Result<PathBuf, String> {
    let exe = env::current_exe().map_err(|e| format!("find nr's own folder: {e}"))?;
    // Not on Windows, where it gives a \\?\ path that few programs take.
    Ok(if cfg!(unix) { fs::canonicalize(&exe).unwrap_or(exe) } else { exe })
}

/// The folder nr keeps its state in: the one it is in; NR_HOME names another.
fn home(exe: &std::path::Path) -> Result<PathBuf, String> {
    if let Some(d) = env::var_os("NR_HOME").filter(|d| !d.is_empty()) {
        let d = util::cwd().unwrap_or_default().join(d);
        fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        return Ok(d);
    }
    Ok(exe.parent().map(PathBuf::from).unwrap_or_default())
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    if let Some(what @ ("relay" | "share")) = args.first().map(String::as_str) {
        let dir = home(&binary()?)?;
        stop::watch(|| {
            let _ = crossterm::terminal::disable_raw_mode();
        });
        let ui = Plain::new(History::load(dir.join("history")));
        return if what == "relay" { relay::main(&args[1..], &dir, &ui) } else { share::main(&args[1..], &dir, &ui) };
    }
    let Some(f) = flags(args.into_iter())? else { return Ok(()) };
    let exe = binary()?;
    let dir = home(&exe)?;
    watch::start(&exe);
    let wg = Manager::new(&dir);
    let m = wg.clone();
    stop::watch(move || {
        m.down();
        tui::restore();
        let _ = crossterm::terminal::disable_raw_mode();
    });
    let page = if f.web { Some(serve(f.port)?) } else { None };
    let r = in_front_end(&f, &dir, wg.clone(), page);
    wg.down();
    r
}

fn serve(port: Option<u16>) -> Result<Server, String> {
    let s = Server::start(port.unwrap_or(web::PORT))?;
    web::ctrl_c_leaves();
    s.open();
    Ok(s)
}

fn in_front_end(f: &Flags, dir: &std::path::Path, wg: Manager, mut page: Option<Server>) -> Result<(), String> {
    let hist = || History::load(dir.join("history"));
    let plain = Arc::new(Plain::new(History::default()));
    // The page asks everything the terminal would, setup included.
    let ui: Arc<dyn Ui> = match &page {
        Some(p) => Arc::new(p.clone()),
        None => plain.clone(),
    };
    let r = start(f, dir, wg, ui).and_then(|mut s| {
        if page.is_none() {
            let end;
            if f.plain || !plain::terminal() {
                plain.load_history(hist());
                end = s.run();
                plain.save_history();
            } else {
                (s, end) = tui::run(s, hist())?;
            }
            if end == End::Quit {
                return Ok(());
            }
            page = Some(serve(f.port)?); // the same chat goes on there
        }
        if let Some(p) = &page {
            p.run(&mut s);
        }
        Ok(())
    });
    if let Some(p) = &page {
        p.close(&match &r {
            Err(e) => format!("nr stopped: {e}"),
            Ok(()) if stop::leaving() => "nr was stopped in the terminal.".into(),
            Ok(()) => "nr has stopped.".into(),
        });
    }
    r
}

/// Everything before the first message: settings, setup, the tunnel, the
/// folder and the chat to carry on.
fn start(f: &Flags, dir: &std::path::Path, wg: Manager, ui: Arc<dyn Ui>) -> Result<Session, String> {
    let cfg_path = dir.join(config::FILE);
    let locked = safe::exists(dir);
    if locked {
        wg.give(&setup::open_safe(&*ui, dir)?);
    }
    let (taken, wrong) = wg.adopt();
    if !taken.is_empty() {
        ui.say(&format!("Took the key {} (now in {}).", taken.join(", "), keys::DIR));
    }
    wrong.iter().for_each(|e| ui.say(&format!("nr: {e}")));
    let have = Config::load(&cfg_path)?;
    let save = |c: &Config| c.save(&cfg_path).map(|_| ui.say(&format!("saved {}", util::short(&cfg_path))));
    if let (true, Some(p)) = (locked, wg.given()) {
        // The tunnel has the same password, as a rule: not asked for again.
        let c = have.clone().unwrap_or_default();
        if wg.locked(&c) {
            wg.unlock(&c, &p);
        }
    }
    let cfg = match have {
        Some(mut c) if !f.setup => {
            if f.wireguard {
                set_tunnel(&mut c, &wg, &*ui)?;
                save(&c)?;
            }
            c
        }
        c => {
            if !locked && !wg.locked(&c.unwrap_or_default()) {
                setup::first_password(&*ui, &wg)?;
            }
            let c = setup::run(&*ui, &wg)?;
            setup::lock_rest(&*ui, &wg);
            save(&c)?;
            c
        }
    };
    let work = commands::work_folder(dir);
    let log = Usage::open(dir.join(Usage::FILE)).inspect_err(|e| ui.say(&format!("nr: usage log off ({e})"))).ok();
    let mut s = Session {
        store: Chats { dir: dir.join("sessions"), work: work.clone() },
        space: None,
        always: Cell::new(f.yes),
        in_page: f.web,
        msgs: vec![],
        id: String::new(),
        last_in: 0,
        consults: 0,
        blind: None,
        link: Default::default(),
        ui: ui.clone(),
        cfg,
        cfg_path: cfg_path.clone(),
        wg,
        log,
        work: work.clone(),
    };
    if s.wg.is_set(&s.cfg) {
        if s.wg.locked(&s.cfg) {
            ui.say("The WireGuard tunnel is locked. Without it, servers outside the tunnel still work.");
        }
        // Setup may have it up already.
        let up = if s.wg.tunnel().is_some() { Ok(()) } else { s.tunnel_up() };
        match up {
            // Not the home's address, which /wg shows: a start may be on camera.
            Ok(()) if s.wg.tunnel().and_then(|t| t.last_handshake()).is_some() => ui.say("WireGuard up"),
            Ok(()) => ui.say("WireGuard up, but home has not answered yet; /wg shows more"),
            Err(e) => ui.say(&format!("nr: WireGuard not started ({e}); /wg up to retry")),
        }
    }
    if !safe::exists(dir) && watch::on_another_drive(dir) {
        ui.say("Chats and settings on this drive are not locked: whoever has it can read them. /lock sets a password.");
    }
    if !f.chat {
        let cwd = util::cwd().map_err(|e| format!("the current folder: {e}"))?;
        let root = match &f.work {
            Some(w) => util::clean(&cwd.join(w)),
            None => commands::start_folder(dir, &work, cwd),
        };
        if root == work {
            fs::create_dir_all(&work).map_err(|e| format!("make the work folder: {e} (-C <folder> names another)"))?;
        }
        if !root.is_dir() {
            return Err(format!("{} is not a folder", util::short(&root)));
        }
        s.space = Some(Workspace { root, out_dir: dir.join("out"), own: dir.into(), read_only: false });
    }
    if f.resume {
        if let Err(e) = s.resume("") {
            ui.say(&format!("nr: {e}; starting a new chat"));
        }
    }
    Ok(s)
}

/// -wireguard: sets the tunnel up, changes it or takes it away.
fn set_tunnel(cfg: &mut Config, wg: &Manager, ui: &dyn Ui) -> Result<(), String> {
    let locked = !cfg.wireguard_sealed.is_empty();
    if locked {
        ui.say("The tunnel is locked with a password (change it with /lock); n here removes it.");
    }
    let cur = if locked { None } else { wg.source(cfg)? };
    let Some((w, src)) = setup::wireguard(ui, cur.as_ref().map(|c| &c.0))? else {
        (cfg.wireguard, cfg.wireguard_sealed, cfg.wireguard_conf) = (None, String::new(), String::new());
        return Ok(());
    };
    // The plain .conf it came from is offered for deletion once locked.
    let src = src.or_else(|| cur.map(|c| c.1).filter(|f| f != "nr.json"));
    setup::protect(ui, wg, cfg, &w, src.as_deref())?;
    wg.remember(&w);
    Ok(())
}
