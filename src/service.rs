use crate::{
    agent_access::{Identity, Registry},
    session::{self, Hub},
    store,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

// The HTTP listener belongs to a single workspace and runs in its own process.
// A bearer token cannot renew window leases: only the UI endpoint can do that.
static WINDOWS: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Default::default);
fn pulse(window: &str, open: bool) -> Result<()> {
    ensure!(!window.is_empty() && window.len() <= 80, "无效的窗口标识");
    let mut windows = WINDOWS.lock().unwrap();
    windows.retain(|_, at| at.elapsed() < Duration::from_secs(5));
    if open {
        windows.insert(window.to_owned(), Instant::now());
    } else {
        windows.remove(window);
    }
    Ok(())
}
pub(crate) fn require_window() -> Result<()> {
    ensure!(
        WINDOWS
            .lock()
            .unwrap()
            .values()
            .any(|at| at.elapsed() < Duration::from_secs(5)),
        "没有可用的终端窗口，请先打开垒桥或网页终端"
    );
    Ok(())
}

pub(crate) fn guidance(reason: &str) -> Value {
    let has = |terms: &[&str]| terms.iter().any(|s| reason.contains(s));
    let (code, retry, action) = if has(&["终端窗口"]) {
        ("window_required", true, "打开窗口，确认目标标签后再提交")
    } else if has(&["工作目录核对失败"]) {
        (
            "cwd_unavailable",
            false,
            "请核对目录和访问权限，原命令未发出",
        )
    } else if has(&[
        "断开",
        "连接已",
        "连接已经",
        "结果未知",
        "勿重复",
        "超时",
        "未完成",
        "disconnected",
    ]) {
        (
            "verify_state",
            false,
            "先核对原任务和远端状态，勿重放修改操作",
        )
    } else if has(&[
        "未授权",
        "权限",
        "授权",
        "令牌",
        "Permission denied",
        "拒绝访问",
    ]) {
        (
            "permission_denied",
            false,
            "核对主机授权、文件范围及当前账号权限",
        )
    } else if has(&[
        "未安装",
        "缺少命令",
        "未就绪",
        "缺少工具",
        "command not found",
        "找不到命令",
    ]) {
        ("missing_tool", false, "检查该主机的 Bash 和所需命令")
    } else if has(&["忙", "提示符", "接管", "正在操作", "暂停", "排队", "空闲"]) {
        (
            "waiting",
            true,
            "查询原任务状态，等待空闲或人工交还，不要重复提交",
        )
    } else if has(&["版本", "更改", "已变", "冲突"]) {
        ("conflict", false, "重新读取并核对版本后再决定是否写入")
    } else {
        ("review", false, "核对目标、参数和任务状态后再决定下一步")
    };
    json!({"code":code,"retryable":retry,"action":action})
}

pub struct Service {
    pub(crate) workspace: crate::workspace::Workspace,
    pub hub: Arc<Hub>,
    pub url: String,
    pub(crate) access: Arc<Registry>,
    pub stop: AtomicBool,
}

pub fn specs() -> &'static Value {
    static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(|| {
        let mut schema: Value = serde_json::from_str(include_str!("tools.json")).unwrap();
        let mut files: Value = serde_json::from_str(include_str!("file_tools.json")).unwrap();
        schema["tools"]
            .as_array_mut()
            .unwrap()
            .append(files["tools"].as_array_mut().unwrap());
        schema
    })
}
pub(crate) fn tool_schema(name: &str) -> Result<&'static Value> {
    specs()["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == name)
        .map(|spec| &spec["inputSchema"])
        .context("未知 MCP 工具")
}
pub(crate) fn validate(schema: &Value, args: &Value) -> Result<()> {
    let obj = args.as_object().context("无效的工具参数")?;
    for required in schema["required"].as_array().unwrap() {
        ensure!(
            obj.contains_key(required.as_str().unwrap()),
            "缺少参数 {required}"
        );
    }
    for (k, v) in obj {
        let field = &schema["properties"][k];
        let valid = match field["type"].as_str() {
            Some("string") => v.as_str().is_some_and(|s| {
                field["minLength"]
                    .as_u64()
                    .is_none_or(|min| s.chars().count() as u64 >= min)
            }),
            Some("boolean") => v.is_boolean(),
            Some("integer") => v.as_i64().is_some_and(|n| {
                field["minimum"].as_i64().is_none_or(|lo| n >= lo)
                    && field["maximum"].as_i64().is_none_or(|hi| n <= hi)
            }),
            Some("number") => v.as_f64().is_some_and(|n| (0.0..=25.).contains(&n)),
            _ => false,
        };
        ensure!(
            valid && field["enum"].as_array().is_none_or(|a| a.contains(v)),
            "无效的工具参数 {k}"
        );
    }
    Ok(())
}

