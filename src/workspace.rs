//! Desktop and browser share stable tab metadata and explicitly saved shortcuts.
//! No terminal input, history, connections or credentials are restored here.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::Mutex,
};
use uuid::Uuid;

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct Tab {
    alias: String,
    pinned: bool,
}
#[derive(Serialize, Deserialize, Clone)]
struct Recipe {
    id: String,
    project: String,
    name: String,
    command: String,
}
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct Preferences {
    tabs: HashMap<String, Tab>,
    order: Vec<String>,
    recipes: Vec<Recipe>,
}
pub(crate) struct Workspace {
    prefs: Mutex<Preferences>,
    // Redacted metadata only, in memory for the lifetime of this process.
    recent: Mutex<VecDeque<Value>>,
}
impl Workspace {
    pub(crate) fn load(dir: &Path) -> Self {
        let data = std::fs::read(dir.join("workspace.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            prefs: Mutex::new(data),
            recent: Mutex::new(VecDeque::new()),
        }
    }
    pub(crate) fn record(&self, client: &str, name: &str, a: &Value, r: &Result<Value>) {
        let v = r.as_ref().ok();
        let sid = v
            .and_then(|v| v["session_id"].as_str())
            .or_else(|| a["session_id"].as_str())
            .filter(|s| s.len() <= 128);
        let status = if let Some(v) = v {
            v["status"].as_str().unwrap_or("ok")
        } else {
            "error"
        };
        let mut events = self.recent.lock().unwrap();
        events.push_front(json!({"at":chrono::Utc::now().timestamp_millis(),"agent":client,"tool":name,"session_id":sid,"status":status}));
        events.truncate(32);
    }
    pub(crate) fn decorate(&self, sessions: &mut [Value], url: &str, windows: usize) -> Value {
        let p = self.prefs.lock().unwrap();
        let ids = p.sort(sessions);
        for (s, id) in sessions.iter_mut().zip(ids) {
            let tab = p.tabs.get(&id);
            s["pinned"] = json!(tab.is_some_and(|t| t.pinned));
            s["tab_name"] = json!(
                tab.map(|t| t.alias.as_str())
                    .filter(|s| !s.is_empty())
                    .or(s["name"].as_str())
            );
        }
        let events = self.recent.lock().unwrap();
        json!({"version":env!("CARGO_PKG_VERSION"),"url":format!("{url}/mcp"),"windows":windows,"requests":*events})
    }
    pub(crate) fn update(&self, dir: &Path, mut sessions: Vec<Value>, a: &Value) -> Result<Value> {
        let mut p = self.prefs.lock().unwrap();
        let mut next = p.clone();
        let field = |key: &str, max: usize| -> Result<String> {
            let value = a[key].as_str().context("缺少必要字段")?.trim();
            ensure!(
                value.chars().count() <= max && !value.chars().any(char::is_control),
                "字段太长，或包含换行、控制字符"
            );
            Ok(value.to_owned())
        };
        let op = a["op"].as_str().unwrap_or("read");
        match op {
            "read" => return Ok(json!({"recipes":p.recipes})),
            "move" | "alias" | "pin" => {
                let mut ids = p.sort(&mut sessions);
                let id = field("session_id", 128)?;
                let from = ids
                    .iter()
                    .position(|i| i == &id)
                    .context("标签已关闭，请刷新")?;
                let tab = next.tabs.entry(id.clone()).or_default();
                match op {
                    "alias" => tab.alias = field("name", 32)?,
                    "pin" => tab.pinned = a["pinned"].as_bool().context("请指定固定状态")?,
                    _ => {
                        let dst = ids
                            .iter()
                            .position(|i| a["target"] == *i)
                            .context("目标标签已关闭")?;
                        ensure!(
                            p.tabs.get(&id).is_some_and(|t| t.pinned)
                                == p.tabs.get(&ids[dst]).is_some_and(|t| t.pinned),
                            "固定标签和普通标签分别排序"
                        );
                        ids.remove(from);
                        ids.insert(dst, id);
                    }
                }
                next.order = ids;
            }
            "save" => {
                let name = field("name", 48)?;
                let project = field("project", 48)?;
                let command = field("command", 4096)?;
                ensure!(!name.is_empty() && !command.is_empty(), "请填写名称和命令");
                parameters(&command)?;
                let updating = a["id"].as_str().filter(|s| !s.is_empty());
                ensure!(
                    !p.recipes.iter().any(|x| x.name == name
                        && x.project == project
                        && Some(x.id.as_str()) != updating),
                    "此项目已有同名命令"
                );
                let recipe = Recipe {
                    id: updating
                        .map(str::to_owned)
                        .unwrap_or_else(|| Uuid::new_v4().simple().to_string()),
                    name,
                    project,
                    command,
                };
                if let Some(key) = updating {
                    *next
                        .recipes
                        .iter_mut()
                        .find(|r| r.id == key)
                        .context("快捷命令已删除")? = recipe;
                } else {
                    ensure!(next.recipes.len() < 128, "最多保存 128 个快捷命令");
                    next.recipes.push(recipe);
                }
                next.recipes
                    .sort_by(|a, b| (&a.project, &a.name).cmp(&(&b.project, &b.name)));
            }
            "remove" => {
                next.recipes.retain(|r| a["id"] != r.id);
            }
            "render" => {
                let cmd = field("command", 4096)?;
                let keys = parameters(&cmd)?;
                let rendered = if a["values"].is_object() {
                    Some(render(&cmd, &a["values"])?)
                } else {
                    None
                };
                return Ok(json!({"keys":keys,"command":rendered}));
            }
            _ => bail!("无效的工作区操作"),
        }
        crate::store::save(&dir.join("workspace.json"), &next)?;
        *p = next;
        Ok(json!({"recipes":p.recipes}))
    }
}
impl Preferences {
    fn sort(&self, sessions: &mut [Value]) -> Vec<String> {
        sessions.sort_by_key(|s| {
            let id = s["session_id"].as_str().unwrap_or("");
            (
                !self.tabs.get(id).is_some_and(|t| t.pinned),
                self.order
                    .iter()
                    .position(|v| v == id)
                    .unwrap_or(usize::MAX),
            )
        });
        sessions
            .iter()
            .map(|s| s["session_id"].as_str().unwrap_or("").to_owned())
            .collect()
    }
}

// Placeholders are standalone, unquoted Bash arguments. Avoid additional
// expansion passes, including when a value itself contains {{...}}.
pub fn parameters(command: &str) -> Result<Vec<String>> {
    ensure!(
        !command.is_empty() && !command.chars().any(char::is_control),
        "只支持单行命令"
    );
    let mut keys = vec![];
    let mut rest = command;
    while let Some((before, after)) = rest.split_once("{{") {
        let (key, later) = after.split_once("}}").context("参数缺少 }}")?;
        ensure!(
            before.ends_with(' ')
                && !before.contains(['\'', '"', '`', '\\'])
                && (later.is_empty() || later.starts_with(' ')),
            "用空格分隔参数，如 systemctl status {{服务}}，参数前请勿加引号或转义"
        );
        ensure!(
            !key.is_empty()
                && key.chars().count() <= 24
                && key
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '-'),
            "请使用简短的参数名"
        );
        if !keys.iter().any(|k| k == key) {
            keys.push(key.to_owned());
        }
        ensure!(keys.len() <= 8, "最多 8 个参数");
        rest = later;
    }
    Ok(keys)
}
pub fn render(command: &str, values: &Value) -> Result<String> {
    parameters(command)?;
    let mut out = String::new();
    let mut rest = command;
    while let Some((before, after)) = rest.split_once("{{") {
        let (key, later) = after.split_once("}}").context("参数缺少 }}")?;
        let v = values[key].as_str().context("请填写参数")?;
        ensure!(
            !v.is_empty() && v.len() <= 512 && !v.chars().any(char::is_control),
            "请填写 {key}，不能含换行或控制字符"
        );
        out.push_str(before);
        out.push('\'');
        out.push_str(&v.replace('\'', "'\\''"));
        out.push('\'');
        rest = later;
    }
    out.push_str(rest);
    ensure!(out.len() <= 8192, "展开后的命令过长");
    Ok(out)
}
#[test]
fn template_parameters_are_literal_arguments() {
    let s = "check {{服务}} {{port}} {{服务}}";
    assert_eq!(parameters(s).unwrap(), ["服务", "port"]);
    assert_eq!(
        render(s, &json!({"服务":"a'b {{port}}","port":"$(false)"})).unwrap(),
        "check 'a'\\''b {{port}}' '$(false)' 'a'\\''b {{port}}'"
    );
    for cmd in ["echo \"{{x}}\"", "echo {{}}", "echo {{x", "echo {{x}}\n"] {
        assert!(parameters(cmd).is_err())
    }
    assert!(render(s, &json!({"服务":"no\n","port":"22"})).is_err());
}
