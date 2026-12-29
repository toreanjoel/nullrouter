//! nr.json, next to the binary. Keys sit in it too, so it is written readable
//! by its owner alone, and locked once there is a password (safe). Inside it
//! is the file the Go nr had.

use crate::safe;
use serde_json::{json, Map, Value};
use std::{io, path::Path};

pub const FILE: &str = "nr.json";
/// The context window assumed when none was given.
pub const DEFAULT_CONTEXT: u64 = 8192;

/// One OpenAI-compatible server.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Server {
    pub name: String,
    pub base_url: String,
    pub key: String,
}

/// A model on a named server. tools: it answered a tool-calling check.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    pub server: String,
    pub id: String,
    pub tools: bool,
    pub context: u64, // tokens; 0 not given
}

/// This machine's side of a tunnel. Keys are base64, as in wg(8) configs.
#[derive(Clone, Default, PartialEq)]
pub struct WireGuard {
    pub private_key: String,
    pub address: String,
    pub peer_public_key: String,
    pub endpoint: String,
    pub allowed_ips: String,
    pub dns: String,
    pub mtu: u16, // bytes in a packet; 0 not given
    /// The model server this key is for: nr share names it.
    pub server: Option<Server>,
}

#[derive(Clone, Default)]
pub struct Config {
    pub servers: Vec<Server>,
    pub worker: Model,
    pub consult: Option<Model>,
    pub known: Vec<Model>, // models already checked, for /model
    pub terse: bool,
    pub wireguard: Option<WireGuard>,
    pub wireguard_conf: String,
    pub wireguard_sealed: String,
}

fn text(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_string()
}

fn list<T>(v: &Value, f: impl Fn(&Value) -> T) -> Vec<T> {
    v.as_array().map(|a| a.iter().map(f).collect()).unwrap_or_default()
}

impl Server {
    fn from_json(v: &Value) -> Server {
        Server { name: text(v, "name"), base_url: text(v, "base_url"), key: text(v, "key") }
    }

    fn to_json(&self) -> Value {
        json!({"name": self.name, "base_url": self.base_url, "key": self.key})
    }
}

impl Model {
    pub fn window(&self) -> u64 {
        if self.context > 0 {
            self.context
        } else {
            DEFAULT_CONTEXT
        }
    }

    fn from_json(v: &Value) -> Model {
        Model {
            server: text(v, "server"),
            id: text(v, "id"),
            tools: v["tools"].as_bool().unwrap_or(false),
            context: v["context"].as_u64().unwrap_or(0),
        }
    }

    fn to_json(&self) -> Value {
        json!({"server": self.server, "id": self.id, "tools": self.tools, "context": self.context})
    }
}

impl WireGuard {
    pub fn from_json(v: &Value) -> WireGuard {
        WireGuard {
            private_key: text(v, "private_key"),
            address: text(v, "address"),
            peer_public_key: text(v, "peer_public_key"),
            endpoint: text(v, "endpoint"),
            allowed_ips: text(v, "allowed_ips"),
            dns: text(v, "dns"),
            mtu: v["mtu"].as_u64().and_then(|m| m.try_into().ok()).unwrap_or(0),
            server: v["server"].is_object().then(|| Server::from_json(&v["server"])),
        }
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({"private_key": self.private_key, "address": self.address, "peer_public_key": self.peer_public_key,
            "endpoint": self.endpoint, "allowed_ips": self.allowed_ips, "dns": self.dns, "mtu": self.mtu});
        if let Some(s) = &self.server {
            v["server"] = s.to_json();
        }
        v
    }

    /// The tunnel IP without its prefix.
    pub fn ip(&self) -> &str {
        self.address.split('/').next().unwrap_or("").trim()
    }
}

