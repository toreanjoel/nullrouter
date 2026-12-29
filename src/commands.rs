//! The chat's loop, and what is typed with a slash.

use crate::{
    chat::Session,
    config::Model,
    keys, llm, pick,
    safe, setup, stop,
    store, tasks,
    ui::{self, Gone, Kind, Question, Status},
    util,
};
use std::{fs, path::{Path, PathBuf}, time::Duration};

const HELP: &str = r#"/model [consult]     switch the worker (or consult) model
/consult <question>  ask the consult model, with this chat as context
/folder [path]       work in another folder (a new chat); no path: browse
/tasks               open tasks in .nr/tasks.md
/terse               switch terse mode
/usage               calls and tokens per model
/sessions            saved chats for this folder; /resume [id] to load one
/wg [up|down]        tunnel status, connect or disconnect
/wg use <file.conf>  use this WireGuard .conf (saved) and connect
/wg keys             keys for several devices at once; /wg keys new <n> makes them
/lock                a password for chats, settings and keys here, or another one
<path to an image>   anywhere in a message (or drop the file): sends the image too
/web                 go on with this chat in the browser
/clear               start a new chat
/quit                leave
"""                  start or end a multi-line message"#;

#[derive(Debug, PartialEq)]
pub enum End {
    Quit,
    Web, // the chat goes on in the page
}

type R<T> = Result<T, String>;

impl Session {
    pub fn status(&self) -> Status {
        Status {
            model: self.cfg.worker.id.clone(),
            server: self.cfg.worker.server.clone(),
            window: self.cfg.worker.window(),
            folder: self.space.as_ref().map(|s| s.root.clone()),
            terse: self.cfg.terse,
            tunnel: self.wg.short(&self.cfg),
            chat: self.id.clone(),
            title: store::title(&self.msgs),
        }
    }

    /// The next message: one line, or the lines between two """.
    fn read(&self) -> Result<String, Gone> {
        self.ui.status(self.status());
        let line = self.ui.ask(Question::new(Kind::Chat, ""))?;
        if line.trim() != "\"\"\"" {
            return Ok(line);
        }
        let mut all = String::new();
        loop {
            let l = self.ui.ask(Question::new(Kind::More, ""))?;
            if l.trim() == "\"\"\"" {
                return Ok(all);
            }
            all += &l;
            all.push('\n');
        }
    }

    /// Reads messages until /quit, /web or the end of the input.
    pub fn run(&mut self) -> End {
        let place = match &self.space {
            Some(s) if self.has_tools() => util::short(&s.root),
            Some(_) => format!("chat only: {} does not call tools (/model to pick one that does)", self.cfg.worker.id),
            None => "chat only".into(),
        };
        self.say(format!("nr · {} on {} · {place} · /help", self.cfg.worker.id, self.cfg.worker.server));
        loop {
            let text = match self.read() {
                Ok(t) => t,
                Err(Gone::Stopped) => continue,
                Err(Gone::Ended) => return End::Quit,
            };
            let line = text.trim();
            let pics = self.ui.attached();
            if line.is_empty() && pics.is_empty() {
                continue;
            }
            let (cmd, arg) = line.split_once(char::is_whitespace).map_or((line, ""), |(c, a)| (c, a.trim()));
            // /Users/me/shot.png starts a message; /modle is a slip.
            let is_command = cmd.starts_with('/') && !cmd[1..].contains(['/', '.', '\\']);
            match cmd {
                "/quit" | "/exit" => return End::Quit,
                "/web" if !self.in_page => return End::Web,
                _ => {}
            }
            if is_command && !pics.is_empty() {
                self.say("  (images go with a message, not a command: not sent)");
            }
            let r = stop::turn(|| if is_command { self.command(cmd, arg) } else { self.send(&text, pics) });
            if let Err(e) = r {
                self.say(format!("error: {e}"));
            }
        }
    }

    fn command(&mut self, cmd: &str, arg: &str) -> R<()> {
        match cmd {
            "/help" => self.say(HELP),
            "/web" => self.say("this chat is in the browser already"),
            "/clear" => self.new_chat(),
            "/usage" => match self.log.as_ref().map(|l| l.summary()) {
                Some(Ok(rows)) if rows.is_empty() => self.say("no calls yet"),
                Some(Ok(rows)) => self.say(rows.join("\n")),
                Some(Err(e)) => return Err(format!("usage: {e}")),
                None => self.say("the usage log is off"),
            },
            "/terse" => {
                self.cfg.terse = !self.cfg.terse;
                self.say(format!("terse {}", if self.cfg.terse { "on" } else { "off" }));
            }
            "/tasks" if self.space.is_none() => self.say("no workspace"),
            "/tasks" => self.say(tasks::format(&tasks::open(&self.task_path())?)),
            "/model" => return self.switch_model(arg),
            "/folder" => return self.change_folder(arg),
            "/consult" => return self.consult(arg),
            "/wg" => return self.wireguard(arg),
            "/lock" => return self.lock(),
            "/sessions" => {
                let l = self.store.chats(&self.folder(), 50);
                let rows: Vec<String> = l.iter().map(|c| format!("{}  {}", c.id, c.title)).collect();
                self.say(if rows.is_empty() { "no saved chats for this folder".into() } else { rows.join("\n") });
            }
            "/resume" => {
                self.resume(arg)?;
                self.ui.history(&self.msgs);
                self.say(format!("resumed {} ({} messages)", self.id, self.msgs.len()));
            }
            _ => return Err(format!("no command {cmd}: /help lists them")),
        }
        Ok(())
    }

    fn new_chat(&mut self) {
        self.msgs.clear();
        self.id.clear();
        self.last_in = 0;
        self.ui.history(&[]);
    }

    /// Carries on a saved chat, the latest one of this folder when id is "".
    pub fn resume(&mut self, id: &str) -> R<()> {
        let id = match id {
            "" => self.store.list(&self.folder()).into_iter().next().ok_or("no saved chat for this folder")?,
            id => id.into(),
        };
        self.msgs = self.store.load(&id)?;
        self.id = id;
        self.last_in = 0;
        Ok(())
    }

    fn save_config(&self) -> R<()> {
        self.cfg.save(&self.cfg_path)
    }

    /// Lists every server's models and checks the one picked, once: a checked
    /// model is remembered in the config.
    fn pick_model(&mut self) -> R<Model> {
        let (mut found, mut labels) = (vec![], vec![]);
        for s in &self.cfg.servers {
            let c = llm::Client { server: s, tunnel: self.wg.tunnel() };
            match stop::within(Duration::from_secs(15), || c.models()) {
                Err(e) => self.say(format!("  {}: {e}", s.name)),
                Ok(ids) => {
                    for id in ids {
                        let mut label = format!("{}/{id}", s.name);
                        if self.cfg.find(&s.name, &id).is_some_and(|m| !m.tools) {
                            label += "  (chat only)";
                        }
                        if (&s.name, &id) == (&self.cfg.worker.server, &self.cfg.worker.id) {
                            label += "  (worker)";
                        }
                        labels.push(label);
                        found.push((s.clone(), id));
                    }
                }
            }
        }
        if found.is_empty() {
            return Err("no server answered".into());
        }
        let i = ui::pick(&*self.ui, "Model", &labels).ok_or("no model picked")?;
        let (server, id) = &found[i];
        if let Some(m) = self.cfg.find(&server.name, id) {
            return Ok(m.clone());
        }
        self.say(format!("  checking {id}…"));
        let m = setup::check(&*self.ui, &llm::Client { server, tunnel: self.wg.tunnel() }, id)?;
        self.cfg.remember(m.clone());
        Ok(m)
    }

    fn switch_model(&mut self, arg: &str) -> R<()> {
        if !matches!(arg, "" | "consult") {
            return Err("usage: /model [consult]".into());
        }
        let m = self.pick_model()?;
        if arg == "consult" {
            self.say(format!("consult is now {}", m.id));
            self.cfg.consult = Some(m);
        } else {
            self.say(format!("worker is now {}{}", m.id, if m.tools { "" } else { " (chat only: it does not call tools)" }));
            // It stays known when another takes its place.
            let was = std::mem::replace(&mut self.cfg.worker, m);
            self.cfg.remember(was);
            self.last_in = 0;
        }
        self.save_config()
    }

    /// /folder: with a path it works there, without one it browses from the
    /// current folder. Paths are from the work folder.
    fn change_folder(&mut self, arg: &str) -> R<()> {
        let Some(at) = self.space.as_ref().map(|s| s.root.clone()) else {
            return Err("this chat has no folder: it was started with -chat".into());
        };
        let to = if arg.is_empty() { self.browse(at.clone())?.ok_or("no folder picked")? } else { util::expand(arg) };
        let to = util::clean(&self.work.join(to));
        let name = util::short(&to);
        if !to.exists() {
            if !ui::yes(&*self.ui, &format!("{name} does not exist. Create it?"), false)? {
                return Err(format!("still in {}", util::short(&at)));
            }
            fs::create_dir_all(&to).map_err(|e| e.to_string())?;
        } else if !to.is_dir() {
            return Err(format!("{name} is a file"));
        }
        if to == at {
            return Ok(());
        }
        // A chat belongs to its folder: what the model has read is from there.
        if let Some(s) = &mut self.space {
            s.root = to;
        }
        self.new_chat();
        self.say(format!("new chat in {name}"));
        Ok(())
    }

    /// Walks folders until one is chosen; None when cancelled.
    fn browse(&self, mut at: PathBuf) -> R<Option<PathBuf>> {
        enum Go {
            Here,
            Window,
            New,
            To(PathBuf),
        }
        loop {
            let mut go = vec![("Use this folder".to_string(), Go::Here)];
            if let Some(n) = pick::name() {
                go.push((format!("Choose in {n}…"), Go::Window));
            }
            go.push(("New folder here…".into(), Go::New));
            if at != self.work {
                go.push(("Go to the work folder".into(), Go::To(self.work.clone())));
            }
            if let Some(p) = at.parent() {
                go.push((format!("Up to {}", util::short(p)), Go::To(p.into())));
            }
            match fs::read_dir(&at) {
                Err(e) => self.say(format!("  {e}")),
                Ok(d) => {
                    let mut dirs: Vec<_> = d.flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
                    dirs.retain(|n| !n.starts_with('.'));
                    dirs.sort();
                    go.extend(dirs.into_iter().map(|n| (format!("{n}/"), Go::To(at.join(n)))));
                }
            }
            let labels: Vec<String> = go.iter().map(|g| g.0.clone()).collect();
            let Some(i) = ui::pick(&*self.ui, &format!("Folder: {}", util::short(&at)), &labels) else { return Ok(None) };
            match go.swap_remove(i).1 {
                Go::Here => return Ok(Some(at)),
                Go::To(p) => at = p,
                Go::Window => {
                    self.say(format!("  choose a folder in the window that opened ({})", pick::name().unwrap_or("")));
                    match pick::folder(&at) {
                        Ok(Some(p)) => return Ok(Some(p)),
                        Ok(None) => {}
                        Err(_) if stop::stopped() => return Ok(None),
                        Err(e) => self.say(format!("  {e}")),
                    }
                }
                Go::New => {
                    let name = ui::ask(&*self.ui, "Name of the new folder", "")?;
                    if name.is_empty() {
                        continue;
                    }
                    if name.starts_with('.') || name.contains(['/', '\\', ':']) {
                        self.say("  one name, without slashes or a leading dot");
                        continue;
                    }
                    let p = at.join(name);
                    match fs::create_dir_all(&p) {
                        Ok(()) => return Ok(Some(p)),
                        Err(e) => self.say(format!("  {e}")),
                    }
                }
            }
        }
    }

    fn unlocked(&self) -> bool {
        !self.wg.locked(&self.cfg) || setup::unlock(&*self.ui, &self.wg, &self.cfg)
    }

    /// Brings the tunnel up, asking for its password when it needs one.
    pub fn tunnel_up(&mut self) -> R<()> {
        if !self.unlocked() {
            return Err("the tunnel is still locked; servers outside it still work".into());
        }
        setup::lock_rest(&*self.ui, &self.wg);
        self.keep_tunnel()?;
        self.wg.up(&self.cfg, &|s| self.say(s))?;
        if let Some(t) = self.wg.tunnel() {
            t.wait_handshake(Duration::from_secs(3));
        }
        if let Some(name) = self.wg.server().and_then(|s| self.cfg.add_server(&s)) {
            self.save_config()?;
            self.say(format!("Your key is for a model server that is new here, added as {name}: /model picks one of its models."));
        }
        Ok(())
    }

    /// Once nr.json is locked as a whole, the tunnel in it needs no lock of
    /// its own.
    fn keep_tunnel(&mut self) -> R<()> {
        if !safe::is_open(self.wg.dir()) || self.cfg.wireguard_sealed.is_empty() || self.wg.locked(&self.cfg) || !self.wg.keys().is_empty() {
            return Ok(());
        }
        if let Some((c, _)) = self.wg.source(&self.cfg)? {
            (self.cfg.wireguard, self.cfg.wireguard_sealed) = (Some(c), String::new());
            self.save_config()?;
        }
        Ok(())
    }

    /// /lock: one password for all nr keeps here, or another one.
    fn lock(&mut self) -> R<()> {
        if !self.unlocked() {
            return Err("the tunnel has a password already, which is needed first".into());
        }
        let pass = setup::new_password(&*self.ui, "to cancel")?.ok_or("nothing changed")?;
        self.wg.relock(&pass)?;
        setup::set_password(&*self.ui, &self.wg, &pass)?;
        self.keep_tunnel()?;
        // A tunnel in a plain .conf goes in with the rest.
        if self.wg.keys().is_empty() {
            if let Some((c, from)) = self.wg.source(&self.cfg)?.filter(|(_, from)| !from.starts_with("nr.json")) {
                (self.cfg.wireguard, self.cfg.wireguard_conf) = (Some(c), String::new());
                setup::delete_plain(&*self.ui, Some(&from))?;
            }
        }
        self.save_config()
    }

    fn wireguard(&mut self, arg: &str) -> R<()> {
        let (verb, rest) = arg.split_once(' ').map_or((arg, ""), |(v, r)| (v, r.trim()));
        match verb {
            "" | "status" if self.wg.locked(&self.cfg) => {
                self.say("WireGuard locked: /wg up asks for its password");
                return Ok(());
            }
            "" | "status" => {}
            "up" | "connect" => self.tunnel_up()?,
            "down" | "disconnect" => self.wg.down(),
            "use" => self.use_conf(rest)?,
            "lock" => return self.lock(),
            "keys" => return self.device_keys(rest),
            _ => return Err("usage: /wg [up|down|lock|use <file.conf>|keys [new <how many>]]".into()),
        }
        self.say(self.wg.status());
        Ok(())
    }

    fn use_conf(&mut self, path: &str) -> R<()> {
        if path.is_empty() {
            return Err("usage: /wg use <file.conf>".into());
        }
        if !self.wg.keys().is_empty() {
            return Err(format!("nr borrows a key from {} while there are any: put the .conf there, or move those away first", keys::DIR));
        }
        let c = self.wg.read_conf(path)?;
        if self.cfg.wireguard_sealed.is_empty() && !safe::exists(self.wg.dir()) {
            self.cfg.wireguard_conf = path.into();
        } else {
            // Things are locked with a password here: this tunnel too.
            let src = self.wg.path(path).display().to_string();
            setup::protect(&*self.ui, &self.wg, &mut self.cfg, &c, Some(&src))?;
            self.wg.remember(&c);
        }
        self.tunnel_up()?;
        self.save_config()
    }

    /// Lists the keys devices borrow, or makes more.
    fn device_keys(&self, arg: &str) -> R<()> {
        let count = match arg.split_whitespace().collect::<Vec<_>>()[..] {
            [] => return setup::list_keys(&*self.ui, &self.wg),
            ["new", n] => n,
            _ => return Err("usage: /wg keys [new <how many>]".into()),
        };
        if !self.unlocked() {
            return Err("the tunnel is locked, and the new keys are made from it".into());
        }
        let like = if self.wg.keys().is_empty() {
            self.wg.source(&self.cfg)?.ok_or("no tunnel set to make them from: /wg use <file.conf> first")?.0
        } else {
            self.wg.open_any()?
        };
        setup::more_keys(&*self.ui, &self.wg, &like, count)
    }
}

/// The folder projects go in unless another is named: beside nr's folder on
/// a drive set up for it, else inside nr's folder.
pub fn work_folder(dir: &Path) -> PathBuf {
    if let Some(up) = dir.parent() {
        let set_up = fs::read_dir(up).into_iter().flatten().flatten();
        if set_up.into_iter().any(|e| e.file_name().to_string_lossy().starts_with("nullrouter-")) {
            return up.join("work");
        }
    }
    dir.join("work")
}

/// The folder a run works in when none was named: cwd when nr was started
/// inside some project, and work when cwd says nothing: nr's own folder, the
/// drive's top, the user's home or the root, where a fresh terminal lands.
pub fn start_folder(dir: &Path, work: &Path, cwd: PathBuf) -> PathBuf {
    let home = util::user_home();
    let nowhere = [Some(dir), work.parent(), home.as_deref()];
    if cwd.parent().is_none() || nowhere.into_iter().flatten().any(|p| util::same_place(p, &cwd)) {
        return work.into();
    }
    cwd
}
