//! MCP file tasks are tickets in the same foreground PTY queue as commands.
//! Workers wait locally so an MCP caller may leave and poll the original id.
use crate::{
    agent_access::{Identity, Registry},
    files,
    service::{Service, guidance, require_window},
    session::{self, Hub},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tempfile::NamedTempFile;
use uuid::Uuid;

const CHUNK: usize = 48 * 1024;
const MAX_TEXT: usize = 1024 * 1024;
const MAX_TASKS: usize = 48;

// One registry per daemon. No file data, diffs, local paths or tokens are
// persisted. Terminal snapshots exclude file contents and private results.
static TASKS: Mutex<VecDeque<Arc<Task>>> = Mutex::new(VecDeque::new());
struct State {
    info: Value,
    result: Value,
    diff: String,
}
impl State {
    fn active(&self) -> bool {
        matches!(self.info["status"].as_str(), Some("queued" | "running"))
    }
}
struct Task {
    id: String,
    session: String,
    connection: String,
    owner: String,
    cancel: AtomicBool,
    state: Mutex<State>,
    done: Condvar,
}
impl Task {
    fn response(&self, wait: f64, desktop: bool) -> Value {
        let state = self.state.lock().unwrap();
        let (state, _) = self
            .done
            .wait_timeout_while(state, Duration::from_secs_f64(wait), |s| s.active())
            .unwrap();
        let mut info = state.info.clone();
        if desktop {
            info["diff"] = json!(state.diff);
        } else if !state.active() {
            info["result"] = state.result.clone();
        } else {
            info["next_action"] = json!("ssh_file_poll");
        }
        info
    }
    fn finish(&self, result: Result<Value>, lost: bool) {
        let mut s = self.state.lock().unwrap();
        match result {
            Ok(v) => {
                s.info["status"] = json!("completed");
                s.info["verified"] = json!(v["verified"] == true);
                s.info["changed"] = json!(v["changed"] == true);
                s.result = v;
            }
            Err(e) => {
                let error = e.to_string();
                let cancelled = self.cancel.load(Ordering::Acquire);
                s.info["status"] = json!(if lost {
                    "disconnected"
                } else if cancelled {
                    "cancelled"
                } else {
                    "failed"
                });
                let msg = if lost {
                    "连接已改变，结果未知，请核对实际状态".to_owned()
                } else if cancelled {
                    "文件任务已取消".into()
                } else {
                    error
                };
                s.info["guidance"] = guidance(&msg);
                s.info["error"] = json!(msg);
            }
        }
        self.done.notify_all();
    }
}

fn lookup(sid: &str, id: &str, owner: Option<&str>, connection: &Value) -> Result<Arc<Task>> {
    TASKS
        .lock()
        .unwrap()
        .iter()
        .find(|t| {
            t.session == sid
                && t.id == id
                && connection.as_str() == Some(t.connection.as_str())
                && owner.is_none_or(|o| t.owner == o)
        })
        .cloned()
        .context("文件任务已过期、连接改变或未授权")
}
// Keep other tabs' paths and diffs out of notifications.
pub(crate) fn attach_events(sessions:&mut [Value]) {
    let tasks=TASKS.lock().unwrap();
    for s in sessions {
        for t in tasks.iter().rev().filter(|t| s["session_id"]==t.session && s["connection_id"]==t.connection) {
            let state=t.state.lock().unwrap();
            if !state.active() {
                s["last_file"]=json!({"id":t.id,"status":state.info["status"]});
                break;
            }
        }
    }
}
pub(crate) fn snapshot(id: &str, connection: &Value) -> Value {
    let tasks = TASKS.lock().unwrap();
    Value::Array(
        tasks
            .iter()
            .rev()
            .filter(|t| t.session == id && connection.as_str() == Some(t.connection.as_str()))
            .map(|t| t.state.lock().unwrap().info.clone())
            .collect(),
    )
}
pub(crate) fn detail(a: &Value) -> Result<Value> {
    let task = lookup(
        a["session_id"].as_str().context("请指定会话")?,
        a["id"].as_str().context("请指定任务")?,
        None,
        &a["connection_id"],
    )?;
    if a["cancel"] == true {
        task.cancel.store(true, Ordering::Release);
    }
    Ok(task.response(0., true))
}

pub(crate) fn run(
    service: &Service,
    name: &str,
    a: &Value,
    client: &Identity,
    bearer: Option<&str>,
) -> Result<Value> {
    let sid = a["session_id"].as_str().context("请指定会话")?;
    let session = service.hub.get(sid)?;
    let status = session.lock().unwrap().status();
    ensure!(client.session(&status), "会话不存在或未授权");
    if let Some(token)=a.get("connection_id"){ensure!(*token==status["connection_id"],"连接已更换，请先核对远端状态");}
    let conn = status["connection_id"]
        .as_str()
        .context("SSH 已断开，请先重连")?;
    let op = name.strip_prefix("ssh_file_").context("未知文件操作")?;
    if matches!(op, "poll" | "cancel") {
        let task = lookup(
            sid,
            a["id"].as_str().context("请指定任务")?,
            Some(&client.id),
            &status["connection_id"],
        )?;
        if op == "cancel" {
            task.cancel.store(true, Ordering::Release);
        }
        return Ok(task.response(a["wait"].as_f64().unwrap_or(0.), false));
    }
    require_window()?;
    ensure!(status["owner"] != "human", "用户正在操作，请等待交还");
    let path = a["path"].as_str().context("请指定绝对路径")?;
    ensure!(
        path.len() <= 16384
            && path.starts_with('/')
            && !path.contains('\0')
            && !path.split('/').any(|p| matches!(p, "." | "..")),
        "需要绝对路径且不能含 . 或 .."
    );
    if op == "write" {
        let text = a["text"].as_str().context("缺少文件内容")?;
        ensure!(
            text.len() <= MAX_TEXT && !text.contains('\0'),
            "仅支持 1 MiB 以内的 UTF-8 文本"
        );
        if let Some(sum) = a["sha256"].as_str() {
            ensure!(
                sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()),
                "原文件版本无效"
            );
        }
    }
    if matches!(op, "upload" | "download") {
        safe_name(a["local_name"].as_str().context("请选择交换目录中的文件")?)?;
    }
    let id = Uuid::new_v4().simple().to_string();
    let slot = session::queue_file_slot(&session, conn, &id, &client.name)?;
    let info = json!({"id":id,"session_id":sid,"connection_id":conn,"op":op,"path":path,
        "local_name":a["local_name"].as_str().unwrap_or(""),"agent_name":client.name,"status":"queued",
        "bytes":0,"total":0,"error":"","verified":false,"changed":false,"has_diff":false});
    let task = Arc::new(Task {
        id,
        session: sid.into(),
        connection: conn.into(),
        owner: client.id.clone(),
        state: Mutex::new(State {
            info,
            result: Value::Null,
            diff: String::new(),
        }),
        done: Condvar::new(),
        cancel: AtomicBool::new(false),
    });
    {
        let mut jobs = TASKS.lock().unwrap();
        if jobs.len() >= MAX_TASKS {
            let i = jobs
                .iter()
                .position(|t| !t.state.lock().unwrap().active())
                .context("文件任务队列已满，请稍后再试")?;
            jobs.remove(i);
        }
        jobs.push_back(task.clone());
    }
    let worker = Worker {
        task: task.clone(),
        hub: service.hub.clone(),
        registry: service.access.clone(),
        bearer: bearer.map(str::to_owned),
        agent: client.clone(),
    };
    let wait = a["wait"].as_f64().unwrap_or(5.);
    let mut args = a.clone();
    args["connection_id"] = json!(conn);
    let op = op.to_owned();
    let start = std::thread::Builder::new()
        .name("pty-file-request".into())
        .spawn(move || {
            let result = (|| {
                slot.wait(|| worker.task.cancel.load(Ordering::Acquire))?;
                worker.check()?;
                worker.task.state.lock().unwrap().info["status"] = json!("running");
                worker.execute(&op, &args)
            })();
            let lost = {
                let g = session.lock().unwrap();
                g.phase == "disconnected"
                    || g.connection_id.as_deref() != Some(worker.task.connection.as_str())
            };
            worker.task.finish(result, lost);
            drop(slot);
        });
    if let Err(e) = start {
        task.finish(Err(e.into()), false);
    }
    Ok(task.response(wait, false))
}

