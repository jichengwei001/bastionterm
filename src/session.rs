mod observations;
mod probe;
mod dispatch;
mod output;
mod prompts;
pub(crate) use dispatch::{queue_file_slot,ui_file_slot};
use crate::{store::Profile, transcript::Transcript};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine;
use indexmap::IndexMap;
use russh::{
    ChannelMsg, client,
    keys::{
        known_hosts::{check_known_hosts_path, known_host_keys_path, learn_known_hosts_path},
        ssh_key::PublicKey,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{runtime::Runtime, sync::mpsc};
use uuid::Uuid;

const HANDOFF_BUFFER: usize = 65_536;

fn target_id(host: &str, port: u16, user: &str) -> String {
    // Match the original desktop broker's JSON array including its separator spaces.
    // Host and user are validated ASCII identifiers that do not require JSON escaping.
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let identity = format!(r#"["{host}", {port}, "{user}"]"#);
    let digest = format!("{:x}", Sha256::digest(identity.as_bytes()));
    format!("s_{}", &digest[..20])
}

pub type Shared = Arc<Mutex<Session>>;

pub enum ConnectOrigin<'a> {
    Agent,
    Form,
    Reconnect(&'a Shared),
}
pub struct Hub {
    pub sessions: Mutex<IndexMap<String, Shared>>,
    pub dir: PathBuf,
    rt: Runtime,
}
struct HostKey {
    host: String,
    port: u16,
    file: PathBuf,
}
static KEY_LOCK: Mutex<()> = Mutex::new(());
impl client::Handler for HostKey {
    type Error = anyhow::Error;
    async fn check_server_key(&mut self, key: &PublicKey) -> Result<bool> {
        let _guard = KEY_LOCK.lock().unwrap();
        let system = dirs::home_dir().map(|home| home.join(".ssh/known_hosts"));
        let host = self.host.trim_end_matches('.').to_ascii_lowercase();
        let mut known = false;
        for file in system.iter().chain(std::iter::once(&self.file)) {
            for candidate in [&host, &self.host] {
                if !known_host_keys_path(candidate, self.port, file)?.is_empty() {
                    ensure!(
                        check_known_hosts_path(candidate, self.port, key, file)?,
                        "SSH 主机密钥已改变，请核对主机身份"
                    );
                    known = true;
                }
                if *candidate == self.host && host == self.host {
                    break;
                }
            }
        }
        if !known {
            learn_known_hosts_path(&host, self.port, key, &self.file)?;
        }
        Ok(true)
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub session_id: String,
    pub profile_id: Option<String>,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
}

enum Wire {
    Data(Vec<u8>),
    Resize(u16, u16),
    Close,
}

pub struct Session {
    obs:observations::Observations,
    pub entry: Entry,
    pub phase: String,
    pub manual: bool,
    pub revision: u64,
    files: crate::files::Files,
    file_marker: Vec<u8>,
    sudo_key: String,
    sudo_answered: bool,
    sudo_prompt: Option<(String, String)>,
    manual_idle: bool,
    prompt_debt: usize,
    submitted: Option<Instant>,
    responding: bool,
    editing: bool,
    geometry: (u16, u16),
    terminal: Transcript,
    screen: Option<vt100::Parser>,
    skin: crate::theme::Theme,
    tx: mpsc::UnboundedSender<Wire>,
    jobs: VecDeque<Arc<Job>>,
    queue: dispatch::Queue,
    upload: VecDeque<Vec<u8>>,
    sync: Option<String>,
    pending: Vec<u8>,
    pub connection_id: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone)]
struct Job {
    agent_name: String,
    agent_id: String,
    cwd: Option<String>,
    start_offset: Option<usize>,
    end_offset: Option<usize>,
    id: String,
    command: String,
    original: String,
    started: f64,
    ended: Option<f64>,
    begun: bool,
    output: Transcript,
    prompt: prompts::Prompt,
    guidance: Option<Value>,
    status: &'static str,
    code: Option<i32>,
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn pos(data: &[u8], needle: &[u8]) -> Option<usize> {
    data.windows(needle.len()).position(|w| w == needle)
}
fn safe_prefix(data: &[u8], marker: &[u8]) -> usize {
    let keep = (1..marker.len().min(data.len() + 1))
        .rev()
        .find(|n| data.ends_with(&marker[..*n]))
        .unwrap_or(0);
    data.len() - keep
}
impl Session {
    fn new(entry: Entry, tx: mpsc::UnboundedSender<Wire>) -> Self {
        Self {
            entry,
            obs:Default::default(),
            phase: "disconnected".into(),
            manual: false,
            revision: 0,
            file_marker: vec![],
            sudo_answered: false,
            sudo_key: Uuid::new_v4().simple().to_string(),
            sudo_prompt: None,
            manual_idle: false,
            prompt_debt: 0,
            submitted: None,
            responding: false,
            editing: false,
            files: Default::default(),
            geometry: (160, 40),
            terminal: Transcript::default(),
            screen: None,
            skin: Default::default(),
            tx,
            jobs: VecDeque::new(),
            queue: Default::default(),
            upload: VecDeque::new(),
            sync: None,
            pending: vec![],
            connection_id: None,
            error: None,
        }
    }
    fn send(&self, data: Vec<u8>) -> Result<()> {
        self.tx
            .send(Wire::Data(data))
            .map_err(|_| anyhow!("SSH 已断开"))
    }
    pub fn set_skin(&mut self, skin: crate::theme::Theme, reset: bool) {
        self.skin = skin;
        if let Some(screen) = &mut self.screen {
            screen.set_palette(skin.colors(), reset)
        }
    }
    fn append(&mut self, data: &[u8]) {
        let (cols, rows) = self.geometry;
        // Retain enough history to reflow the largest supported viewport on resize.
        let screen = self.screen.get_or_insert_with(|| {
            let mut parser = vt100::Parser::new(rows, cols, 200);
            parser.set_palette(self.skin.colors(), true);
            // On reconnect the viewers replay the retained transcript for this tab.
            // Restore its cursor and modes without sending any old query back to SSH.
            let (history, _, _) = self.terminal.read(0);
            parser.process(history.as_bytes());
            parser
        });
        if self.manual && self.phase == "manual" {
            let reply = screen.process_with_replies(data);
            if !reply.is_empty() && self.send(reply).is_err() {
                self.offline();
            }
        } else {
            screen.process(data);
        }
        self.terminal.append(data, false);
        self.revision += 1;
    }
    fn active(&self) -> Option<&Job> {
        self.jobs
            .back()
            .map(Arc::as_ref)
            .filter(|j| j.status == "running")
    }
    pub fn status(&self) -> Value {
        let e = &self.entry;
        let files_busy = self.files.id.is_some() || self.queue.reserved();
        let phase = if files_busy { "busy" } else { self.phase.as_str() };
        let mut result=json!({"agent_name":self.active().map(|j| &j.agent_name),"waiting_for_password":self.sudo_prompt.is_some(),"state":phase,"file_operation":files_busy,"manual_file_ready":self.phase == "manual" && self.manual && self.manual_idle && !files_busy,"owner":if self.manual{"human"}else{"agent"},"active_id":self.active().map(|j|&j.id),"connection_id":self.connection_id,"ssh_pid":null,"target":{"host":e.host,"port":e.port,"user":e.user},"name":e.name,"profile_id":e.profile_id,"session_id":e.session_id});
        self.queue_status(&mut result);
        result["risk"]=json!({"active":self.active().map(|j|&j.id),"queue":result["queue"],"transfer":self.files.id,
            "manual":self.manual && self.phase=="manual"&&!self.manual_idle,"auth":self.sudo_prompt.is_some(),"connecting":self.phase=="connecting"});
        result["quality"]=json!({"connected_at":self.obs.connected,"last_response":self.obs.last,"ended_at":self.obs.ended,"reason":self.obs.reason});
        result
    }
    pub fn read(&self, offset: usize) -> Value {
        let (data, end, truncated) = self.terminal.read_terminal(offset);
        let mut value = self.status();
        // Only the terminal snapshot receives the one-use reply ID. Never
        // put a credential field or a reply action in the MCP tool surface.
        if let Some((id, user)) = &self.sudo_prompt {
            value["sudo_prompt"] = json!({"id":id, "user":user, "retry":self.sudo_answered,
                "agent_name":self.active().map(|j| &j.agent_name),"command":self.active().map(|j| &j.command)});
        }
        if let Some(s)=self.suggestion(){value["suggestion"]=s;}
        value["data"] = json!(data);
        value["offset"] = json!(end);
        value["truncated"] = json!(truncated);
        value["jobs"]=json!(self.jobs.iter().rev().map(|j|json!({"agent_name":j.agent_name,"command":j.command.chars().take(2000).collect::<String>(),"id":j.id,"status":j.status,"guidance":j.guidance,"started_at":j.started,"ended_at":j.ended,"exit_code":j.code,"cwd":j.cwd,
            "start_offset":j.start_offset,"end_offset":j.end_offset.or_else(||(j.status=="running").then_some(end))})).collect::<Vec<_>>());
        value
    }
    pub fn sudo_reply(&mut self, args: &Value) -> Result<Value> {
        let (id, _) = self.sudo_prompt.as_ref().context("sudo 提示已结束")?;
        ensure!(self.connection_id.is_some() && args["connection_id"].as_str() == self.connection_id.as_deref()
            && args["prompt_id"].as_str() == Some(id.as_str()), "sudo 提示已失效");
        let data = if args["cancel"] == true {
            vec![3]
        } else {
            let secret = args["password"].as_str().context("请输入 sudo 密码")?;
            ensure!(!secret.is_empty() && secret.len() <= 1024 && !secret.chars().any(char::is_control),
                "密码不能为空、超过 1024 字节或包含控制字符");
            let mut data = secret.as_bytes().to_vec();
            data.push(b'\n');
            data
        };
        self.send(data)?;
        self.sudo_answered = args["cancel"] != true;
        self.sudo_prompt = None;
        self.revision += 1;
        Ok(json!({"accepted":true}))
    }
    pub fn input(&mut self, data: Vec<u8>) -> Result<()> {
        ensure!(self.sudo_prompt.is_none(), "请在 sudo 弹窗中输入密码或取消");
        ensure!(self.manual && self.phase == "manual", "请先接管终端");
        ensure!(data.len() <= 16384, "输入过长");
        ensure!(self.files.id.is_none(), "文件操作进行中");
        self.observe_typing(&data);
        if self.queue.manual_pending {
            ensure!(self.active().is_some_and(|j| j.begun),"正在切换，请稍后输入");
            let job = Arc::make_mut(self.jobs.back_mut().unwrap());
            if job.prompt.input(&data) {
                let note = "\r\n[已进入验证，隐藏本条命令余下的原始输出]\r\n".as_bytes();
                job.output.append(note, false);
                self.append(note);
            }
            self.revision += 1;
            return self.send(data);
        }
        if !data.is_empty() {
            self.manual_idle = false;
            // Queue a prompt for every submitted line. An older prompt arriving
            // after new keystrokes cannot mark a partially typed line as idle.
            let in_fullscreen = self.screen.as_ref().is_some_and(|s| s.screen().alternate_screen());
            if in_fullscreen {
                // Enter and keystrokes in vim/top belong to the application. A single
                // returning Bash prompt is enough when that foreground process exits.
                self.prompt_debt = 1;
                self.editing = false;
            } else { for byte in &data {
                match *byte {
                    3 => { self.prompt_debt = 1; self.editing = false; }
                    10 | 13 => {
                        // An interactive application may consume several lines
                        // but Bash only reports a single prompt when it exits.
                        self.responding |= self.submitted.is_some_and(|sent| sent.elapsed() >= Duration::from_millis(300));
                        self.submitted = Some(Instant::now());
                        self.prompt_debt = self.prompt_debt.saturating_add(1);
                        self.editing = false;
                    }
                    _ => self.editing = true,
                }
            } }
            self.revision += 1;
        }
        self.send(data)
    }
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        let (cols, rows) = (cols.clamp(20, 500), rows.clamp(5, 200));
        if self.phase != "disconnected"
            && self.phase != "connecting"
            && self.geometry != (cols, rows)
        {
            self.tx
                .send(Wire::Resize(cols, rows))
                .map_err(|_| anyhow!("SSH 已断开"))?;
            self.geometry = (cols, rows);
            if let Some(screen) = &mut self.screen {
                screen.set_size(rows, cols);
            }
            self.revision += 1;
        }
        Ok(())
    }
    fn begin_sync(&mut self) {
        self.queue.prompt=false;
        self.sync = Some(Uuid::new_v4().simple().to_string());
        self.pending.clear();
        self.revision += 1;
    }
    fn send_sync(&mut self, initial: bool) -> Result<()> {
        let id = self.sync.as_deref().context("SSH 同步已中断")?;
        if initial {
            let hooks = format!("__bt_prompt_key={}; {}", self.sudo_key,
                crate::files::setup(self.connection_id.as_deref().unwrap_or("fixture")));
            let encoded = base64::engine::general_purpose::STANDARD.encode(include_bytes!("terminal_files.sh"));
            let mut steps = VecDeque::new();
            for (i, part) in encoded.as_bytes().chunks(900).enumerate() {
                let assignment = if i == 0 { "=" } else { "+=" };
                steps.push_back(format!("__bt_source{assignment}'{}'; builtin printf '\\036{id}A\\037'\n", std::str::from_utf8(part)?).into_bytes());
            }
            steps.push_back(format!("{hooks}builtin printf '\\036{id}S\\037\\n'\n").into_bytes());
            self.upload = steps;
            // Readline in the login shell can read ahead and discard the next
            // line on exec. Let the replacement Bash request the first chunk.
            let bootstrap = format!("stty -echo; exec env TERM=dumb PS1='' PS2='' PROMPT_COMMAND=\"unset PROMPT_COMMAND; builtin printf '\\036{id}A\\037'\" bash --noprofile --norc --noediting -i\n");
            return self.send(bootstrap.into_bytes());
        }
        let setup = "__bt_manual=0; stty -echo; PS1=''; PS2=''; PROMPT_COMMAND=__bt_prompt; set +o emacs; set +o vi; ";
        self.send(format!("{setup}builtin printf '\\036{id}S\\037\\n'\n").into_bytes())
    }
    #[cfg(test)]
    fn execute(&mut self, command: &str) -> Result<String> {
        let id=Uuid::new_v4().simple().to_string();
        self.start_job(&id,command,None,"local","Agent")?;
        Ok(id)
    }
    fn start_job(&mut self,id:&str,command:&str,cwd:Option<&str>,agent_id:&str,agent_name:&str)->Result<()> {
        ensure!(
            !self.manual && self.phase == "ready" && self.files.id.is_none(),
            "主机未就绪、已接管或正在执行"
        );
        ensure!(
            !command.trim().is_empty() && command.len() <= 128000,
            "命令不能为空或超过 128 KB"
        );
        // Preserve interactive shell state. A failed cd never runs the
        // payload in an unintended directory. Encode the entire line only
        // after quoting the requested path and command independently.
        let mut display = command.to_owned();
        let actual = if cwd.is_none() { self.cwd().map(str::to_owned) } else { None };
        let payload = if let Some(dir) = cwd {
            let quoted = |s:&str| format!("'{}'", s.replace('\'', "'\"'\"'"));
            let path = quoted(dir);
            let token = self.connection_id.as_deref().context("SSH 已断开")?;
            display = format!("builtin cd -L -- {path} &&\n{command}");
            // -ef compares the requested directory with the actual current
            // directory, including when a path was replaced or is a symlink.
            // Send the confirmed path on our existing framed PTY stream.
            format!(r#"if {{ [[ "$PWD" == {path} && . -ef {path} ]] || builtin cd -L -- {path}; }} && [[ . -ef {path} ]]; then
__bt_verified_pwd=$(builtin printf %s "$PWD" | command base64)
builtin printf '\036{token}F{{"id":"cwd-checked","job":"{id}","path64":"%s"}}\037' "${{__bt_verified_pwd//$'\n'/}}"
builtin unset __bt_verified_pwd
builtin eval -- {}
else builtin printf '工作目录核对失败，命令未执行\n' >&2; builtin false; fi"#, quoted(command))
        } else { command.into() };
        let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
        let run = format!(
            "__bt_running={id}; builtin printf '\\036{id}B\\037'; builtin eval -- \"$(builtin printf %s \"$__agent_payload\" | base64 --decode)\"; builtin printf '\\036{id}E%d\\037' \"$?\"; unset __bt_running\n"
        );
        // A canonical PTY can silently discard input past its line limit. Wait for
        // the shell to accept each fragment before sending the next one.
        let mut lines = VecDeque::new();
        for (index, chunk) in encoded.as_bytes().chunks(512).enumerate() {
            let op = if index == 0 { "=" } else { "+=" };
            let chunk = std::str::from_utf8(chunk)?;
            lines.push_back(
                format!("__agent_payload{op}'{chunk}'; builtin printf '\\036{id}A\\037'\n")
                    .into_bytes(),
            );
        }
        lines.push_back(run.into_bytes());
        self.send(lines.pop_front().unwrap())?;
        self.upload = lines;
        self.append(
            format!(
                "\r\n\x1b[36m{agent_name} ❯ \x1b[0m{}\r\n",
                display.replace('\n', "\r\n")
            )
            .as_bytes(),
        );
        let start_offset=self.terminal.read(usize::MAX).1;
        self.queue.prompt=false;
        self.jobs.push_back(Arc::new(Job {
            agent_name: agent_name.to_owned(),
            agent_id: agent_id.to_owned(),
            cwd: actual,
            start_offset:Some(start_offset),
            end_offset:None,
            id: id.to_owned(),
            command: display,
            original: command.to_owned(),
            started: now(),
            ended: None,
            begun: false,
            output: Transcript::default(),
            prompt: Default::default(),
            guidance: None,
            status: "running",
            code: None,
        }));
        if self.jobs.len() > 20 {
            self.jobs.pop_front();
        }
        self.pending.clear();
        self.phase = "busy".into();
        Ok(())
    }
    pub fn poll(&self, id: &str, offset: usize) -> Result<Value> {
        if let Some(queued)=self.pending_result(id){return Ok(queued);}
        let j = self
            .jobs
            .iter()
            .find(|j| j.id == id)
            .context("该任务不属于此会话或已过期")?;
        let (out, end, truncated) = j.output.read(offset);
        let mut result = json!({"agent_name":j.agent_name,"id":id,"status":j.status,"output":out,"offset":end,"truncated":truncated,"exit_code":j.code,"session_id":self.entry.session_id});
        if let Some(guidance)=&j.guidance{result["guidance"]=guidance.clone();}
        result["cwd"]=json!(j.cwd);
        result["handoff"]=json!(self.queue.handoff);
        result["owner"]=json!(if self.manual{"human"}else{"agent"});
        if j.status == "running" && let Some(reason) = j.prompt.waiting {
            result["waiting_for"] = json!(reason);
            result["next_action"] = json!("Ask the user to take control and answer in BastionTerm. Never ask for credentials in chat or replay the command. Poll the same id.");
        }
        if self.sudo_prompt.is_some() && j.status == "running" {
            result["waiting_for"] = json!("password");
            result["status"] = json!("waiting_for_password");
            result["next_action"] = json!("Ask the user to enter the sudo password in BastionTerm, never in chat. Poll the same id with the returned offset. Do not replay.");
        }
        if j.status == "disconnected" {
            result["error"] =
                json!("SSH disconnected; command outcome unknown. Never automatically replay.");
        }
        Ok(result)
    }
    fn consume(&mut self, data: &[u8]) {
        if !data.is_empty(){self.obs.last=Some(now());}
        if self.file_marker.is_empty() {
            self.consume_terminal(data);
            return;
        }
        self.files.buffer.extend_from_slice(data);
        let mut buf = std::mem::take(&mut self.files.buffer);
        let mut at = 0;
        while at < buf.len() {
            let Some(start) = pos(&buf[at..], &self.file_marker) else {
                let n = safe_prefix(&buf[at..], &self.file_marker);
                if n > 0 { self.consume_terminal(&buf[at..at+n]); }
                at += n;
                break;
            };
            let start = at + start;
            if start > at { self.consume_terminal(&buf[at..start]); }
            at = start;
            let payload = start + self.file_marker.len();
            let Some(end) = buf[payload..].iter().position(|b| *b == 31) else {
                if buf.len() - start > crate::files::MAX_FRAME { let _ = self.disconnect(false); return; }
                break;
            };
            if let Ok(frame) = serde_json::from_slice::<Value>(&buf[payload..payload+end]) {
                if frame["id"] == "sudo" || frame["id"] == "sudo-end" {
                    if frame["key"] == self.sudo_key {
                        self.sudo_prompt = None;
                        if frame["id"] == "sudo-end" { self.sudo_answered = false; }
                        if frame["id"] == "sudo" && self.files.id.is_none()
                            && (self.phase == "manual" || self.phase == "busy" && self.active().is_some_and(|j| j.begun)) {
                            let name = frame["user"].as_str().filter(|s| !s.is_empty() && s.len() <= 256
                                && !s.chars().any(char::is_control)).unwrap_or("当前用户");
                            self.manual_idle = false;
                            self.sudo_prompt = Some((Uuid::new_v4().simple().to_string(), name.into()));
                            self.consume_terminal(format!("[sudo] password for {name}: ").as_bytes());
                        }
                    }
                } else if frame["id"] == "cwd-checked" {
                    if self.active().is_some_and(|j| j.begun && frame["job"] == j.id)
                        && let Some(encoded) = frame["path64"].as_str().filter(|v| v.len() <= 32768)
                        && let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(encoded)
                        && let Ok(path) = String::from_utf8(decoded)
                        && path.starts_with('/') && !path.chars().any(char::is_control)
                    {
                        self.append(format!("\x1b[90m[cwd {path}]\x1b[0m\r\n").as_bytes());
                        let job = Arc::make_mut(self.jobs.back_mut().unwrap());
                        job.cwd = Some(path);
                        job.start_offset = Some(self.terminal.read(usize::MAX).1);
                    }
                } else if frame["id"] == "prompt" {
                    if self.active().is_none() && self.sync.is_none() && self.files.id.is_none(){
                        self.queue.prompt=true;
                        if self.manual && self.phase=="manual" {
                            self.sudo_prompt=None;
                            self.sudo_answered=false;
                            if self.queue.manual_pending {
                                if self.setup_manual().is_err(){self.offline();}
                            } else {
                                let pending = frame["pending"] == true;
                                self.prompt_debt = if self.responding && !pending {
                                    0
                                } else {
                                    self.prompt_debt.saturating_sub(1)
                                };
                                self.manual_idle = self.prompt_debt == 0 && !self.editing && !pending;
                                if self.manual_idle {
                                    self.obs.completion=None;
                                    self.responding = false;
                                    self.submitted = None;
                                }
                            }
                        } else if self.phase=="connecting" {
                            self.phase="ready".into();
                        }
                    }
                } else if frame["id"] == "manual" {
                    if frame["ready"] == true {
                        if let Some(header) = self.files.handshake.take() { let _ = self.send(header); }
                    } else if let Some(id) = self.files.id.clone() {
                        self.files.frame(json!({"id":id,"done":true,"error":frame["error"]}));
                    }
                } else if let Some(line) = self.files.credit(&frame) { let _ = self.send(line); }
                else if frame["credit"] != true { self.files.frame(frame); }
                self.revision += 1;
            }
            at = payload + end + 1;
        }
        buf.drain(..at);
        self.files.buffer = buf;
        self.dispatch();
    }
    fn consume_terminal(&mut self, data: &[u8]) {
        if let Some(id) = &self.sync {
            let marker = format!("\x1e{id}S\x1f");
            let start = self.pending.len().saturating_sub(marker.len() - 1);
            self.pending.extend_from_slice(data);
            if !self.upload.is_empty() {
                let ack = format!("\x1e{id}A\x1f");
                if pos(&self.pending[start..], ack.as_bytes()).is_some() {
                    self.pending.clear();
                    let step = self.upload.pop_front().unwrap();
                    if self.send(step).is_err() { self.offline(); }
                }
            } else if pos(&self.pending[start..], marker.as_bytes()).is_some() {
                self.sync = None;
                self.pending.clear();
                // Wait for the prompt following the sync acknowledgment.
                // The prompt also carries any updated working directory.
            } else if self.pending.len() > 2 * HANDOFF_BUFFER {
                let cut = self.pending.len() - HANDOFF_BUFFER;
                self.pending.drain(..cut);
            }
            return;
        }
        if self.active().is_none() {
            self.append(data);
            return;
        }
        self.pending.extend_from_slice(data);
        if !self.upload.is_empty() {
            let ack = format!("\x1e{}A\x1f", self.active().unwrap().id);
            if pos(&self.pending, ack.as_bytes()).is_some() {
                self.pending.clear();
                if let Some(line) = self.upload.pop_front() {
                    if self.send(line).is_err() {
                        self.offline();
                    }
                }
            } else {
                let n = safe_prefix(&self.pending, ack.as_bytes());
                self.pending.drain(..n);
            }
            return;
        }
        let j = Arc::make_mut(self.jobs.back_mut().unwrap());
        if !j.begun {
            let start = format!("\x1e{}B\x1f", j.id);
            if let Some(n) = pos(&self.pending, start.as_bytes()) {
                self.pending.drain(..n + start.len());
                j.begun = true;
            } else {
                let n = safe_prefix(&self.pending, start.as_bytes());
                self.pending.drain(..n);
                return;
            }
        }
        let end = format!("\x1e{}E", j.id);
        let mut search = 0;
        let (cut, code) = loop {
            let Some(n) = pos(&self.pending[search..], end.as_bytes()).map(|n| search + n) else {
                break (safe_prefix(&self.pending, end.as_bytes()), None);
            };
            let rest = &self.pending[n + end.len()..];
            let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits <= 10 && digits == rest.len() {
                break (n, None);
            }
            if digits > 0 && rest.get(digits) == Some(&31) {
                if let Ok(code) = std::str::from_utf8(&rest[..digits]).unwrap().parse::<i32>() {
                    break (n, Some(code));
                }
            }
            search = n + 1;
        };
        let mut bytes: Vec<u8> = self.pending.drain(..cut).collect();
        let notice = j.prompt.observe(&bytes, code.is_some());
        if j.prompt.private {
            bytes = match notice {
                Some("verification") => "\r\n[请再次输入验证信息]\r\n".as_bytes().to_vec(),
                Some("confirmation") => "\r\n[验证期间出现确认提示，内容已隐藏，请核实后决定是否中断]\r\n".as_bytes().to_vec(),
                _ => vec![],
            };
        }
        j.output.append(&bytes, code.is_some());
        if let Some(code) = code {
            self.sudo_prompt = None;
            self.sudo_answered = false;
            j.status = "completed";
            j.code = Some(code);
            if code!=0 {
                let text=j.output.read(0).0;
                j.guidance=Some(crate::service::guidance(if code==127 {"command not found"}else if code==126{"Permission denied"}else{&text}));
            }
            j.ended = Some(now());
            self.phase = if self.manual{"manual"}else{"ready"}.into();
            self.pending.clear();
        }
        self.append(&bytes);
        if let Some(code) = code {
            let end=self.terminal.read(usize::MAX).1;
            Arc::make_mut(self.jobs.back_mut().unwrap()).end_offset=Some(end);
            self.append(format!("\r\n\x1b[90m[exit {code}]\x1b[0m\r\n").as_bytes());
        }
    }
    fn agent_ready(&mut self) {
        self.phase = "ready".into();
        self.manual = false;
        self.append(b"\r\n\x1b[36m--- Agent control ---\x1b[0m\r\n");
    }
    fn offline(&mut self) {
        self.obs.ended.get_or_insert_with(now);
        self.obs.completion=None;
        if self.obs.reason.is_none(){self.obs.reason=Some(if self.error.is_some(){
            if self.obs.connected.is_some(){"SSH 通信中断，操作结果需核对"}else{"认证或建立连接失败，请核对地址与凭据"}
        }else{"远端关闭了终端通道"}.to_owned());}
        self.sudo_prompt = None;
        self.sudo_answered = false;
        self.file_marker.clear();
        self.files = Default::default();
        if self.active().is_some() {
            let j = Arc::make_mut(self.jobs.back_mut().unwrap());
            j.output.append(&[], true);
            j.status = "disconnected";
            j.guidance=Some(crate::service::guidance("结果未知"));
            j.ended = Some(now());
            j.end_offset=Some(self.terminal.read(usize::MAX).1);
        }
        self.fail_pending();
        self.screen = None;
        self.phase = "disconnected".into();
        self.sync = None;
        self.revision += 1;
    }
    pub fn disconnect(&mut self, from_agent: bool) -> Result<Value> {
        ensure!(!from_agent || !self.manual, "用户正在操作，请等待交还");
        ensure!(!from_agent || self.files.id.is_none(), "文件操作进行中，请稍后再断开");
        self.obs.reason=Some(if from_agent{"Agent 主动断开"}else{"本机关闭会话"}.to_owned());
        let _ = self.tx.send(Wire::Close);
        self.offline();
        Ok(self.status())
    }
}

pub fn wait_job(s: &Shared, id: &str, offset: usize, wait: f64) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs_f64(wait.clamp(0., 25.));
    loop {
        {
            let state = s.lock().unwrap();
            let queued=state.pending_result(id).is_some();
            if state.sudo_prompt.is_some() || state.active().is_some_and(|j| j.prompt.waiting.is_some()) || queued && (state.manual || state.queue.paused) ||
                (!queued && state.active().is_none_or(|j| j.id != id)) || Instant::now() >= deadline {
                return state.poll(id, offset);
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
pub(crate) fn cancel_checked<G>(
    s: &Shared, id: &str, from_agent: bool, authorize: impl Fn(&Session) -> Result<G>,
) -> Result<Value> {
    {
        let mut g = s.lock().unwrap();
        let _permit = authorize(&g)?;
        ensure!(!from_agent || !g.manual, "用户正在操作，请等待交还");
        if g.active().is_none_or(|j| j.id != id) {
            drop(_permit);
            g.cancel_pending(id);
            return g.poll(id, 0);
        }
        if !g.upload.is_empty() {
            // The eval line has not left the queue. Drop it, then wait for
            // Bash to acknowledge cancellation after the last payload chunk.
            g.upload.clear();
            Arc::make_mut(g.jobs.back_mut().unwrap()).begun = true;
            g.pending.clear();
            g.send(format!("builtin printf '\\036{id}E130\\037'\n").into_bytes())?;
        } else {
            g.sudo_prompt = None;
            let job = Arc::make_mut(g.jobs.back_mut().unwrap());
            job.prompt.waiting = None;
            g.send(vec![3])?;
        }
    }
    // The first interrupt can arrive between Bash accepting the eval line
    // and handing the PTY to the child. Retry only for that same active job.
    for delay in [250, 150] {
        let state = wait_job(s, id, 0, delay as f64 / 1000.)?;
        if state["status"] != "running" { return Ok(state); }
        let mut g = s.lock().unwrap();
        let _permit = authorize(&g)?;
        if g.active().is_none_or(|j| j.id != id) { return g.poll(id, 0); }
        ensure!(!from_agent || !g.manual, "用户正在操作，请等待交还");
        if delay == 250 {
            g.send(vec![3])?;
        } else if !g.jobs.back().unwrap().begun {
            // An interrupt before the begin marker can discard the entire
            // line. Only this case lacks the prompt hook's exit marker.
            Arc::make_mut(g.jobs.back_mut().unwrap()).begun = true;
            g.pending.clear();
            g.send(format!("\nbuiltin printf '\\036{id}E130\\037'\n").into_bytes())?;
        }
    }
    let result = wait_job(s, id, 0, 5.)?;
    if result["status"] == "running" {
        let mut g = s.lock().unwrap();
        let _permit = authorize(&g)?;
        if g.active().is_some_and(|j| j.id == id) {
            ensure!(!from_agent || !g.manual, "用户正在操作，请等待交还");
            g.disconnect(false)?;
        }
        return g.poll(id, 0);
    }
    Ok(result)
}
impl Session {
    fn can_release(&self) -> bool {
        self.manual && self.phase == "manual" && self.manual_idle && !self.editing
            && self.queue.prompt && !self.queue.manual_pending && !self.queue.reserved()
            && self.active().is_none() && self.files.id.is_none() && self.sudo_prompt.is_none()
    }

    // Only issue shell setup after the foreground job has actually returned
    // to Bash. During the job control changes hands without writing a byte.
    fn setup_manual(&mut self) -> Result<()> {
        let mut setup = b"set -o emacs; ".to_vec();
        setup.extend(crate::files::manual_binding(self.connection_id.as_deref().unwrap_or("fixture")).bytes());
        setup.extend_from_slice(b"stty echo; export TERM=xterm-256color; PS1='\\[\\e[32m\\]\\u@\\h\\[\\e[0m\\]:\\w\\$ '; PS2='> '; set -o emacs; builtin printf '\\n'\n");
        self.send(setup)?;
        self.manual_idle = false;
        self.prompt_debt = 1;
        self.responding = false;
        self.submitted = None;
        self.editing = false;
        self.queue.manual_pending = false;
        self.queue.prompt = false;
        self.append(b"\r\n\x1b[33m--- Manual control ---\x1b[0m\r\n");
        Ok(())
    }
}

pub fn takeover(s: &Shared, skin: crate::theme::Theme) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        {
            let mut g = s.lock().unwrap();
            ensure!(g.phase != "disconnected", "SSH 已断开，请先重连");
            if g.manual { return Ok(g.status()); }
            ensure!(g.sudo_prompt.is_none(), "请先处理 sudo 密码提示");
            ensure!(matches!(g.phase.as_str(),"ready"|"busy"), "会话尚未就绪");
            if g.files.id.is_none() && !g.queue.reserved() && g.active().is_none_or(|j| j.begun) {
                g.set_skin(skin, false);
                g.manual = true;
                g.phase = "manual".into();
                g.manual_idle = false;
                g.queue.manual_pending = true;
                g.revision += 1;
                if g.queue.prompt && g.active().is_none() {
                    g.setup_manual()?;
                }
                return Ok(g.status());
            }
        }
        ensure!(Instant::now() < deadline, "请等待文件操作或命令发送完成后再接管");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
pub fn release(s: &Shared) -> Result<Value> {
    release_note(s, "")
}
pub fn release_note(s: &Shared, note: &str) -> Result<Value> {
    ensure!(note.chars().count() <= 2048 && !note.chars().any(|c| c.is_control() && !matches!(c,'\t'|'\r'|'\n')),
        "交还备注不能超过 2048 字或含控制字符");
    // An Enter immediately followed by Release can precede the prompt
    // acknowledgment. Never try Ctrl-C or a probe in a foreground program.
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        {
            let mut g = s.lock().unwrap();
            if !g.manual { return Ok(g.status()); }
            ensure!(g.sudo_prompt.is_none(), "请先处理 sudo 密码提示");
            ensure!(g.phase == "manual" && g.files.id.is_none(), "请等待文件操作或终端同步完成");
            if g.can_release() {
                g.begin_sync();
                g.phase = "synchronizing".into();
                g.send_sync(false)?;
                break;
            }
        }
        ensure!(Instant::now() < deadline, "请先完成输入或退出前台程序，回到 Bash 提示符后再交还");
        std::thread::sleep(Duration::from_millis(25));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        {
            let mut g = s.lock().unwrap();
            ensure!(g.phase == "synchronizing", "SSH 已断开");
            if g.sync.is_none() && g.queue.prompt {
                g.queue.handoff = Some(json!({"note":note,"cwd":g.cwd(),"at":now()}));
                g.agent_ready();
                g.dispatch();
                return Ok(g.status());
            }
            if Instant::now() >= deadline {
                g.sync = None;
                let output = std::mem::take(&mut g.pending);
                let start = output.len().saturating_sub(HANDOFF_BUFFER);
                g.append(&output[start..]);
                g.phase = "manual".into();
                g.manual_idle = false;
                bail!("交还未确认，请检查终端提示符");
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

impl Hub {
    pub fn new(dir: PathBuf) -> Result<Self> {
        let mut sessions = IndexMap::new();
        let path = dir.join("sessions.json");
        if path.exists() {
            let entries: Vec<Entry> =
                serde_json::from_slice(&std::fs::read(path).context("无法读取 sessions.json")?)
                    .context("sessions.json 中的会话列表格式无效")?;
            for entry in entries {
                let (tx, _) = mpsc::unbounded_channel();
                sessions.insert(
                    entry.session_id.clone(),
                    Arc::new(Mutex::new(Session::new(entry, tx))),
                );
            }
        }
        Ok(Self {
            dir,
            rt: Runtime::new()?,
            sessions: Mutex::new(sessions),
        })
    }
    fn persist(&self, map: &IndexMap<String, Shared>, replacement: Option<&Entry>) -> Result<()> {
        crate::store::save(
            &self.dir.join("sessions.json"),
            &map.iter()
                .map(|(id, session)| match replacement {
                    Some(entry) if entry.session_id == *id => entry.clone(),
                    _ => session.lock().unwrap().entry.clone(),
                })
                .collect::<Vec<_>>(),
        )
    }
    pub fn list(&self) -> Vec<Value> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .map(|s| s.lock().unwrap().status())
            .collect()
    }
    pub fn get(&self, id: &str) -> Result<Shared> {
        self.sessions
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .context("未知会话，请刷新标签")
    }
    pub fn connect(&self, p: Profile, origin: ConnectOrigin<'_>) -> Result<Value> {
        let recent = p.clone();
        let mut map = self.sessions.lock().unwrap();
        let existing = map
            .values()
            .find(|s| {
                let g = s.lock().unwrap();
                let e = &g.entry;
                e.host
                    .trim_end_matches('.')
                    .eq_ignore_ascii_case(p.host.trim_end_matches('.'))
                    && e.port == p.port
                    && e.user == p.user
            })
            .cloned();
        let reused = existing
            .as_ref()
            .is_some_and(|s| s.lock().unwrap().phase != "disconnected");
        if let ConnectOrigin::Reconnect(original) = origin {
            ensure!(
                existing
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, original))
                    && !reused,
                "会话已关闭或已重连，请刷新后操作"
            );
        }
        let entry = Entry {
            session_id: existing
                .as_ref()
                .map(|s| s.lock().unwrap().entry.session_id.clone())
                .unwrap_or_else(|| target_id(&p.host, p.port, &p.user)),
            profile_id: (!p.id.is_empty()).then(|| p.id.clone()),
            name: p.name.clone(),
            host: p.host.clone(),
            port: p.port,
            user: p.user.clone(),
        };
        let s = if reused {
            let session = existing.unwrap();
            if matches!(origin, ConnectOrigin::Form) && session.lock().unwrap().entry != entry {
                // Publish the operator's selected reconnect profile only after it is durable.
                self.persist(&map, Some(&entry))?;
                session.lock().unwrap().entry = entry;
            }
            session
        } else {
            ensure!(p.id.is_empty() || !p.key_path.is_empty() || !p.password.is_empty(), "请填写密码；此连接没有可用的已保存密码");
            let id = entry.session_id.clone();
            let (tx, rx) = mpsc::unbounded_channel();
            let mut g = Session::new(entry, tx);
            g.phase = "connecting".into();
            let s = Arc::new(Mutex::new(g));
            let previous = map.insert(id.clone(), s.clone());
            if let Err(e) = self.persist(&map, None) {
                map.shift_remove(&id);
                if let Some(old) = previous {
                    map.insert(id, old);
                }
                return Err(e);
            }
            if let Some(old) = previous {
                let mut old = old.lock().unwrap();
                let mut new = s.lock().unwrap();
                // A poll already in flight still holds the old session. All of its
                // jobs are final at disconnect, so both transports can share them.
                new.jobs = old.jobs.clone();
                new.terminal = std::mem::take(&mut old.terminal);
            }
            let file = self.dir.join("known_hosts");
            let task = s.clone();
            self.rt.spawn(async move {
                let r = run(p, file, task.clone(), rx).await;
                let mut g = task.lock().unwrap();
                g.error = r.err().map(|e| e.to_string());
                g.offline();
            });
            s
        };
        drop(map);
        let deadline = Instant::now() + Duration::from_secs(50);
        loop {
            {
                let g = s.lock().unwrap();
                if g.phase != "connecting" {
                    ensure!(
                        g.phase != "disconnected",
                        "{}",
                        g.error.as_deref().unwrap_or("SSH 已断开")
                    );
                    let mut v = g.status();
                    v["reused"] = json!(reused);
                    drop(g);
                    let _ = crate::store::mark_recent(&self.dir, &recent);
                    return Ok(v);
                }
            }
            ensure!(Instant::now() < deadline, "连接超时");
            std::thread::sleep(Duration::from_millis(40));
        }
    }
    pub fn file_action(&self, id: &str, op: &str, args: &Value) -> Result<Value> {
        let s = self.get(id)?;
        let continuation=matches!(op,"file-read"|"file-write"|"file-finish"|"file-abort");
        let _slot=if continuation || op=="file-list" && args["follow"]==true{
            None
        }else{ui_file_slot(&s,args)?};
        let receiver = {
            let mut g = s.lock().unwrap();
            let token = g.connection_id.clone().context("SSH 已断开")?;
            ensure!(g.phase != "disconnected" && Some(token.as_str()) == args["connection_id"].as_str(), "连接已改变，请刷新文件列表");
            if op == "file-list" && args["follow"] == true {
                return g.files.current();
            }
            ensure!(g.queue.accessible(),"文件操作进行中，请稍后再试");
            let manual = g.manual && g.phase == "manual";
            ensure!(g.phase == "ready" || (manual && (g.files.id.is_some() || g.manual_idle)), "请先回到空闲的 Bash 提示符，并完成当前输入");
            let (wire, receiver) = g.files.request(op, args, &token, manual)?;
            if !manual {g.queue.prompt=false;}
            g.revision += 1;
            if let Err(e) = g.send(wire) { g.offline(); return Err(e); }
            receiver
        };
        match receiver.recv_timeout(Duration::from_secs(35)) {
            Ok(result) => result,
            Err(_) => {
                let mut g = s.lock().unwrap();
                if g.files.handshake.is_some() {
                    g.manual_idle = false;
                    g.files.handshake = None;
                    if let Some(id) = g.files.id.clone() {
                        g.files.frame(json!({"id":id,"done":true,"error":"终端未处于空闲提示符"}));
                    }
                }
                bail!("文件请求未完成，请检查终端连接")
            }
        }
    }
    pub fn close_checked(&self, id: &str,a:&Value) -> Result<()> {
        let mut map = self.sessions.lock().unwrap();
        // Hold the same session lock across risk validation and disconnect.
        // A client may already hold a handle obtained before removal.
        let source = map.get(id).context("未知会话")?.clone();
        let mut s = source.lock().unwrap();
        if let Some(expected)=a.get("connection_id"){
            ensure!(*expected==json!(s.connection_id),"连接已变化，未关闭新连接");
            if let Some(confirmed)=a.get("risk"){
                ensure!(confirmed==&s.status()["risk"],"任务已变化，请重新确认关闭");
            }
        }
        let (index,key,session) = map.shift_remove_full(id).context("未知会话")?;
        if let Err(e) = self.persist(&map, None) {
            map.shift_insert(index,key,session);
            return Err(e);
        }
        s.disconnect(false)?;
        Ok(())
    }
}
async fn run(
    p: Profile,
    file: PathBuf,
    s: Shared,
    mut rx: mpsc::UnboundedReceiver<Wire>,
) -> Result<()> {
    let setup = async {
        let config = client::Config {
            keepalive_interval: Some(Duration::from_secs(15)),
            keepalive_max: 3,
            ..Default::default()
        };
        let mut handle = client::connect(
            Arc::new(config),
            (p.host.as_str(), p.port),
            HostKey {
                host: p.host.clone(),
                port: p.port,
                file,
            },
        )
        .await?;
        probe::authenticate(&mut handle, &p).await?;
        let mut ch = handle.channel_open_session().await?;
        ch.request_pty(true, "xterm-256color", 160, 40, 0, 0, &[])
            .await?;
        ch.request_shell(true).await?;
        let mut initial = Vec::new();
        loop {
            match ch.wait().await {
                Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                    initial.extend_from_slice(&data);
                    let cut = initial.len().saturating_sub(16000);
                    initial.drain(..cut);
                    let mut parser = vt100::Parser::new(40, 160, 0);
                    parser.process(&initial);
                    if parser
                        .screen()
                        .contents()
                        .lines()
                        .any(|line| line.trim_end().ends_with(['$', '#', '>']))
                    {
                        break;
                    }
                }
                Some(ChannelMsg::Failure | ChannelMsg::Close | ChannelMsg::Eof) | None => {
                    bail!("服务器未提供交互式 shell")
                }
                _ => {}
            }
        }
        anyhow::Ok((handle, ch, initial))
    };
    let (_handle, mut ch, initial) = tokio::select! {r=tokio::time::timeout(Duration::from_secs(25),setup)=>r??,_=rx.recv()=>return Ok(())};
    drop(p);
    {
        let mut g = s.lock().unwrap();
        ensure!(g.phase == "connecting", "连接已关闭");
        // Keep the authenticated handle alive for the lifetime of the terminal channel.
        g.obs.connected=Some(now());
        g.obs.last=g.obs.connected;
        g.connection_id = Some(Uuid::new_v4().simple().to_string());
        g.file_marker = format!("\x1e{}F", g.connection_id.as_deref().unwrap()).into_bytes();
        g.append(b"\r\n\x1b[36m--- SSH connected ---\x1b[0m\r\n");
        g.append(&initial);
        g.begin_sync();
        g.send_sync(true)?;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    loop {
        tokio::select! {
            msg=ch.wait()=>match msg{
                Some(ChannelMsg::Data{data}|ChannelMsg::ExtendedData{data,..})=>s.lock().unwrap().consume(&data),
                Some(ChannelMsg::Eof|ChannelMsg::Close)|None=>break,
                Some(ChannelMsg::Failure)=>bail!("服务器拒绝 PTY 或 shell 请求"),_=>{}
            },
            data=rx.recv()=>match data{
                Some(Wire::Data(bytes))=>ch.data(&bytes[..]).await?,
                Some(Wire::Resize(cols,rows))=>ch.window_change(cols.into(),rows.into(),0,0).await?,
                Some(Wire::Close)|None=>{ch.close().await?;break}
            },
            _=tokio::time::sleep_until(deadline),if s.lock().unwrap().phase=="connecting"=>{
                let g=s.lock().unwrap();
                bail!("SSH 登录成功，但未完成 Bash 初始化（剩余 {} 个握手步骤）", g.upload.len())
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn session() -> (Session, mpsc::UnboundedReceiver<Wire>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut s = Session::new(
            Entry {
                session_id: "s".into(),
                profile_id: None,
                name: "demo".into(),
                host: "localhost".into(),
                port: 22,
                user: "test".into(),
            },
            tx,
        );
        s.phase = "ready".into();
        (s, rx)
    }
    #[test]
    fn bootstrap_waits_for_the_new_bash_before_sending_payload() {
        let (mut state, mut rx) = session();
        state.phase = "connecting".into();
        state.begin_sync();
        state.send_sync(true).unwrap();
        let Some(Wire::Data(line)) = rx.try_recv().ok() else { panic!("missing Bash bootstrap") };
        assert_eq!(line.iter().filter(|b| **b == b'\n').count(), 1);
        assert!(!line.windows(11).any(|w| w == b"__bt_source"));
        state.consume(&line); // A PTY echo is not a Bash acknowledgment.
        assert!(rx.try_recv().is_err());
        let ack = format!("\x1e{}A\x1f", state.sync.as_deref().unwrap());
        for byte in ack.bytes() { state.consume(&[byte]); }
        assert!(matches!(rx.try_recv(), Ok(Wire::Data(data)) if data.starts_with(b"__bt_source=")));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn release_publishes_ownership_only_after_acknowledgment() {
        let (mut state, mut rx) = session();
        state.manual = true;
        state.phase = "manual".into();
        state.manual_idle = true;
        state.queue.prompt = true;
        let shared = Arc::new(Mutex::new(state));
        let control = shared.clone();
        let handing_off = std::thread::spawn(move || release(&control));
        assert!(matches!(rx.blocking_recv(), Some(Wire::Data(_))));
        {
            let mut state = shared.lock().unwrap();
            let ack = format!("\x1e{}S\x1f", state.sync.as_ref().unwrap());
            state.consume(ack.as_bytes());
            state.queue.prompt = true;
            assert!(state.execute("echo too-early").is_err());
        }
        let status = handing_off.join().unwrap().unwrap();
        assert_eq!(status["state"], "ready");
        assert_eq!(status["owner"], "agent");
        assert!(shared.lock().unwrap().execute("echo ready").is_ok());
    }

    #[test]
    fn live_terminal_queries_are_ordered_and_scoped_to_manual_ownership() {
        let (mut s, mut rx) = session();
        s.consume(b"\x1b[4;5H\x1b[6n");
        assert!(rx.try_recv().is_err());
        s.manual = true;
        s.phase = "manual".into();
        for piece in [
            b"\x1b[".as_slice(),
            b"6n\x1b[?6",
            b"n\x1b[5n\x1b[c\x1b[>c",
            b"\x1b[2;4f\x1b[6n\x1bc\x1b[6n",
        ] {
            s.consume(piece);
        }
        let mut bytes = Vec::new();
        while let Ok(Wire::Data(reply)) = rx.try_recv() {
            bytes.extend(reply);
        }
        assert_eq!(
            bytes,
            b"\x1b[4;5R\x1b[?4;5R\x1b[0n\x1b[?1;2c\x1b[>0;276;0c\x1b[2;4R\x1b[1;1R"
        );
        s.read(0);
        s.read(0);
        s.consume(b"\x1b[8n\x1b[2c\x1b[?15n");
        assert!(rx.try_recv().is_err());
        s.phase = "synchronizing".into();
        s.consume(b"\x1b[5n");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn parser_streams_immediately_and_retains_twenty_jobs() {
        let (mut s, _rx) = session();
        let mut ids = vec![];
        for _ in 0..21 {
            let id = s.execute("echo demo").unwrap();
            ids.push(id.clone());
            s.consume(format!("\x1e{id}A\x1f").as_bytes());
            for b in format!("echo hidden\x1e{id}B\x1f测🔴").bytes() {
                s.consume(&[b]);
            }
            assert_eq!(s.poll(&id, 0).unwrap()["output"], "测🔴");
            let fake = format!("\x1e{id}Enot-an-end");
            s.consume(fake.as_bytes());
            for b in format!("\x1e{id}E17\x1f").bytes() {
                s.consume(&[b]);
            }
            let r = s.poll(&id, 2).unwrap();
            assert_eq!(r["output"], fake);
            assert_eq!(r["exit_code"], 17);
        }
        assert!(s.poll(&ids[0], 0).is_err());
        assert_eq!(s.read(0)["jobs"].as_array().unwrap().len(), 20);
        assert_eq!(s.poll(&ids[1], 0).unwrap()["exit_code"], 17);
        assert!(!s.read(0)["data"].as_str().unwrap().contains("echo hidden"));
    }
}
