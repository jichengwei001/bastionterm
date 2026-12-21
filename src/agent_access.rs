//! Agent identities are bound to a bearer token, never to a caller-supplied
//! display name. The old single token is the editable first entry.
use crate::{mcp, store};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::RwLock,
};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Target {
    id: String,
    host: String,
    port: u16,
    user: String,
}

impl Target {
    fn current(&self, hosts: &HashMap<&str, &Value>) -> bool {
        hosts.get(self.id.as_str()).is_some_and(|p| self.matches(p))
    }
    fn matches(&self, t: &Value) -> bool {
        t["host"] == self.host && t["port"] == self.port && t["user"] == self.user
    }
}

fn index_profiles(profiles: &[Value]) -> HashMap<&str, &Value> {
    profiles
        .iter()
        .filter_map(|p| Some((p["id"].as_str()?, p)))
        .collect()
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Identity {
    pub(crate) id: String,
    pub name: String,
    all: bool,
    targets: Vec<Target>,
}

impl Identity {
    fn legacy() -> Self {
        Self {
            id: "default".into(),
            name: "默认 Agent".into(),
            all: true,
            targets: vec![],
        }
    }
    pub fn local() -> Self {
        Self {
            name: "本机终端".into(),
            ..Self::legacy()
        }
    }

    // A renamed profile is fine. Moving the same profile ID to another
    // server, port or account requires a new grant. A removed profile no
    // longer confers access, even while its original shell is still open.
    fn enabled(mut self, dir: &Path) -> Result<Self> {
        if !self.all && !self.targets.is_empty() {
            let listing = store::list(dir)?;
            let profiles = listing["profiles"].as_array().context("主机列表无效")?;
            let hosts = index_profiles(profiles);
            self.targets.retain(|t| t.current(&hosts));
        }
        Ok(self)
    }
    fn target(&self, id: &str) -> Option<&Target> {
        self.targets
            .binary_search_by(|t| t.id.as_str().cmp(id))
            .ok()
            .map(|i| &self.targets[i])
    }
    pub fn granted(&self, id: &str) -> bool {
        self.all || self.target(id).is_some()
    }
    pub fn profile(&self, p: &Value) -> bool {
        self.all
            || p["id"]
                .as_str()
                .and_then(|id| self.target(id))
                .is_some_and(|t| t.matches(p))
    }
    pub fn login(&self, p: &store::Profile) -> bool {
        self.all
            || self
                .target(&p.id)
                .is_some_and(|t| t.host == p.host && t.port == p.port && t.user == p.user)
    }
    pub fn session(&self, s: &Value) -> bool {
        self.all
            || s["profile_id"]
                .as_str()
                .and_then(|id| self.target(id))
                .is_some_and(|t| t.matches(&s["target"]))
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Credential {
    #[serde(flatten)]
    identity: Identity,
    token: String,
}

fn new_id() -> String {
    Uuid::new_v4().simple().to_string()
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct HttpSettings {
    pub port: u16,
    // Keep the existing token at the same path until explicitly revoked.
    token: String,
    primary: Option<Identity>,
    agents: Vec<Credential>,
    revision: u64,
}

impl HttpSettings {
    const FILE: &'static str = "mcp-http.json";

    pub fn bind(dir: &Path) -> Result<(std::net::TcpListener, Self)> {
        use std::net::{Ipv4Addr, TcpListener};
        let path = dir.join(Self::FILE);
        if path.try_exists()? {
            let mut value: Value =
                serde_json::from_slice(&std::fs::read(path)?).context("无法读取 mcp-http.json")?;
            // Only the exact original two-field format migrates to full access.
            if value
                .as_object()
                .is_some_and(|o| o.len() == 2 && o.contains_key("port") && o.contains_key("token"))
            {
                value["primary"] = json!(Identity::legacy());
                value["agents"] = json!([]);
                value["revision"] = json!(0);
            }
            let mut settings: Self =
                serde_json::from_value(value).context("mcp-http.json 配置无效")?;
            for agent in settings
                .primary
                .iter_mut()
                .chain(settings.agents.iter_mut().map(|c| &mut c.identity))
            {
                agent.targets.sort_unstable_by(|a, b| a.id.cmp(&b.id));
            }
            let mut tokens = HashSet::new();
            let mut ids = HashSet::new();
            ensure!(
                settings.port != 0
                    && settings.token.is_empty() == settings.primary.is_none()
                    && settings.entries().all(|(a, t)| Uuid::parse_str(t).is_ok()
                        && tokens.insert(t)
                        && !a.id.is_empty()
                        && ids.insert(&a.id)),
                "mcp-http.json 的端口或令牌无效"
            );
            let listener =
                TcpListener::bind((Ipv4Addr::LOCALHOST, settings.port)).with_context(|| {
                    format!(
                        "无法监听已保存的本机端口 {}。请释放端口后重试",
                        settings.port
                    )
                })?;
            return Ok((listener, settings));
        }
        let listener = (8767..8800)
            .find_map(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok())
            .context("8767–8799 端口已占用")?;
        let settings = Self {
            port: listener.local_addr()?.port(),
            token: new_id(),
            primary: Some(Identity::legacy()),
            agents: vec![],
            revision: 0,
        };
        store::save(&path, &settings)?;
        Ok((listener, settings))
    }

    fn entries(&self) -> impl Iterator<Item = (&Identity, &str)> {
        self.primary
            .iter()
            .map(|p| (p, self.token.as_str()))
            .chain(self.agents.iter().map(|c| (&c.identity, c.token.as_str())))
    }
    fn lookup(&self, token: &str) -> Option<&Identity> {
        self.entries()
            .find_map(|(a, t)| (t == token && !token.is_empty()).then_some(a))
    }
    fn change(&mut self, args: &Value, profiles: &[Value]) -> Result<String> {
        ensure!(
            args["revision"] == self.revision,
            "配置已更新，请刷新后重试"
        );
        let mut id = args["id"].as_str().context("缺少 Agent 标识")?.to_owned();
        let primary = self.primary.as_ref().is_some_and(|p| p.id == id);
        let index = self.agents.iter().position(|c| c.identity.id == id);
        ensure!(
            primary || index.is_some() || (id.is_empty() && args["op"] == "save"),
            "Agent 已撤销"
        );
        match args["op"].as_str() {
            Some("revoke") => {
                if primary {
                    self.primary = None;
                    self.token.clear();
                } else if let Some(i) = index {
                    self.agents.remove(i);
                }
                id.clear();
            }
            Some("rotate") => {
                if primary {
                    self.token = new_id();
                } else if let Some(i) = index {
                    self.agents[i].token = new_id();
                }
            }
            Some("save") => {
                let name = args["name"].as_str().unwrap_or("").trim();
                ensure!(
                    !name.is_empty()
                        && name.chars().count() <= 40
                        && name
                            .chars()
                            .all(|c| c.is_alphanumeric() || " ._-()（）".contains(c)),
                    "名称限 1–40 个字，可含中英文、数字、空格、点、括号、下划线和短横线"
                );
                ensure!(
                    !self
                        .entries()
                        .any(|(p, _)| p.id != id && p.name.eq_ignore_ascii_case(name)),
                    "Agent 名称已被使用"
                );
                let all = args["all"].as_bool().context("请选择访问范围")?;
                let mut targets: Vec<Target> =
                    serde_json::from_value(args["targets"].clone()).context("主机授权无效")?;
                let mut seen = HashSet::new();
                let hosts = index_profiles(profiles);
                ensure!(
                    (!all || targets.is_empty())
                        && targets
                            .iter()
                            .all(|t| seen.insert(&t.id) && t.current(&hosts)),
                    "所选主机已更改或重复，请刷新后重新选择"
                );
                targets.sort_unstable_by(|a, b| a.id.cmp(&b.id));
                if id.is_empty() {
                    id = new_id();
                }
                let identity = Identity {
                    id: id.clone(),
                    name: name.into(),
                    all,
                    targets,
                };
                if primary {
                    self.primary = Some(identity);
                } else if let Some(i) = index {
                    self.agents[i].identity = identity;
                } else {
                    self.agents.push(Credential {
                        identity,
                        token: new_id(),
                    });
                }
            }
            _ => anyhow::bail!("未知的 Agent 操作"),
        }
        self.revision = self.revision.checked_add(1).context("无效的配置版本号")?;
        Ok(id)
    }
}

pub(crate) struct Registry {
    settings: RwLock<HttpSettings>,
    pub admin: String,
}

impl Registry {
    pub fn new(settings: HttpSettings) -> Self {
        Self {
            settings: RwLock::new(settings),
            admin: new_id(),
        }
    }
    pub fn valid(&self, token: &str) -> bool {
        self.settings.read().unwrap().lookup(token).is_some()
    }
    pub fn resolve(&self, token: &str, dir: &Path) -> Result<Identity> {
        let id = self
            .settings
            .read()
            .unwrap()
            .lookup(token)
            .cloned()
            .context("Agent 令牌已失效")?;
        id.enabled(dir)
    }
    pub fn guard(&self, token: &str, dir: &Path, client: &Identity) -> Result<impl Drop + '_> {
        let settings = self.settings.read().unwrap();
        let id = settings
            .lookup(token)
            .cloned()
            .context("Agent 令牌已失效")?;
        ensure!(
            id.enabled(dir)? == *client,
            "Agent 授权已变更，请核对当前任务，勿重复执行"
        );
        Ok(settings)
    }
    // A dedicated desktop secret is required. The web token alone cannot
    // issue a credential, inspect a real bearer token or broaden access.
    pub fn manage(&self, dir: &Path, url: &str, args: &Value) -> Result<Value> {
        let mut settings = self.settings.write().unwrap();
        let listing = store::list(dir)?;
        let profiles = listing["profiles"].as_array().context("主机列表无效")?;
        let id = if args["op"] == "list" {
            args["id"].as_str().unwrap_or("").to_owned()
        } else {
            let mut next = settings.clone();
            let id = next.change(args, profiles)?;
            store::save(&dir.join(HttpSettings::FILE), &next)?;
            *settings = next;
            id
        };
        let hosts = index_profiles(profiles);
        let mut result = json!({
            "revision":settings.revision,
            "clients":settings.entries().map(|(a,_)|json!({
                "id":a.id, "name":a.name,"all":a.all,"granted_count":a.targets.len(),
                "active_ids":a.targets.iter().filter(|t|t.current(&hosts)).map(|t|&t.id).collect::<Vec<_>>()
            })).collect::<Vec<_>>(),
            "profiles":profiles.iter().map(|p|json!({"id":p["id"],"name":p["name"],
                 "host":p["host"],"port":p["port"],"user":p["user"]})).collect::<Vec<_>>()
        });
        if let Some((selected, token)) = settings
            .entries()
            .find(|(p, _)| id.is_empty() || p.id == id)
        {
            result["selected"] = json!(selected.id);
            result["mcp_config"] = mcp::client_config(url, token, false);
            result["pi_config"] = mcp::client_config(url, token, true);
        }
        Ok(result)
    }
}