struct Worker {
    task: Arc<Task>,
    hub: Arc<Hub>,
    registry: Arc<Registry>,
    bearer: Option<String>,
    agent: Identity,
}
impl Worker {
    fn check(&self) -> Result<()> {
        ensure!(!self.task.cancel.load(Ordering::Acquire), "文件任务已取消");
        require_window()?;
        let s = self.hub.get(&self.task.session)?;
        let g = s.lock().unwrap();
        ensure!(
            g.phase != "disconnected"
                && g.connection_id.as_deref() == Some(self.task.connection.as_str())
                && self.agent.session(&g.status()),
            "连接已改变或无权限"
        );
        if let Some(token) = &self.bearer {
            drop(self.registry.guard(token, &self.hub.dir, &self.agent)?);
        }
        Ok(())
    }
    fn send(&self, op: &str, a: &Value) -> Result<Value> {
        self.check()?;
        self.hub.file_action(&self.task.session, op, a)
    }
    fn progress(&self, bytes: u64, total: u64) {
        let mut s = self.task.state.lock().unwrap();
        s.info["bytes"] = json!(bytes);
        s.info["total"] = json!(total);
    }
    fn execute(&self, op: &str, a: &Value) -> Result<Value> {
        match op {
            "list" => {
                ensure!(a.get("offset").is_none_or(Value::is_u64), "无效分页偏移");
                self.send(
                    if a.get("query").is_some() {
                        "file-search"
                    } else {
                        "file-list"
                    },
                    a,
                )
            }
            "read" => {
                let mut req = a.clone();
                req["version"] = json!(true);
                let page = files::preview(&self.hub, &self.task.session, &req)?;
                self.progress(
                    page["length"].as_u64().unwrap_or(0),
                    page["size"].as_u64().unwrap_or(0),
                );
                Ok(page)
            }
            "write" => {
                let old = if let Some(expected) = a["sha256"].as_str() {
                    let current = files::action(&self.hub, &self.task.session, "file-open", a)?;
                    ensure!(
                        current["sha256"] == expected,
                        "远端文件版本已变更，请重新读取并核对"
                    );
                    current["text"].as_str().context("缺少原文")?.to_owned()
                } else {
                    String::new()
                };
                let text = a["text"].as_str().context("缺少文件内容")?;
                {
                    let mut state = self.task.state.lock().unwrap();
                    state.diff = change(&old, text);
                    state.info["has_diff"] = json!(!state.diff.is_empty());
                }
                self.upload(a, text.as_bytes(), text.len() as u64)
            }
            "upload" | "download" => {
                let name = a["local_name"].as_str().context("缺少文件名")?;
                let folder = exchange(&self.hub.dir, &self.agent.id, op)?;
                let path = folder.join(name);
                if op == "download" {
                    ensure!(path.symlink_metadata().is_err(), "本地文件已存在，拒绝覆盖");
                    let mut local = NamedTempFile::new_in(&folder)?;
                    let result = self.download(a, &mut local)?;
                    self.check()?;
                    ensure!(
                        exchange(&self.hub.dir, &self.agent.id, op)? == folder,
                        "交换目录已变化"
                    );
                    local
                        .persist_noclobber(path)
                        .map_err(|e| e.error)
                        .context("下载发布失败，请确认本地目标没有同名文件")?;
                    Ok(result)
                } else {
                    let input = open_source(&path)?;
                    let size = input.metadata()?.len();
                    self.upload(a, input, size)
                }
            }
            _ => bail!("未知文件操作"),
        }
    }
    fn upload(&self, a: &Value, mut input: impl Read, total: u64) -> Result<Value> {
        self.progress(0, total);
        let mut req =
            json!({"connection_id":self.task.connection,"path":a["path"],"sha256":a["sha256"]});
        let start = self.send(
            if a["sha256"].is_string() {
                "file-edit"
            } else {
                "file-upload"
            },
            &req,
        )?;
        req["id"] = start["id"].clone();
        let result = (|| -> Result<Value> {
            let mut bytes = 0;
            let mut buf = vec![0u8; CHUNK];
            let mut digest = Sha256::new();
            loop {
                let n = input.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                bytes += n as u64;
                ensure!(bytes <= total, "本地文件已变化，请检查源文件");
                digest.update(&buf[..n]);
                req["data"] = json!(STANDARD.encode(&buf[..n]));
                self.send("file-write", &req)?;
                self.progress(bytes, total);
            }
            ensure!(bytes == total, "本地文件已变化，请检查源文件");
            let hash = format!("{:x}", digest.finalize());
            req["expected_sha256"] = json!(hash);
            let mut v = self.send("file-finish", &req)?;
            ensure!(v["sha256"] == hash, "未收到完整校验结果，请核对远端状态");
            v["changed"] = json!(true);
            v["verified"] = json!(true);
            Ok(v)
        })();
        if result.is_err() {
            let _ = self.hub.file_action(&self.task.session, "file-abort", &req);
        }
        result
    }
    fn download(&self, a: &Value, local: &mut NamedTempFile) -> Result<Value> {
        let mut req = json!({"connection_id":self.task.connection,"path":a["path"],"verify":true});
        let start = self.send("file-download", &req)?;
        req["id"] = start["id"].clone();
        let result = (|| -> Result<Value> {
            let total = start["size"].as_u64().context("缺少文件长度")?;
            let mut bytes = 0;
            let mut digest = Sha256::new();
            self.progress(0, total);
            loop {
                let part = self.send("file-read", &req)?;
                if part["eof"] == true {
                    let hash = format!("{:x}", digest.finalize());
                    ensure!(
                        bytes == total && part["sha256"] == hash,
                        "下载校验失败，未发布文件"
                    );
                    local.as_file().sync_all()?;
                    return Ok(json!({"sha256":hash,"verified":true,"size":bytes}));
                }
                let data = STANDARD.decode(part["data"].as_str().context("缺少文件数据")?)?;
                bytes += data.len() as u64;
                ensure!(
                    !data.is_empty() && data.len() <= CHUNK && bytes <= total,
                    "远端文件已变化，请核对文件"
                );
                digest.update(&data);
                local.write_all(&data)?;
                self.progress(bytes, total);
            }
        })();
        if result.is_err() {
            let _ = self.hub.file_action(&self.task.session, "file-abort", &req);
        }
        result
    }
}

