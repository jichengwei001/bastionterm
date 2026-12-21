//! One FIFO per live PTY. The queue is dropped on reconnect. A job's end
//! marker alone isn't permission to write another command: wait for Bash's
//! prompt hook, including its cwd update, before dispatching.
use super::*;

type Gate = Arc<dyn Fn(&Session) -> Result<()> + Send + Sync>;

struct Command {
    text: String,
    owner: String,
    cwd: Option<String>,
    authorize: Gate,
}

struct Request {
    id: String,
    name: String,
    command: Option<Command>,
}

#[derive(Default)]
pub(super) struct Queue {
    pending: VecDeque<Request>,
    file: Option<(String, std::thread::ThreadId)>,
    pub(super) paused: bool,
    pub(super) prompt: bool,
    pub(super) handoff: Option<Value>,
    pub(super) manual_pending: bool,
}

impl Queue {
    fn description(&self) -> Value {
        Value::Array(
            self.pending
                .iter()
                .map(|r| {
                    json!({"id":r.id, "agent_name":r.name,
            "kind":if r.command.is_some(){"command"}else{"file"}})
                })
                .collect(),
        )
    }
    pub(super) fn reserved(&self) -> bool {
        self.file.is_some()
    }
    pub(super) fn accessible(&self) -> bool {
        self.file
            .as_ref()
            .is_none_or(|(_, thread)| *thread == std::thread::current().id())
    }
}

impl Session {
    pub(super) fn cwd(&self) -> Option<&str> {
        self.files
            .cwd
            .as_ref()
            .and_then(|f| f["result"]["path"].as_str())
    }

    pub(super) fn queue_status(&self, result: &mut Value) {
        result["cwd"] = json!(self.cwd());
        result["paused"] = json!(self.queue.paused);
        result["can_release"] = json!(self.can_release());
        result["last_finished"] = json!(
            self.jobs
                .iter()
                .rev()
                .find(|j| j.ended.is_some())
                .map(|j| json!({"id":j.id,"status":j.status,"ok":j.code==Some(0)}))
        );
        result["handoff"] = json!(self.queue.handoff);
        result["queue_depth"] = json!(self.queue.pending.len());
        result["queue"] = self.queue.description();
        result["waiting_for"] = json!(if self.phase == "disconnected" {
            "disconnected"
        } else if self.sudo_prompt.is_some() {
            "password"
        } else if let Some(reason) = self.active().and_then(|j| j.prompt.waiting) {
            reason
        } else if self.manual {
            "human"
        } else if self.queue.paused {
            "paused"
        } else if self.files.id.is_some() || self.queue.reserved() {
            "file"
        } else if self.phase != "ready" || !self.queue.prompt {
            "busy"
        } else if !self.queue.pending.is_empty() {
            "queued"
        } else {
            "ready"
        });
    }

    pub fn set_paused(&mut self, paused: bool) -> Result<Value> {
        ensure!(
            matches!(self.phase.as_str(), "ready" | "busy" | "manual"),
            "请等待终端就绪"
        );
        self.queue.paused = paused;
        self.revision += 1;
        self.dispatch();
        Ok(self.status())
    }

    pub(crate) fn enqueue(
        &mut self,
        command: &str,
        cwd: Option<&str>,
        agent_id: &str,
        name: &str,
        gate: Gate,
    ) -> Result<String> {
        ensure!(!self.manual, "用户正在操作，请等待交还");
        ensure!(
            matches!(self.phase.as_str(), "ready" | "busy"),
            "主机未就绪，暂不能提交任务"
        );
        ensure!(
            !command.trim().is_empty() && command.len() <= 128000 && !command.contains('\0'),
            "命令不能为空、含 NUL 或超过 128 KB"
        );
        if let Some(path) = cwd {
            ensure!(
                path.starts_with('/') && !path.chars().any(char::is_control) && path.len() <= 16384,
                "工作目录必须为绝对路径，不能含控制字符"
            );
        }
        let cmd = Command {
            text: command.into(),
            owner: agent_id.into(),
            cwd: cwd.map(str::to_owned),
            authorize: gate,
        };
        let id = Uuid::new_v4().simple().to_string();
        self.insert_request(Request {
            id: id.clone(),
            name: name.into(),
            command: Some(cmd),
        })?;
        self.dispatch();
        Ok(id)
    }

    fn insert_request(&mut self, r: Request) -> Result<()> {
        ensure!(self.queue.pending.len() < 64, "等待队列已满，请稍后再试");
        self.queue.pending.push_back(r);
        self.revision += 1;
        Ok(())
    }

    pub(crate) fn owns_job(&self, id: &str, agent_id: &str) -> bool {
        self.jobs
            .iter()
            .any(|j| j.id == id && j.agent_id == agent_id)
            || self
                .queue
                .pending
                .iter()
                .any(|r| r.id == id && r.command.as_ref().is_some_and(|c| c.owner == agent_id))
    }

    pub(super) fn pending_result(&self, id: &str) -> Option<Value> {
        let (index, r) = self
            .queue
            .pending
            .iter()
            .enumerate()
            .find(|(_, r)| r.id == id && r.command.is_some())?;
        Some(
            json!({"id":id,"agent_name":r.name,"session_id":self.entry.session_id,"status":"queued",
            "position":index+1,"paused":self.queue.paused,"handoff":self.queue.handoff,"cwd":r.command.as_ref().and_then(|c|c.cwd.as_deref()),"owner":if self.manual{"human"}else{"agent"},
            "output":"","offset":0,"exit_code":null,"truncated":false,"next_action":"poll_same_id"}),
        )
    }

