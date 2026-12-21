// A batch belongs to a single SSH connection, even while another tab is active.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{Read, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

#[derive(Clone)]
pub(super) struct Task {
    pub local: PathBuf,
    pub remote: String,
    pub upload: bool,
    pub folder: bool,
}
#[derive(Default)]
pub(super) struct Center {
    jobs: HashMap<String, Arc<Progress>>,
}
#[derive(Default)]
pub(super) struct Progress {
    bytes: AtomicU64,
    cancelled: AtomicBool,
    info: Mutex<Info>,
}
#[derive(Clone, Debug)]
enum FollowUp {
    Folder(PathBuf),
    Remote(String),
    Retry,
}

#[derive(Debug)]
struct Receipt {
    id: u64,
    message: String,
    action: Option<FollowUp>,
}
fn suggestion(error: &str) -> &'static str {
    if ["权限", "Permission denied", "Access is denied", "拒绝访问"]
        .iter()
        .any(|s| error.contains(s))
    {
        "检查源文件读取权限和目标目录写入权限"
    } else if ["空间", "No space", "磁盘"]
        .iter()
        .any(|s| error.contains(s))
    {
        "检查文件大小和目标磁盘剩余空间"
    } else if ["取消", "已变化", "已改变", "断开", "超时"]
        .iter()
        .any(|s| error.contains(s))
    {
        "先核对目标文件是否完整，再决定是否重试"
    } else {
        "核对源文件和目标目录，等终端空闲后再试"
    }
}
#[derive(Default)]
struct Info {
    batch: uuid::Uuid,
    task_serial: u64,
    serial: u64,
    pending: VecDeque<Task>,
    failures: Vec<(u64, Task)>,
    rows: VecDeque<Receipt>,
    done: usize,
    skipped: usize,
    current: String,
    start: Option<Instant>,
    size: u64,
    conflict: bool,
    apply_all: bool,
    policy: String,
    active: bool,
    uploads: Vec<String>,
}
impl Info {
    fn record(&mut self, message: String, action: Option<FollowUp>) {
        self.serial += 1;
        self.rows.push_front(Receipt {
            id: self.serial,
            message,
            action,
        });
        self.rows.truncate(100);
    }
    fn failed(&mut self, task: Task, error: &str) {
        self.record(
            format!("{} · {error}\n{}", task.remote, suggestion(error)),
            Some(FollowUp::Retry),
        );
        self.failures.push((self.serial, task));
    }
    fn retry(&mut self, id: Option<u64>) -> bool {
        if self.active || self.failures.is_empty() {
            return false;
        }
        if let Some(id) = id {
            let Some(i) = self.failures.iter().position(|(n, _)| *n == id) else {
                return false;
            };
            let (_, task) = self.failures.remove(i);
            self.pending.push_back(task);
        } else {
            self.pending.extend(self.failures.drain(..).map(|(_, t)| t));
        }
        self.rows.retain(|r| {
            !matches!(r.action, Some(FollowUp::Retry)) || id.is_some_and(|n| n != r.id)
        });
        self.uploads.extend(
            self.pending
                .iter()
                .filter(|t| t.upload)
                .map(|t| t.remote.clone()),
        );
        self.policy.clear();
        self.apply_all = false;
        self.active = true;
        // Invalidate callbacks retained by the previous attempt.
        self.batch = uuid::Uuid::new_v4();
        true
    }
    fn scope(&self) -> String {
        format!("fs-queue-{}-{}-", self.batch, self.task_serial)
    }
    fn complete(&mut self, task: &Task, name: String) {
        self.done += 1;
        let action = if task.upload {
            Some(FollowUp::Remote(name.clone()))
        } else if task.folder {
            Some(FollowUp::Folder(task.local.clone()))
        } else {
            task.local
                .parent()
                .map(|p| FollowUp::Folder(p.to_path_buf()))
        };
        self.record(format!("完成  {name}"), action);
    }
}
impl Progress {
    fn check(&self) -> Result<()> {
        ensure!(!self.cancelled.load(Ordering::Acquire), "传输已取消");
        Ok(())
    }
    fn policy(&self) -> Result<String> {
        loop {
            self.check()?;
            {
                let mut s = self.info.lock().unwrap();
                if !s.policy.is_empty() {
                    s.conflict = false;
                    if s.apply_all {
                        return Ok(s.policy.clone());
                    }
                    return Ok(std::mem::take(&mut s.policy));
                }
                s.conflict = true;
            }
            std::thread::sleep(Duration::from_millis(90));
        }
    }
    fn enqueue(&self, task: Task) {
        self.info.lock().unwrap().pending.push_back(task);
    }
    fn run(&self, client: &Endpoint, base: &Value) {
        loop {
            let task = {
                let mut info = self.info.lock().unwrap();
                if self.cancelled.load(Ordering::Relaxed) || info.pending.is_empty() {
                    if !info.pending.is_empty() {
                        for task in std::mem::take(&mut info.pending) {
                            info.failed(task, "已取消");
                        }
                    }
                    info.conflict = false;
                    info.active = false;
                    break;
                }
                let task = info.pending.pop_front().unwrap();
                info.task_serial += 1;
                info.current = task.remote.clone();
                info.size = 0;
                info.start = Some(Instant::now());
                task
            };
            let result = transfer_one(client, base.clone(), &task, self);
            let mut info = self.info.lock().unwrap();
            match result {
                Ok(Some(name)) => {
                    info.complete(&task, name);
                }
                Ok(None) => {
                    info.skipped += 1;
                    info.record(format!("跳过  {}", task.remote), None);
                }
                Err(e) => {
                    info.failed(task, &e.to_string());
                }
            }
        }
    }
}
fn join(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}
pub(super) fn safe_basename(name: &str) -> Result<&str> {
    ensure!(
        !matches!(name, "" | "." | "..")
            && !name.contains(['/', '\\', '\0'])
            && Path::new(name).file_name().is_some(),
        "不安全的文件名"
    );
    #[cfg(windows)]
    {
        let stem = name
            .split('.')
            .next()
            .unwrap()
            .trim_end()
            .to_ascii_uppercase();
        ensure!(
            !name.contains([':', '*', '?', '"', '<', '>', '|'])
                && !name.ends_with([' ', '.'])
                && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4),
            "Windows 文件名无效"
        );
    }
    Ok(name)
}
fn directory(client: &Endpoint, mut args: Value, task: &Task, progress: &Progress) -> Result<()> {
    if task.upload {
        args["parents"] = json!(true);
        client.action("file-mkdir", &args)?;
        for item in fs::read_dir(&task.local)? {
            progress.check()?;
            let entry = item?;
            let file_type = entry.file_type()?;
            if !file_type.is_file() && !file_type.is_dir() {
                progress
                    .info
                    .lock()
                    .unwrap()
                    .record(format!("略过链接或设备  {}", entry.path().display()), None);
                continue;
            }
            let name = entry.file_name();
            progress.enqueue(Task {
                remote: join(
                    &task.remote,
                    safe_basename(name.to_str().context("文件名不是 UTF-8")?)?,
                ),
                local: entry.path(),
                upload: true,
                folder: file_type.is_dir(),
            });
        }
    } else {
        if task.local.symlink_metadata().is_ok() || task.local.try_exists()? {
            ensure!(
                task.local.symlink_metadata()?.file_type().is_dir(),
                "目标不是普通目录"
            );
        } else {
            fs::create_dir(&task.local)?;
        }
        let mut offset = 0;
        loop {
            progress.check()?;
            args["offset"] = json!(offset);
            let list = client.action("file-list", &args)?;
            for item in items(&list["entries"]) {
                let name = safe_basename(str_at(item, "name"))?;
                if item["link"] == true || (item["file"] != true && item["directory"] != true) {
                    progress
                        .info
                        .lock()
                        .unwrap()
                        .record(format!("略过链接或设备  {name}"), None);
                    continue;
                }
                progress.enqueue(Task {
                    remote: join(&task.remote, name),
                    local: task.local.join(name),
                    upload: false,
                    folder: item["directory"] == true,
                });
            }
            if list["limited"] != true {
                break;
            }
            offset = list["next_offset"]
                .as_u64()
                .filter(|n| *n > offset)
                .context("无法读取下一页")?;
        }
    }
    Ok(())
}
fn transfer_one(
    client: &Endpoint,
    mut args: Value,
    task: &Task,
    progress: &Progress,
) -> Result<Option<String>> {
    progress.check()?;
    progress.bytes.store(0, Ordering::Relaxed);
    args["path"] = json!(task.remote);
    let mut path = task.local.clone();
    if task.upload {
        let meta = path.symlink_metadata()?;
        ensure!(
            if task.folder {
                meta.file_type().is_dir()
            } else {
                meta.file_type().is_file()
            },
            "仅支持普通文件和目录"
        );
        progress.info.lock().unwrap().size = meta.len();
    }
    if task.folder {
        directory(client, args, task, progress)?;
        return Ok(Some(task.remote.clone()));
    }
    let mut overwrite = false;
    let begin = if task.upload {
        args["conflict"] = json!("ask");
        let mut b = client.action("file-upload", &args)?;
        if b["conflict"] == true {
            let choice = progress.policy()?;
            if choice == "skip" {
                return Ok(None);
            }
            args["conflict"] = json!(choice);
            b = client.action("file-upload", &args)?;
        }
        if b["skipped"] == true {
            return Ok(None);
        }
        b
    } else {
        if path.symlink_metadata().is_ok() || path.try_exists()? {
            match progress.policy()?.as_str() {
                "skip" => return Ok(None),
                "rename" => {
                    let parent = path.parent().context("无效目录")?;
                    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                    let ext = path
                        .extension()
                        .map(|e| format!(".{}", e.to_string_lossy()))
                        .unwrap_or_default();
                    path = (1..=9999)
                        .map(|n| parent.join(format!("{stem} ({n}){ext}")))
                        .find(|p| !p.exists())
                        .context("无法自动命名")?;
                }
                "overwrite" => {
                    ensure!(path.symlink_metadata()?.is_file(), "不能覆盖目录或链接");
                    overwrite = true;
                }
                _ => anyhow::bail!("未选择冲突操作"),
            }
        }
        let b = client.action("file-download", &args)?;
        progress.info.lock().unwrap().size = b["size"].as_u64().unwrap_or(0);
        b
    };
    ensure!(begin["id"].is_string(), "传输未就绪");
    args["id"] = begin["id"].clone();
    progress.info.lock().unwrap().start = Some(Instant::now());
    let result = (|| -> Result<Option<String>> {
        if task.upload {
            let mut file = File::open(path)?;
            let src = file.metadata()?;
            let chunk = begin["chunk_size"]
                .as_u64()
                .filter(|n| (1..=128 * 1024).contains(n))
                .context("无效的分块大小")?;
            let mut buf = vec![0; chunk as usize];
            loop {
                progress.check()?;
                let n = file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                args["data"] = json!(STANDARD.encode(&buf[..n]));
                client.action("file-write", &args)?;
                progress.bytes.fetch_add(n as u64, Ordering::Relaxed);
            }
            progress.check()?;
            let end = file.metadata()?;
            ensure!(
                progress.bytes.load(Ordering::Relaxed) == src.len()
                    && end.len() == src.len()
                    && end.modified().ok() == src.modified().ok(),
                "上传时本机文件已改变，请重新上传"
            );
            client.action("file-finish", &args)?;
            Ok(Some(
                begin["path"].as_str().unwrap_or(&task.remote).to_owned(),
            ))
        } else {
            let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("无效保存路径")?)?;
            loop {
                progress.check()?;
                let part = client.action("file-read", &args)?;
                if part["eof"] == true {
                    break;
                }
                let bytes = STANDARD.decode(part["data"].as_str().context("无效文件分块")?)?;
                temp.write_all(&bytes)?;
                progress
                    .bytes
                    .fetch_add(bytes.len() as u64, Ordering::Relaxed);
            }
            progress.check()?;
            ensure!(
                begin["size"].as_u64() == Some(progress.bytes.load(Ordering::Relaxed)),
                "远端文件大小发生变化，已放弃下载"
            );
            temp.as_file().sync_all()?;
            if overwrite {
                temp.persist(&path)?;
            } else {
                temp.persist_noclobber(&path)?;
            }
            Ok(Some(path.display().to_string()))
        }
    })();
    if result.is_err() {
        let _ = client.action("file-abort", &args);
    }
    result
}