impl Config {
    /// None when there is no nr.json yet.
    pub fn load(path: &Path) -> Result<Option<Config>, String> {
        let b = match safe::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let v: Value = serde_json::from_slice(&b).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Some(Config::from_json(&v)))
    }

    fn from_json(v: &Value) -> Config {
        Config {
            servers: list(&v["servers"], Server::from_json),
            worker: Model::from_json(&v["worker"]),
            consult: v["consult"].is_object().then(|| Model::from_json(&v["consult"])),
            known: list(&v["known"], Model::from_json),
            terse: v["terse"].as_bool().unwrap_or(false),
            wireguard: v["wireguard"].is_object().then(|| WireGuard::from_json(&v["wireguard"])),
            wireguard_conf: text(v, "wireguard_conf"),
            wireguard_sealed: text(v, "wireguard_sealed"),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut m = Map::new();
        m.insert("servers".into(), self.servers.iter().map(Server::to_json).collect());
        m.insert("worker".into(), self.worker.to_json());
        m.insert("terse".into(), self.terse.into());
        if let Some(c) = &self.consult {
            m.insert("consult".into(), c.to_json());
        }
        if !self.known.is_empty() {
            m.insert("known".into(), self.known.iter().map(Model::to_json).collect());
        }
        if let Some(w) = &self.wireguard {
            m.insert("wireguard".into(), w.to_json());
        }
        for (k, v) in [("wireguard_conf", &self.wireguard_conf), ("wireguard_sealed", &self.wireguard_sealed)] {
            if !v.is_empty() {
                m.insert(k.into(), v.as_str().into());
            }
        }
        let text = format!("{:#}\n", Value::Object(m));
        safe::write(path, text.as_bytes()).map_err(|e| format!("config not saved: {e}"))
    }

    pub fn server(&self, name: &str) -> Result<&Server, String> {
        self.servers.iter().find(|s| s.name == name).ok_or_else(|| format!("no server named {name:?} in nr.json"))
    }

    /// Adds the server a key is for; its name when it was not here yet.
    pub fn add_server(&mut self, s: &Server) -> Option<String> {
        if self.servers.iter().any(|h| h.base_url == s.base_url) {
            return None;
        }
        let names = [s.name.clone()].into_iter().chain((2..).map(|n| format!("{}{n}", s.name)));
        let name = names.into_iter().find(|n| self.server(n).is_err())?;
        self.servers.push(Server { name: name.clone(), ..s.clone() });
        Some(name)
    }

    /// The checked model id on server, if there is one.
    pub fn find(&self, server: &str, id: &str) -> Option<&Model> {
        [&self.worker].into_iter().chain(&self.known).chain(&self.consult).find(|m| m.server == server && m.id == id)
    }

    /// Adds m to the checked models, replacing an older check.
    pub fn remember(&mut self, m: Model) {
        self.known.retain(|k| (&k.server, &k.id) != (&m.server, &m.id));
        self.known.push(m);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util;
    use std::fs;

    #[test]
    fn what_is_saved_is_read_back() {
        let m = |id: &str| Model { server: "rig".into(), id: id.into(), tools: true, context: 131072 };
        let mut c = Config {
            servers: vec![Server { name: "rig".into(), base_url: "http://10.0.0.9:8080/v1".into(), key: "k".into() }],
            worker: m("a"),
            consult: Some(m("b")),
            terse: true,
            wireguard: Some(WireGuard { private_key: "p".into(), ..Default::default() }),
            wireguard_sealed: "nrv1$x".into(),
            ..Default::default()
        };
        c.remember(m("c"));
        c.remember(m("c"));
        let p = util::temp("config").join(FILE);
        c.save(&p).unwrap();
        let d = Config::load(&p).unwrap().unwrap();
        assert!(d.servers == c.servers && d.worker == c.worker && d.consult == c.consult && d.known.len() == 1);
        assert!(d.wireguard == c.wireguard && d.wireguard_sealed == c.wireguard_sealed && d.terse);
        assert!(d.find("rig", "c").is_some() && d.find("rig", "z").is_none());
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&p).unwrap().permissions()) & 0o777, 0o600);
        assert!(Config::load(Path::new("/nowhere/nr.json")).unwrap().is_none());
    }
}