impl Service {
    pub fn tool(&self, name: &str, a: &Value) -> Result<Value> {
        self.authorized_tool(name, a, &Identity::local(), None)
    }
    pub(crate) fn agent_tool(&self, name: &str, a: &Value, bearer: &str) -> Result<Value> {
        let client = self.access.resolve(bearer, &self.hub.dir)?;
        let result = self.authorized_tool(name, a, &client, Some(bearer));
        self.workspace.record(&client.name, name, a, &result);
        // A long poll may span a revocation or a profile edit. Don't send
        // back its output after a permission change or replay the command.
        let _permit = self.access.guard(bearer, &self.hub.dir, &client)?;
        result
    }
    fn authorized_tool(
        &self,
        name: &str,
        a: &Value,
        client: &Identity,
        bearer: Option<&str>,
    ) -> Result<Value> {
        validate(tool_schema(name)?, a)?;
        if matches!(
            name,
            "ssh_connect"
                | "ssh_cancel"
                | "ssh_disconnect"
                | "ssh_execute"
                | "ssh_file_list"
                | "ssh_file_read"
                | "ssh_file_write"
                | "ssh_file_download"
                | "ssh_file_upload"
        ) {
            require_window()?;
        }
        let id = a["id"].as_str().unwrap_or_default();
        let permit = || {
            bearer
                .map(|b| self.access.guard(b, &self.hub.dir, client))
                .transpose()
        };
        match name {
            "ssh_start_web" => Ok(json!({"url":self.url,"pid":std::process::id(),"started":false})),
            "ssh_list_profiles" => {
                let listing = store::list(&self.hub.dir)?;
                let mut profiles = Vec::new();
                for p in listing["profiles"].as_array().context("主机列表无效")? {
                    if client.profile(p) {
                        profiles.push(json!({"id":p["id"],"name":p["name"],"host":p["host"],"user":p["user"],
                            "port":p["port"], "has_password":p["has_password"],
                            "auth_method":if p["key_path"].as_str().is_some_and(|s|!s.is_empty()) { "publickey" } else { "password" }}));
                    }
                }
                let default_id = profiles
                    .iter()
                    .find(|p| p["id"] == listing["default_id"])
                    .map(|p| &p["id"]);
                Ok(json!({"profiles":profiles,"default_id":default_id}))
            }
            "ssh_list_sessions" => Ok(json!({"sessions":self.hub.list().into_iter()
                .filter(|s|client.session(s)).collect::<Vec<_>>()})),
            "ssh_connect" => {
                let id = a["profile_id"].as_str().context("缺少配置 ID")?;
                ensure!(client.granted(id), "主机不存在或未授权");
                let p = store::find_profile(&self.hub.dir, id, "")?.with_context(|| {
                    format!(
                        "Unknown profile_id. Use ssh_list_profiles or configure a host at {}",
                        self.url
                    )
                })?;
                ensure!(client.login(&p), "主机不存在或未授权");
                drop(permit()?);
                let mut r = self.hub.connect(p, session::ConnectOrigin::Agent)?;
                ensure!(
                    client.session(&r),
                    "已有会话属于未授权的连接配置，请在垒桥核对主机授权"
                );
                r["web_url"] = json!(format!(
                    "{}/?session_id={}",
                    self.url,
                    r["session_id"].as_str().unwrap()
                ));
                r["next_action"] = json!(if r["owner"] == "human" {
                    "wait_for_user"
                } else if r["paused"] == true {
                    "wait_for_resume"
                } else if r["file_operation"] == true {
                    "wait_for_file_operation"
                } else if !r["active_id"].is_null() {
                    "poll_active_command"
                } else {
                    "execute"
                });
                Ok(r)
            }
            name => {
                let session_id = a["session_id"].as_str().context("请指定会话")?;
                let s = self
                    .hub
                    .get(session_id)
                    .map_err(|_| anyhow::anyhow!("会话不存在或未授权"))?;
                // Reusing a connected shell under an alias can change its
                // profile. Check the live entry under the same lock as execute.
                let mut session = s.lock().unwrap();
                let status = session.status();
                ensure!(client.session(&status), "会话不存在或未授权");
                if let Some(c) = a.get("connection_id") {
                    ensure!(
                        *c == status["connection_id"],
                        "连接已更换，请先核对远端状态"
                    );
                }
                let result = match name {
                    n if n.starts_with("ssh_file_") => {
                        drop(session);
                        crate::agent_files::run(self, n, a, client, bearer)
                    }
                    "ssh_output" => session.output_page(id, a),
                    "ssh_status" => Ok(status),
                    "ssh_disconnect" => {
                        let _permit = permit()?;
                        session.disconnect(true)
                    }
                    "ssh_cancel" => {
                        ensure!(
                            bearer.is_none() || session.owns_job(id, &client.id),
                            "只能取消本 Agent 的任务"
                        );
                        drop(session);
                        session::cancel_checked(&s, id, true, |state| {
                            ensure!(client.session(&state.status()), "会话不存在或未授权");
                            permit()
                        })
                    }
                    "ssh_execute" => {
                        drop(permit()?);
                        let registry = self.access.clone();
                        let dir = self.hub.dir.clone();
                        let token = bearer.map(str::to_owned);
                        let identity = client.clone();
                        let gate = Arc::new(move |state: &session::Session| -> Result<()> {
                            ensure!(identity.session(&state.status()), "会话授权已变更");
                            if let Some(token) = &token {
                                drop(registry.guard(token, &dir, &identity)?);
                            }
                            Ok(())
                        });
                        let id = session.enqueue(
                            a["command"].as_str().unwrap(),
                            a["cwd"].as_str(),
                            &client.id,
                            &client.name,
                            gate,
                        )?;
                        drop(session);
                        session::wait_job(&s, &id, 0, a["wait"].as_f64().unwrap_or(10.))
                    }
                    "ssh_poll" => {
                        drop(session);
                        let offset = &a["offset"];
                        let mut result = session::wait_job(
                            &s,
                            id,
                            offset.as_u64().unwrap_or(0) as usize,
                            a["wait"].as_f64().unwrap_or(0.),
                        )?;
                        if offset.as_i64().is_some_and(|n| n < 0) {
                            result["truncated"] = json!(true);
                        }
                        Ok(result)
                    }
                    _ => bail!("未知工具"),
                };
                if matches!(name, "ssh_execute" | "ssh_poll" | "ssh_cancel") {
                    ensure!(
                        client.session(&s.lock().unwrap().status()),
                        "会话授权已变更，请核对当前任务，勿重复执行"
                    );
                }
                result
            }
        }
    }
    pub fn action(&self, name: &str, a: &Value) -> Result<Value> {
        let dir = &self.hub.dir;
        let id = a["session_id"].as_str().unwrap_or("");
        match name {
            "window" => {
                pulse(a["window_id"].as_str().unwrap_or(""), a["open"] == true)?;
                Ok(json!({"ok":true}))
            }
            "workspace" => self.workspace.update(dir, self.hub.list(), a),
            "history" => Ok(self.hub.history()),
            "file-task" => crate::agent_files::detail(a),
            op @ ("file-permissions" | "file-archive" | "file-preview" | "file-list"
            | "file-upload" | "file-download" | "file-read" | "file-write"
            | "file-finish" | "file-abort" | "file-search" | "file-mkdir" | "file-create"
            | "file-delete" | "file-move" | "file-copy" | "file-open" | "file-save"
            | "file-restore") => crate::files::action(&self.hub, id, op, a),
            "agents" => self.access.manage(dir, &self.url, a),
            "profiles-import" => store::import_profiles(dir, a),
            "profiles-export" => store::export_profiles(dir, a),
            "profile-favorite" => store::favorite(dir, a),
            "profile-test" => self.hub.probe(a),
            "desktop-info" => Ok(json!({
                "version":env!("CARGO_PKG_VERSION"), "desktop_protocol":crate::mcp::DESKTOP_PROTOCOL,
                "web_url":self.url, "data_dir":dir,
                "mcp_config":crate::mcp::client_config(&self.url, "<MCP_TOKEN>", false),
                "pi_config":crate::mcp::client_config(&self.url, "<MCP_TOKEN>", true),
            })),
            "shutdown" => {
                self.stop.store(true, Ordering::Release);
                Ok(json!({"stopping":true}))
            }
            "profiles" => store::list(dir),
            "profile-save" => store::upsert(dir, a),
            "profile-delete" => store::delete(dir, a["id"].as_str().context("缺少配置 ID")?),
            "connect" => {
                let p = if let Some(id) = a["profile_id"].as_str().filter(|s| !s.is_empty()) {
                    let p = store::find_profile(dir, id, a["password"].as_str().unwrap_or(""))?
                        .context("连接配置不存在")?;
                    ensure!(
                        !p.key_path.is_empty() || !p.password.is_empty(),
                        "请填写密码；此连接没有可用的已保存密码"
                    );
                    p
                } else {
                    let mut p = store::parse(a)?;
                    p.id.clear();
                    p
                };
                self.hub.connect(p, session::ConnectOrigin::Form)
            }
            "reconnect" => {
                let s = self.hub.get(id)?;
                let status = s.lock().unwrap().status();
                if let Some(c) = a.get("connection_id") {
                    ensure!(*c == status["connection_id"], "连接已变化，请刷新");
                }
                ensure!(status["state"] == "disconnected", "仅断开的会话可重连");
                let mut profile_id = Value::Null;
                if let Some(pid) = status["profile_id"].as_str() {
                    if let Ok(Some(profile)) = store::find_profile(dir, pid, "") {
                        let t = &status["target"];
                        if profile
                            .host
                            .trim_end_matches('.')
                            .eq_ignore_ascii_case(t["host"].as_str().unwrap().trim_end_matches('.'))
                            && profile.port as u64 == t["port"]
                            && profile.user == t["user"]
                        {
                            if profile.can_reconnect() {
                                return self
                                    .hub
                                    .connect(profile, session::ConnectOrigin::Reconnect(&s));
                            }
                            profile_id = json!(pid);
                        }
                    }
                }
                Ok(
                    json!({"needs_credentials":true,"target":status["target"],"session_id":id,"name":status["name"],"profile_id":profile_id}),
                )
            }
            "snapshot" => {
                if let Some(window) = a["window_id"].as_str() {
                    pulse(window, true)?;
                }
                let mut v = match self.hub.get(id) {
                    Ok(s) => {
                        let g = s.lock().unwrap();
                        let offset = a["offset"].as_u64().unwrap_or(0);
                        let replaced = a
                            .get("connection_id")
                            .and_then(Value::as_str)
                            .is_some_and(|previous| Some(previous) != g.connection_id.as_deref());
                        let mut data = g.read(if replaced { 0 } else { offset as usize });
                        if replaced {
                            data["truncated"] = json!(true);
                        }
                        data
                    }
                    Err(_) => {
                        json!({"state":"disconnected","owner":"agent","data":"","offset":0,"jobs":[]})
                    }
                };
                v["agent_files"] = crate::agent_files::snapshot(id, &v["connection_id"]);
                let mut sessions = self.hub.list();
                crate::agent_files::attach_events(&mut sessions);
                let windows = WINDOWS
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|t| t.elapsed() < Duration::from_secs(5))
                    .count();
                v["bridge"] = self.workspace.decorate(&mut sessions, &self.url, windows);
                v["sessions"] = Value::Array(sessions);
                Ok(v)
            }
            "close-session" => {
                self.hub.close_checked(id, a)?;
                Ok(json!({"closed":true,"session_id":id}))
            }
            "mcp-call" => self.tool(a["name"].as_str().context("缺少工具名")?, &a["arguments"]),
            _ => {
                let s = self.hub.get(id)?;
                if matches!(
                    name,
                    "pause"
                        | "release"
                        | "takeover"
                        | "job-result"
                        | "job-command"
                        | "input-bytes"
                        | "complete"
                        | "resize"
                        | "terminal-theme"
                ) && let Some(c) = a.get("connection_id")
                {
                    ensure!(
                        *c == json!(s.lock().unwrap().connection_id)
                            && (c.is_string() || matches!(name, "job-result" | "job-command")),
                        "连接已变化，操作已取消"
                    );
                }
                match name {
                    "complete" => s.lock().unwrap().accept_suggestion(a),
                    "job-command" => s.lock().unwrap().command(a),
                    "pause" => s
                        .lock()
                        .unwrap()
                        .set_paused(a["paused"].as_bool().context("请指定暂停或继续")?),
                    "job-result" => {
                        session::wait_job(&s, a["id"].as_str().context("请选择任务")?, 0, 0.)
                    }
                    "takeover" => {
                        let theme = match a["skin"].as_str() {
                            Some(id) => crate::theme::Theme::named(id).context("未知皮肤")?,
                            None => crate::theme::Theme::saved(dir),
                        };
                        session::takeover(&s, theme)
                    }
                    "terminal-theme" => {
                        let skin = a["skin"]
                            .as_str()
                            .and_then(crate::theme::Theme::named)
                            .context("未知皮肤")?;
                        s.lock().unwrap().set_skin(skin, true);
                        Ok(json!({"ok":true}))
                    }
                    "sudo-reply" => s.lock().unwrap().sudo_reply(a),
                    "release" => session::release_note(&s, a["note"].as_str().unwrap_or("")),
                    "input-bytes" => {
                        use base64::Engine;
                        let text = a["base64"].as_str().context("缺少输入")?;
                        ensure!(text.len() <= 21848, "输入过长");
                        s.lock()
                            .unwrap()
                            .input(base64::engine::general_purpose::STANDARD.decode(text)?)?;
                        Ok(json!({"accepted":true}))
                    }
                    "input" => {
                        let mut session = s.lock().unwrap();
                        if let Some(connection) = a.get("connection_id") {
                            ensure!(
                                connection.as_str().is_some()
                                    && connection.as_str() == session.connection_id.as_deref(),
                                "SSH 连接已变化，已取消输入"
                            );
                        }
                        if a["require_idle"] == true {
                            ensure!(
                                session.status()["manual_file_ready"] == true,
                                "请先回到空闲提示符"
                            );
                        }
                        session.input(a["data"].as_str().context("缺少输入")?.as_bytes().into())?;
                        Ok(json!({"accepted":true}))
                    }
                    "resize" => {
                        let size = |k: &str| {
                            a[k].as_u64()
                                .map(|v| v.min(65535) as u16)
                                .context("尺寸无效")
                        };
                        s.lock().unwrap().resize(size("cols")?, size("rows")?)?;
                        Ok(json!({"ok":true}))
                    }
                    _ => bail!("未知操作"),
                }
            }
        }
    }
}