fn change(before: &str, after: &str) -> String {
    if before == after {
        return String::new();
    }
    let left = before.split_inclusive('\n').collect::<Vec<_>>();
    let right = after.split_inclusive('\n').collect::<Vec<_>>();
    let start = left.iter().zip(&right).take_while(|(a, b)| a == b).count();
    let same_tail = left[start..]
        .iter()
        .rev()
        .zip(right[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut diff = format!("@@ 第 {} 行 @@\n", start + 1);
    for (sign, lines) in [
        ('-', &left[start..left.len() - same_tail]),
        ('+', &right[start..right.len() - same_tail]),
    ] {
        for line in lines {
            diff.push(sign);
            diff.push_str(line);
            if !line.ends_with('\n') {
                diff.push_str("\n\\ 文件末尾无换行\n");
            }
        }
    }
    diff
}

// Deliberately no directory creation. A user enables just the direction(s)
// they want by creating exchange/<agent_id>/{upload,download}, separately.
// Nothing supplied by an MCP caller is ever interpreted as a local path.
fn safe_name(name: &str) -> Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "AUX" | "PRN" | "CON" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            n.chars().count() == 1 && n.chars().all(|c| c.is_ascii_digit() || "¹²³".contains(c))
        })
    });
    ensure!(
        !device
            && !name.is_empty()
            && name.len() <= 255
            && !name.ends_with([' ', '.'])
            && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
            && !name.chars().any(char::is_control),
        "本地只允许交换目录中的单个安全文件名"
    );
    Ok(())
}
fn regular(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
}
fn exchange(base: &Path, id: &str, direction: &str) -> Result<PathBuf> {
    ensure!(
        !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric()),
        "无效 Agent 标识"
    );
    let mut path = base.canonicalize()?;
    for part in ["exchange", id, direction] {
        path.push(part);
        let meta = path.symlink_metadata().with_context(|| {
            format!("本机未授权，请由用户在垒桥数据目录创建 exchange/{id}/{direction}")
        })?;
        ensure!(meta.is_dir() && regular(&meta), "交换目录不能使用链接");
    }
    Ok(path)
}
fn open_source(path: &Path) -> Result<File> {
    let source = path
        .symlink_metadata()
        .context("请先将文件放入本机授权的上传目录")?;
    ensure!(
        source.is_file() && regular(&source),
        "只允许上传普通文件，不支持链接"
    );
    let file = File::open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && regular(&meta), "本机源文件已变化");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.nlink() == 1 && meta.ino() == source.ino() && meta.dev() == source.dev(),
            "不支持硬链接或已替换的源文件"
        );
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::{change, exchange, safe_name};
    #[test]
    fn names_are_portable_and_non_traversing() {
        for bad in [
            "../private",
            r"..\x",
            r"c:\tmp",
            "file:stream",
            "NUL.txt",
            "COM3",
            "LPT¹.dat",
            "test. ",
            "..",
            "/tmp",
            "foo\0bar",
        ] {
            assert!(safe_name(bad).is_err(), "{bad}");
        }
        assert!(safe_name("合同 v2.json").is_ok());
    }
    #[test]
    fn exchange_requires_opt_in() {
        let d = tempfile::tempdir().unwrap();
        assert!(exchange(d.path(), "a", "upload").is_err());
        std::fs::create_dir_all(d.path().join("exchange/a/upload")).unwrap();
        assert!(exchange(d.path(), "a", "upload").is_ok());
        assert!(exchange(d.path(), "a", "download").is_err());
        assert!(exchange(d.path(), "b", "upload").is_err());
        assert!(exchange(d.path(), "..", "upload").is_err());
    }
    #[test]
    fn diff_keeps_line_end_changes() {
        let diff = change("a\nb\n", "a\nb");
        assert!(diff.contains("-b\n+b\n\\ 文件末尾无换行"));
        assert_eq!(change("a", "a"), "");
    }
}