    fn available(&self) -> bool {
        !self.manual
            && !self.queue.paused
            && self.queue.prompt
            && !self.queue.reserved()
            && self.phase == "ready"
            && self.files.id.is_none()
    }

    // Authorization is rechecked here, not just when the HTTP request arrives.
    // Files are claimed by the local worker that holds their specific ticket.
    pub(super) fn dispatch(&mut self) {
        while self.available()
            && self
                .queue
                .pending
                .front()
                .is_some_and(|r| r.command.is_some())
        {
            let r = self.queue.pending.pop_front().unwrap();
            let c = r.command.as_ref().unwrap();
            let authorization = crate::service::require_window().and_then(|()| (c.authorize)(self));
            if let Err(e) = authorization {
                self.skipped(r, &format!("未执行，窗口或授权已改变 · {e}"));
                continue;
            }
            let result = self.start_job(&r.id, &c.text, c.cwd.as_deref(), &c.owner, &r.name);
            if let Err(e) = result {
                self.skipped(r, &format!("未发出 · {e}"));
                self.offline();
                return;
            }
        }
    }

    pub(super) fn cancel_pending(&mut self, id: &str) -> bool {
        let Some(i) = self
            .queue
            .pending
            .iter()
            .position(|r| r.id == id && r.command.is_some())
        else {
            return false;
        };
        let r = self.queue.pending.remove(i).unwrap();
        self.skipped(r, "已撤销，未执行");
        self.dispatch();
        true
    }

    fn skipped(&mut self, r: Request, reason: &str) {
        let Some(c) = r.command else { return };
        let timestamp = now();
        let mut output = Transcript::default();
        output.append(reason.as_bytes(), true);
        let j = Job {
            agent_id: c.owner,
            agent_name: r.name,
            id: r.id,
            original: c.text.clone(),
            command: c.text,
            cwd: c.cwd,
            started: timestamp,
            ended: Some(timestamp),
            begun: false,
            output,
            prompt: Default::default(),
            guidance: Some(crate::service::guidance(reason)),
            status: "cancelled",
            code: None,
            start_offset: None,
            end_offset: None,
        };
        // The last history entry is always the running foreground job.
        let index = self.jobs.len() - usize::from(self.active().is_some());
        self.jobs.insert(index, Arc::new(j));
        if self.jobs.len() > 20 {
            self.jobs.pop_front();
        }
        self.revision += 1;
    }

    pub(super) fn fail_pending(&mut self) {
        let queue = std::mem::take(&mut self.queue);
        for r in queue.pending {
            self.skipped(r, "连接已断开，排队任务未执行");
        }
    }
}

// A reservation lives across the whole segmented operation, including nested
// requests made by the editor or a transfer worker. Nothing is written by the
// worker until its ticket reaches the front of the *same* command FIFO.
pub(crate) struct FileSlot {
    session: Shared,
    connection: String,
    id: String,
}

pub(crate) fn queue_file_slot(
    s: &Shared,
    connection_id: &str,
    task_id: &str,
    agent_name: &str,
) -> Result<FileSlot> {
    let mut g = s.lock().unwrap();
    ensure!(
        g.connection_id.as_deref() == Some(connection_id)
            && matches!(g.phase.as_str(), "ready" | "busy"),
        "连接已改变，请刷新文件列表"
    );
    ensure!(!g.manual, "用户正在操作，请等待交还");
    g.insert_request(Request {
        id: task_id.into(),
        name: agent_name.into(),
        command: None,
    })?;
    Ok(FileSlot {
        session: s.clone(),
        connection: connection_id.into(),
        id: task_id.into(),
    })
}

impl FileSlot {
    pub(crate) fn wait(&self, cancelled: impl Fn() -> bool) -> Result<()> {
        loop {
            ensure!(!cancelled(), "文件请求已取消，未执行");
            {
                let mut g = self.session.lock().unwrap();
                ensure!(
                    g.connection_id.as_deref() == Some(&self.connection)
                        && g.phase != "disconnected",
                    "连接已断开，文件请求未执行"
                );
                if g.available() && g.queue.pending.front().is_some_and(|r| r.id == self.id) {
                    crate::service::require_window()?;
                    g.queue.pending.pop_front();
                    g.queue.file = Some((self.id.clone(), std::thread::current().id()));
                    g.revision += 1;
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for FileSlot {
    fn drop(&mut self) {
        let mut g = self.session.lock().unwrap();
        if g.queue.file.as_ref().is_some_and(|(id, _)| id == &self.id) {
            g.queue.file = None;
        } else {
            g.queue.pending.retain(|r| r.id != self.id);
        }
        g.revision += 1;
        g.dispatch();
    }
}

pub(crate) fn ui_file_slot(s: &Shared, args: &Value) -> Result<Option<FileSlot>> {
    {
        let g = s.lock().unwrap();
        if g.manual || g.queue.reserved() && g.queue.accessible() {
            return Ok(None);
        }
    }
    let token = args["connection_id"]
        .as_str()
        .context("连接已改变，请刷新文件列表")?;
    let slot = queue_file_slot(s, token, &Uuid::new_v4().simple().to_string(), "文件栏")?;
    let end = Instant::now() + Duration::from_secs(20);
    slot.wait(|| Instant::now() >= end).map_err(|e| {
        if Instant::now() >= end {
            anyhow!("终端仍在忙，文件请求已移出队列，请空闲后再试")
        } else {
            e
        }
    })?;
    Ok(Some(slot))
}