pub(super) fn bytes(n: u64) -> String {
    if n >= 1048576 {
        format!("{:.1} MiB", n as f64 / 1048576.)
    } else if n >= 1024 {
        format!("{:.1} KiB", n as f64 / 1024.)
    } else {
        format!("{n} B")
    }
}
impl View {
    pub(super) fn file_loss_risks(&self, session_id: Option<&str>, cx: &App) -> Vec<String> {
        let mut warnings = Vec::new();
        if session_id.is_none_or(|id| id == self.selected) {
            let current = str_at(&self.state, "name");
            if self.file_dirty(cx) {
                warnings.push(format!("{current} 有尚未保存的远端文件修改"));
            }
            if self.pending_upload() {
                warnings.push(format!("{current} 有等待上传的文件"));
            }
        }
        for session in &self.sessions {
            if session_id.is_some_and(|id| session["session_id"] != id) {
                continue;
            }
            if self
                .transfers
                .jobs
                .get(str_at(session, "connection_id"))
                .is_some_and(|p| p.info.lock().unwrap().active)
            {
                warnings.push(format!("{} 正在传输文件", str_at(session, "name")));
            }
        }
        warnings
    }
    fn progress(&self) -> Option<&Arc<Progress>> {
        self.transfers.jobs.get(self.connection.as_str()?)
    }
    pub(super) fn transferring(&self) -> bool {
        self.progress()
            .is_some_and(|p| p.info.lock().unwrap().active)
    }
    pub(super) fn update_transfers(&mut self, cx: &mut Context<Self>) {
        self.transfers.jobs.retain(|id, p| {
            if self
                .sessions
                .iter()
                .any(|s| s["connection_id"] == id.as_str() && s["state"] != "disconnected")
            {
                true
            } else {
                p.cancelled.store(true, Ordering::Release);
                false
            }
        });
        let Some(p) = self.progress() else { return };
        let mut s = p.info.lock().unwrap();
        if s.active {
            cx.notify();
        } else if !s.uploads.is_empty()
            && self.state["file_operation"] != true
            && self.state["waiting_for_password"] != true
            && (self.state["state"] == "ready" || self.state["manual_file_ready"] == true)
            && !self.files.busy
            && self.files.open
            && !self.files.path().is_empty()
            && self.dialog == Dialog::None
        {
            let uploads = std::mem::take(&mut s.uploads);
            drop(s);
            self.refresh_after_upload(&uploads, cx);
        }
    }
    pub(super) fn start_batch(&mut self, tasks: Vec<Task>, cx: &mut Context<Self>) {
        if tasks.is_empty() || self.transferring() {
            return;
        }
        let Some(key) = self.connection.as_str() else {
            return;
        };
        let progress = Arc::new(Progress::default());
        {
            let mut s = progress.info.lock().unwrap();
            s.active = true;
            s.batch = uuid::Uuid::new_v4();
            s.uploads = tasks
                .iter()
                .filter(|t| t.upload)
                .map(|t| t.remote.clone())
                .collect();
            s.pending = tasks.into();
        }
        self.transfers.jobs.insert(key.into(), progress.clone());
        self.run_batch(progress, cx);
    }
    fn run_batch(&mut self, progress: Arc<Progress>, cx: &mut Context<Self>) {
        let Some(key) = self.connection.as_str() else {
            return;
        };
        let client = self.endpoint.clone();
        let args = json!({"session_id":self.selected,"connection_id":key});
        self.files.tasks = true;
        cx.background_executor()
            .spawn(async move {
                progress.run(&client, &args);
            })
            .detach();
        cx.notify();
    }
    pub(super) fn queue_action(&mut self, id: &str, cx: &mut Context<Self>) -> Result<()> {
        if id == "fs-jobs" {
            self.files.tasks = !self.files.tasks;
            return Ok(());
        }
        let ready = self.files_ready();
        let Some(p) = self.progress().cloned() else {
            return Ok(());
        };
        let mut s = p.info.lock().unwrap();
        let Some(action) = id.strip_prefix(&s.scope()) else {
            return Ok(());
        };
        match action {
            "stop" if s.active => p.cancelled.store(true, Ordering::Release),
            "all" if s.conflict => s.apply_all = !s.apply_all,
            "overwrite" | "rename" | "skip" if s.conflict && s.policy.is_empty() => {
                s.policy = action.to_owned()
            }
            _ => {
                let id = action.parse::<u64>().ok();
                let operation = if action == "retry" {
                    Some(FollowUp::Retry)
                } else {
                    s.rows
                        .iter()
                        .find(|r| Some(r.id) == id)
                        .and_then(|r| r.action.clone())
                };
                match operation {
                    Some(FollowUp::Folder(path)) => {
                        drop(s);
                        ensure!(path.is_dir(), "本机下载目录已移动或删除");
                        cx.open_with_system(&path);
                    }
                    Some(FollowUp::Remote(path)) if ready => {
                        drop(s);
                        self.reveal_remote_path(&path, "/", None, cx)?;
                    }
                    Some(FollowUp::Retry) if ready && s.retry(id) => {
                        p.cancelled.store(false, Ordering::Release);
                        drop(s);
                        self.run_batch(p, cx);
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
    pub(super) fn queue_panel(&self, cx: &Context<Self>) -> Div {
        let mut panel = div()
            .border_t_1()
            .border_color(rgb(self.theme.color("border")))
            .px(px(10.))
            .py(px(7.))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.));
        let Some(p) = self.progress() else {
            return panel.child("暂无传输任务");
        };
        let ready = self.files_ready();
        let s = p.info.lock().unwrap();
        let scope = s.scope();
        panel = panel.child(self.label(
            format!(
                "完成 {}   待传 {}   跳过 {}   失败 {}",
                s.done,
                s.pending.len(),
                s.skipped,
                s.failures.len()
            ),
            "secondary",
            11.,
        ));
        if s.active {
            panel = panel.child(self.label(s.current.clone(), "text", 11.).truncate());
            if s.conflict {
                panel = panel
                    .child(self.label("目标文件已存在", "amber", 12.))
                    .child(self.btn(
                        format!("{scope}all"),
                        if s.apply_all {
                            "☑ 应用于本批次"
                        } else {
                            "☐ 应用于本批次"
                        },
                        "bare",
                        true,
                        cx,
                    ))
                    .child(
                        div().flex().gap(px(3.)).children(
                            [
                                ("overwrite", "覆盖"),
                                ("skip", "跳过"),
                                ("rename", "自动改名"),
                            ]
                            .map(|(op, label)| {
                                self.btn(format!("{scope}{op}"), label, "", true, cx)
                            }),
                        ),
                    );
            } else {
                let n = p.bytes.load(Ordering::Relaxed);
                let rate = n as f64 / s.start.map_or(1., |i| i.elapsed().as_secs_f64().max(0.1));
                let eta = if rate > 0. && s.size > 0 {
                    format!(
                        "约 {} 秒",
                        (s.size.saturating_sub(n) as f64 / rate).ceil() as u64
                    )
                } else {
                    String::new()
                };
                panel = panel
                    .child(self.label(
                        format!(
                            "{} / {}   {}/s  {eta}",
                            bytes(n),
                            bytes(s.size),
                            bytes(rate as u64)
                        ),
                        "muted",
                        11.,
                    ))
                    .child(
                        div().h(px(3.)).bg(rgb(self.theme.color("hover"))).child(
                            div()
                                .h_full()
                                .bg(rgb(self.theme.color("green")))
                                .w(relative((n as f32 / s.size.max(1) as f32).min(1.))),
                        ),
                    );
            }
            panel = panel.child(self.btn(format!("{scope}stop"), "取消传输", "", true, cx));
        } else if !s.failures.is_empty() {
            panel = panel.child(self.btn(format!("{scope}retry"), "重试失败项", "", ready, cx));
        }
        panel.child(
            div()
                .id("queue-rows")
                .max_h(px(112.))
                .overflow_y_scroll()
                .children(s.rows.iter().map(|r| {
                    let error = matches!(r.action, Some(FollowUp::Retry));
                    let mut row = div().flex().items_center().gap(px(4.)).py(px(2.)).child(
                        self.label(
                            r.message.clone(),
                            if error { "danger" } else { "muted" },
                            11.,
                        )
                        .line_height(px(16.))
                        .min_w_0()
                        .flex_1()
                        .overflow_hidden(),
                    );
                    if let Some(action) = &r.action {
                        let (label, enabled) = match action {
                            FollowUp::Folder(_) => ("打开目录", true),
                            FollowUp::Remote(_) => ("定位", ready),
                            FollowUp::Retry => ("重试", ready),
                        };
                        row = row.child(
                            self.btn(format!("{scope}{}", r.id), label, "", enabled, cx)
                                .h(px(22.))
                                .px(px(5.))
                                .tooltip(hover_tip(r.message.clone(), self.theme)),
                        );
                    }
                    row
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Endpoint, FollowUp, Info, Progress, Task, safe_basename, transfer_one};
    use anyhow::{Context, Result};
    use serde_json::json;
    use std::{fs, path::PathBuf, sync::atomic::Ordering};

    #[test]
    fn retry_one_preserves_other_failures_and_invalidates_previous_actions() {
        let mut s = Info::default();
        for name in ["a", "b"] {
            s.failed(
                Task {
                    remote: format!("/{name}"),
                    local: name.into(),
                    upload: true,
                    folder: false,
                },
                "Permission denied",
            );
        }
        let id = s.rows[0].id;
        assert!(s.rows[0].message.contains("权限"));
        let scope = s.scope();
        assert!(s.retry(Some(id)));
        assert_ne!(scope, s.scope());
        assert_eq!(s.pending.len(), 1);
        assert_eq!(s.pending[0].remote, "/b");
        assert_eq!(s.failures.len(), 1);
        assert_eq!(s.failures[0].1.remote, "/a");
        assert_eq!(s.rows.len(), 1);
        assert!(!s.retry(None));
        s.active = false;
        assert!(!s.retry(Some(id)));
        assert!(s.retry(None));
    }
    #[test]
    fn receipts_use_picked_local_folder_and_actual_remote_filename() {
        let mut s = Info::default();
        let mut t = Task {
            remote: "/x.txt".into(),
            local: PathBuf::from("chosen").join("x.txt"),
            folder: false,
            upload: false,
        };
        s.complete(&t, "x.1.txt".into());
        assert!(
            matches!(&s.rows[0].action,Some(FollowUp::Folder(p)) if p==std::path::Path::new("chosen"))
        );
        t.upload = true;
        s.complete(&t, "/x.2.txt".into());
        assert!(matches!(&s.rows[0].action,Some(FollowUp::Remote(p)) if p=="/x.2.txt"));
    }
    #[test]
    fn untrusted_names_cannot_escape_the_chosen_folder() {
        for bad in ["..", ".", "/tmp", r"dir\name", "dir/name", "a\0b", ""] {
            assert!(safe_basename(bad).is_err());
        }
        assert_eq!(safe_basename("测试 a.txt").unwrap(), "测试 a.txt");
    }
    #[test]
    fn conflicts_apply_once_or_to_the_whole_batch() -> Result<()> {
        let p = Progress::default();
        p.info.lock().unwrap().policy = "skip".into();
        assert_eq!(p.policy()?, "skip");
        assert_eq!(p.info.lock().unwrap().policy, "");
        p.info.lock().unwrap().apply_all = true;
        p.info.lock().unwrap().policy = "rename".into();
        assert_eq!(p.policy()?, "rename");
        assert_eq!(p.policy()?, "rename");
        p.cancelled.store(true, Ordering::Release);
        assert!(p.policy().is_err());
        Ok(())
    }
    // Requires a disposable account and an empty scratch folder on the fixture.
    #[test]
    #[ignore = "requires a running loopback fixture"]
    fn native_picker_transfer_round_trip() -> Result<()> {
        let dir = PathBuf::from(std::env::var("BASTION_FILE_TEST_HOME")?);
        let endpoint = Endpoint::find(&dir).context("fixture unavailable")?;
        let session = std::env::var("BASTION_FILE_TEST_SESSION")?;
        let state = endpoint.action("snapshot", &json!({"session_id":session}))?;
        let remote = format!(
            "{}/{}",
            std::env::var("BASTION_FILE_TEST_REMOTE")?,
            uuid::Uuid::new_v4()
        );
        let args = json!({"session_id":session,"connection_id":state["connection_id"]});
        let local = tempfile::tempdir()?;
        let src = local.path().join("src");
        let dst = local.path().join("dst");
        fs::create_dir_all(src.join("空目录"))?;
        fs::create_dir_all(src.join("子目录"))?;
        let data: Vec<_> = (0..300_123).map(|i| (i % 256) as u8).collect();
        fs::write(src.join("子目录/a.bin"), &data)?;
        fs::write(src.join("x.txt"), b"first")?;
        for (upload, local) in [(true, &src), (false, &dst)] {
            let p = Progress::default();
            p.enqueue(Task {
                remote: remote.clone(),
                local: local.clone(),
                upload,
                folder: true,
            });
            p.run(&endpoint, &args);
            let s = p.info.lock().unwrap();
            assert_eq!(s.failures.len(), 0, "{:?}", s.rows);
            assert_eq!(s.done, 5);
        }
        assert!(dst.join("空目录").is_dir());
        assert_eq!(fs::read(dst.join("子目录/a.bin"))?, data);
        let p = Progress::default();
        let task = Task {
            remote: format!("{remote}/x.txt"),
            local: src.join("x.txt"),
            upload: true,
            folder: false,
        };
        fs::write(&task.local, b"second")?;
        p.info.lock().unwrap().policy = "skip".into();
        assert!(transfer_one(&endpoint, args.clone(), &task, &p)?.is_none());
        let down = Task {
            upload: false,
            local: dst.join("x.txt"),
            ..task.clone()
        };
        p.info.lock().unwrap().policy = "rename".into();
        transfer_one(&endpoint, args.clone(), &down, &p)?;
        assert_eq!(fs::read(dst.join("x (1).txt"))?, b"first");
        for op in [&task, &down] {
            p.info.lock().unwrap().policy = "overwrite".into();
            transfer_one(&endpoint, args.clone(), op, &p)?;
        }
        assert_eq!(fs::read(dst.join("x.txt"))?, b"second");
        p.enqueue(task);
        p.cancelled.store(true, Ordering::Release);
        p.run(&endpoint, &args);
        assert_eq!(p.info.lock().unwrap().failures.len(), 1);
        let retry = Progress::default();
        retry.enqueue(p.info.lock().unwrap().failures.pop().unwrap().1);
        retry.info.lock().unwrap().policy = "rename".into();
        retry.run(&endpoint, &args);
        assert_eq!(retry.info.lock().unwrap().done, 1);
        Ok(())
    }
}
