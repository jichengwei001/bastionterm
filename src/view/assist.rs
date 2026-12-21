use super::*;
use std::{collections::HashMap, fs, path::Path};
#[derive(Clone, Copy, Default)]
struct Mark {
    epoch: usize,
    row: usize,
    last: usize,
}
pub(super) struct Assist {
    marks: HashMap<String, Mark>,
    pub(super) handoff_connection: Value,
    diff: Value,
    success: bool,
    terminal: AnyWindowHandle,
}
impl Assist {
    pub(super) fn new(dir: &Path, terminal: AnyWindowHandle) -> Self {
        Self {
            marks: HashMap::new(),
            handoff_connection: Value::Null,
            diff: Value::Null,
            success: dir.join("notify-success").is_file(),
            terminal,
        }
    }
    pub(super) fn reset(&mut self) {
        self.marks.clear();
        self.diff = Value::Null;
    }
}

pub(super) fn progress(j: &Value) -> String {
    let op = match str_at(j, "op") {
        "upload" => "↑ 上传",
        "download" => "↓ 下载",
        "write" => "写入",
        "list" => "列目录",
        "read" => "读取",
        _ => "文件",
    };
    let n = j["bytes"].as_u64().unwrap_or(0);
    let all = j["total"].as_u64().unwrap_or(0);
    let state = match str_at(j, "status") {
        "running" if all > 0 => format!("{}% · {n}/{all} B", n.saturating_mul(100) / all),
        "running" => format!("进行中 · {n} B"),
        "queued" => "排队中".into(),
        "completed" if j["verified"] == true => format!("已校验 · {n} B"),
        "completed" => "已完成".into(),
        "cancelled" => "已取消".into(),
        "disconnected" => "连接已换 · 请核对结果".into(),
        _ => "失败".into(),
    };
    format!("{op} · {state}")
}

fn reason(v: &Value) -> &'static str {
    match str_at(v, "waiting_for") {
        "password" => "请在当前终端的密码框中完成认证。",
        "verification" => "核对任务后，请接管并在本机输入验证信息。",
        "confirmation" => "需要人工确认。接管后可在当前终端回答。",
        "paused" => "已暂停后续任务。前台任务继续运行，点击继续派发可恢复。",
        "human" if v["can_release"] != true => {
            "人工操作中。请回答前台提示或按 Ctrl C 中断，回到提示符再交还。"
        }
        "human" => "终端空闲，可交还 Agent。",
        "file" => "文件正在占用终端，其他操作等待提示符。",
        "busy" | "queued" => "等待终端空闲。可接管当前前台程序，也可仅暂停后续任务。",
        "disconnected" => "连接已断开。重连后请先核对远端状态。",
        _ => "终端空闲，任务按提交顺序执行。",
    }
}
impl View {
    // Use transcript character offsets, never search the command string:
    // repeated commands, ANSI escapes and double-width glyphs are common.
    pub(super) fn write_marked(&mut self, data: &str, end: u64, jobs: &[Value]) {
        let start = end.saturating_sub(data.chars().count() as u64);
        let mut events = vec![];
        self.assist
            .marks
            .retain(|id, _| jobs.iter().any(|j| j["id"] == id.as_str()));
        for j in jobs {
            for k in ["start_offset", "end_offset"] {
                if let Some(offset) = j[k].as_u64().filter(|v| *v >= start && *v <= end) {
                    events.push((offset, k == "end_offset", str_at(j, "id")));
                }
            }
        }
        events.sort_unstable();
        let mut left = data;
        let mut last = start;
        for (offset, finish, id) in events {
            let n = left
                .char_indices()
                .nth((offset - last) as usize)
                .map_or(left.len(), |(i, _)| i);
            self.parser.process(&left.as_bytes()[..n]);
            left = &left[n..];
            last = offset;
            let s = self.parser.screen();
            let (epoch, base) = s.history_origin();
            let row = base + s.history_rows() + usize::from(s.cursor_position().0);
            if finish {
                if let Some(m) = self.assist.marks.get_mut(id).filter(|m| m.epoch == epoch) {
                    m.last = row;
                }
            } else {
                self.assist.marks.insert(
                    id.to_owned(),
                    Mark {
                        epoch,
                        row,
                        last: row,
                    },
                );
            }
        }
        self.parser.process(left.as_bytes());
    }
    pub(super) fn cwd_at(&self, row: usize) -> String {
        let (epoch, base) = self.parser.screen().history_origin();
        self.jobs
            .iter()
            .find_map(|j| {
                let m = self.assist.marks.get(str_at(j, "id"))?;
                (m.epoch == epoch && (m.row..=m.last).contains(&(base + row)))
                    .then(|| str_at(j, "cwd"))
            })
            .unwrap_or_else(|| {
                if self.jobs.iter().any(|j| {
                    j["start_offset"].is_number()
                        && !self.assist.marks.contains_key(str_at(j, "id"))
                }) {
                    ""
                } else {
                    str_at(&self.state, "cwd")
                }
            })
            .to_owned()
    }
    pub(super) fn jump_to(&mut self, id: &str) {
        let s = self.parser.screen();
        let (epoch, base) = s.history_origin();
        if let Some(m) = self
            .assist
            .marks
            .get(id)
            .filter(|m| m.epoch == epoch && m.row >= base)
        {
            let r = m.row - base;
            let scroll = s.history_rows().saturating_sub(r.saturating_sub(1));
            let end = m
                .last
                .saturating_sub(base)
                .min(s.history_rows() + usize::from(s.size().0) - 1);
            self.selection = Some(((r, 0), (end.max(r), s.size().1)));
            self.parser.set_scrollback(scroll);
            self.note.clear();
        } else {
            self.note = "这段输出已移出当前终端缓存，可尝试单独复制结果。".into();
        }
    }
    pub(super) fn agent_file_bar(&self, cx: &Context<Self>) -> Div {
        let tasks = items(&self.state["agent_files"]);
        let Some(j) = tasks
            .iter()
            .find(|j| j["status"] == "running")
            .or(tasks.first())
        else {
            return div();
        };
        let path = str_at(j, "path").to_owned();
        div()
            .flex_none()
            .flex()
            .flex_col()
            .px(px(8.))
            .py(px(4.))
            .border_t_1()
            .border_color(rgb(self.theme.color("border")))
            .child(
                self.btn("as-files", progress(j), "bare", true, cx)
                    .h(px(21.))
                    .px_0()
                    .justify_start()
                    .overflow_hidden(),
            )
            .child(
                self.label(path.clone(), "muted", 11.)
                    .truncate()
                    .id("agent-path")
                    .tooltip(hover_tip(path, self.theme)),
            )
    }
    pub(super) fn assist_settings(&self, cx: &Context<Self>) -> Div {
        let active = self.access_config_ready();
        div()
            .mt(px(10.))
            .flex()
            .flex_wrap()
            .gap(px(5.))
            .child(self.btn("wb-info","连接与请求","",true,cx))
            .child(self.btn(
                "as-notify",
                if self.assist.success {
                    "成功通知 ✓"
                } else {
                    "成功通知 · 关"
                },
                "",
                true,
                cx,
            ))
            .child(self.btn("as-upload", "启用并打开上传目录", "", active, cx))
            .child(self.btn("as-download", "启用并打开下载目录", "", active, cx))
            .when(!self.note.is_empty(), |d| {
                d.child(self.label(self.note.clone(), "secondary", 11.))
            })
    }
    pub(super) fn assist_action(&mut self, id: &str, cx: &mut Context<Self>) -> Result<()> {
        let (action, task) = id.split_once('/').unwrap_or((id, ""));
        let args = json!({"session_id":self.selected,"connection_id":self.connection,"id":task});
        match action {
            "as-show"|"as-files"=>{self.assist.diff=Value::Null;self.dialog=Dialog::Assist;},
            "as-notify"=>{
                let path=self.dir.join("notify-success");
                if self.assist.success{if path.exists(){fs::remove_file(path)?;}}else{store::save(&path,&true)?;}
                self.assist.success=!self.assist.success;
            }
            "as-upload"|"as-download"=>{
                let agent=str_at(&self.desktop,"selected");
                ensure!(self.access_config_ready()&&!agent.is_empty()&&agent.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'||b==b'_'),"请先选择已授权的 Agent");
                let mut p=self.dir.clone();
                for part in ["exchange",agent,&action[3..]]{
                    p.push(part);
                    if !p.try_exists()?{
                        let mut opt=fs::DirBuilder::new();
                        #[cfg(unix)] {use std::os::unix::fs::DirBuilderExt;opt.mode(0o700);}
                        opt.create(&p)?;
                    }
                    let meta=fs::symlink_metadata(&p)?;
                    ensure!(meta.is_dir()&&!meta.file_type().is_symlink(),"请使用真实的交换目录");
                    #[cfg(windows)] {use std::os::windows::fs::MetadataExt;ensure!(meta.file_attributes()&0x400==0,"不能使用重解析目录");}
                }
                cx.open_with_system(&p);
                self.note="该 Agent 已启用此目录，删除空目录可取消授权。".into();
            }
            "as-jump"=>self.jump_to(task),
            "as-copy-diff"=>{cx.write_to_clipboard(ClipboardItem::new_string(str_at(&self.assist.diff,"diff").to_owned()));self.note="已复制完整差异".into();}
            "as-copy"=>{
                let r=self.endpoint.action("job-result",&args)?;
                ensure!(r["truncated"]!=true,"这条命令的完整结果已过期，请按行查看保留部分");
                let out=str_at(&r,"output");
                ensure!(!out.is_empty(),"该命令没有输出");
                cx.write_to_clipboard(ClipboardItem::new_string(out.to_owned()));
                self.note="已复制这条命令的输出".into();
            }
            "as-pause"=>self.queue("pause",json!({"session_id":self.selected,"connection_id":self.connection,"paused":self.state["paused"]!=true})),
            "as-submit"=>{
                ensure!(self.dialog==Dialog::Handoff && self.assist.handoff_connection==self.connection && self.manual()&&self.state["can_release"]==true,"连接或提示符已变化，请关闭后重新核对");
                let note=self.fields[0].read(cx).content.trim().to_string();
                ensure!(note.chars().count()<=240,"附言请控制在 240 字内");
                self.close_dialog();
                self.busy=true;
                self.queue("release",json!({"session_id":self.selected,"connection_id":self.connection,"note":note}));
            }
            "as-diff"|"as-cancel"=>{
                let mut a=args;a["cancel"]=json!(action=="as-cancel");
                self.assist.diff=if self.assist.diff["id"]==task&&action=="as-diff"{Value::Null}else{self.endpoint.action("file-task",&a)?};
            }
            _=>anyhow::bail!("未知操作")
        }
        Ok(())
    }
    pub(super) fn assist_body(&self, cx: &Context<Self>) -> Div {
        let v = &self.state;
        let mut d = div()
            .flex()
            .flex_col()
            .gap(px(9.))
            .mt(px(18.))
            .child(self.label(
                format!("{}   ·   {}", str_at(v, "name"), str_at(v, "cwd")),
                "secondary",
                12.,
            ));
        if !self.note.is_empty() {
            d = d.child(self.label(self.note.clone(), "danger", 12.));
        }
        if self.dialog == Dialog::Handoff {
            return d
                .child(self.label(
                    "附言会发给 Agent（可留空）。请勿输入密码、验证码或密钥。",
                    "muted",
                    12.,
                ))
                .child(self.fields[0].clone())
                .child(self.btn(
                    "as-submit",
                    "确认交还  ↵",
                    "release",
                    v["can_release"] == true,
                    cx,
                ));
        }
        d = d.child(div().flex().gap(px(8.)).child(self.btn("wb-tabs","标签设置","",true,cx)).child(self.btn("wb-info","连接详情","",true,cx)))
            .child(self.label(reason(v), "text", 13.)).child(self.btn(
            "as-pause",
            if v["paused"] == true {
                "继续派发"
            } else {
                "暂停后续任务"
            },
            "",
            v["owner"] != "human",
            cx,
        ));
        if let Some(note) = v["handoff"]["note"].as_str().filter(|s| !s.is_empty()) {
            d = d.child(self.label(format!("上次交还   {note}"), "muted", 12.));
        }
        for (i, q) in items(&v["queue"]).iter().enumerate() {
            d = d.child(self.label(
                format!(
                    "{}   {}   ·   {}",
                    i + 1,
                    str_at(q, "agent_name"),
                    if q["kind"] == "file" {
                        "文件操作"
                    } else {
                        "终端命令"
                    }
                ),
                "secondary",
                12.,
            ));
        }
        for j in items(&v["agent_files"]) {
            let id = str_at(j, "id");
            let mut row = div()
                .flex()
                .items_center()
                .justify_between()
                .child(self.label(
                    format!("{}   ·   {}", str_at(j, "agent_name"), progress(j)),
                    "text",
                    12.,
                ));
            if j["has_diff"] == true && !matches!(str_at(j, "status"), "queued" | "running") {
                row = row.child(self.btn(
                    format!("as-diff/{id}"),
                    if self.assist.diff["id"] == id {
                        "收起差异"
                    } else {
                        "查看差异"
                    },
                    "",
                    true,
                    cx,
                ));
            } else if matches!(str_at(j, "status"), "queued" | "running") {
                row =
                    row.child(self.btn(format!("as-cancel/{id}"), "取消任务", "danger", true, cx));
            }
            let path = str_at(j, "path").to_owned();
            d = d
                .child(
                    row.mt(px(5.))
                        .border_t_1()
                        .border_color(rgb(self.theme.color("border")))
                        .pt(px(8.)),
                )
                .child(self.label(path, "secondary", 12.).font_family(mono()));
            if !str_at(j, "error").is_empty() {
                d = d.child(self.label(
                    format!(
                        "{}  {}",
                        str_at(j, "error"),
                        str_at(&j["guidance"], "action")
                    ),
                    "danger",
                    12.,
                ));
            }
            if self.assist.diff["id"] == id {
                let diff = str_at(&self.assist.diff, "diff");
                if diff.lines().count() > 500 {
                    d = d
                        .child(self.label("预览显示前 500 行", "muted", 11.))
                        .child(self.btn("as-copy-diff", "复制完整差异", "", true, cx));
                }
                for line in diff.lines().take(500) {
                    d = d.child(
                        self.label(
                            line.to_string(),
                            if line.starts_with('+') {
                                "green"
                            } else if line.starts_with('-') {
                                "danger"
                            } else {
                                "secondary"
                            },
                            11.,
                        )
                        .font_family(mono()),
                    );
                }
            }
        }
        d
    }
}

// An in-process, non-activating GPUI notification. Never pass terminal text,
// credentials, host names or paths to a desktop or lock-screen notification.
struct Notice {
    terminal: AnyWindowHandle,
    view: WeakEntity<View>,
    id: String,
    connection: Value,
    theme: Theme,
    message: &'static str,
}
impl Render for Notice {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("notice")
            .size_full()
            .bg(rgb(self.theme.color("panel")))
            .p(px(15.))
            .cursor_pointer()
            .border_1()
            .border_color(rgb(self.theme.color("border-strong")))
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(self.theme.color("green")))
                    .child("BastionTerm   ·   查看标签  ↗"),
            )
            .child(
                div()
                    .text_size(px(14.))
                    .text_color(rgb(self.theme.color("text")))
                    .child(self.message),
            )
            .on_click(cx.listener(|n, _, w, cx| {
                w.remove_window();
                let _ = n.terminal.update(cx, |_, w, cx| {
                    cx.activate(true);
                    w.activate_window();
                    let _ = n.view.update(cx, |v, cx| {
                        if v.selected != n.id
                            && v.workspace_interactive()
                            && v.sessions.iter().any(|s| {
                                s["session_id"] == n.id && s["connection_id"] == n.connection
                            })
                        {
                            v.select(&n.id);
                        }
                        cx.notify();
                    });
                });
            }))
    }
}
impl View {
    pub(super) fn watch_sessions(&self, list: &[Value], cx: &mut Context<Self>) {
        let mut slot = 0;
        for s in list {
            let Some(old) = self
                .sessions
                .iter()
                .find(|p| p["session_id"] == s["session_id"])
            else {
                continue;
            };
            let done = &s["last_finished"];
            let message = if s["waiting_for_password"] == true
                && old["waiting_for_password"] != true
            {
                "需要你在终端中输入密码"
            } else if s["waiting_for"] == "verification" && old["waiting_for"] != "verification" {
                "终端需要本机验证"
            } else if s["waiting_for"] == "confirmation" && old["waiting_for"] != "confirmation" {
                "终端正在等待确认"
            } else if s["state"] == "disconnected" && old["state"] != "disconnected" {
                "SSH 已断开，请核对任务状态"
            } else if s["last_file"].is_object()
                && old["last_file"] != s["last_file"]
                && old["connection_id"] == s["connection_id"]
            {
                if s["last_file"]["status"] == "failed" {
                    "文件任务失败，请查看详情"
                } else if self.assist.success && s["last_file"]["status"] == "completed" {
                    "文件任务已完成"
                } else {
                    continue;
                }
            } else if done.is_object()
                && done["status"] != "cancelled"
                && old["last_finished"] != *done
                && old["connection_id"] == s["connection_id"]
            {
                if done["ok"] == false {
                    "命令未成功，请查看执行记录"
                } else if self.assist.success {
                    "命令已完成"
                } else {
                    continue;
                }
            } else {
                continue;
            };
            let notice = Notice {
                terminal: self.assist.terminal,
                view: cx.weak_entity(),
                id: str_at(s, "session_id").to_owned(),
                connection: s["connection_id"].clone(),
                message,
                theme: self.theme,
            };
            let Some(display) = cx.primary_display() else {
                continue;
            };
            let b = display.bounds();
            let frame = Bounds::new(
                point(b.right() - px(336.), b.top() + px(54. + slot as f32 * 92.)),
                size(px(316.), px(80.)),
            );
            slot += 1;
            cx.defer(move |cx| {
                if let Ok(popup) = cx.open_window(
                    WindowOptions {
                        titlebar: None,
                        focus: false,
                        kind: WindowKind::PopUp,
                        is_movable: false,
                        is_resizable: false,
                        window_bounds: Some(WindowBounds::Windowed(frame)),
                        ..Default::default()
                    },
                    |_, cx| cx.new(|_| notice),
                ) {
                    cx.spawn(async move |cx| {
                        Timer::after(Duration::from_secs(9)).await;
                        let _ = popup.update(cx, |_, w, _| w.remove_window());
                    })
                    .detach();
                }
            });
        }
    }
}

impl View {
    pub(super) fn resize_marked(&mut self, rows: u16, cols: u16) {
        resize_job_ranges(&mut self.parser, &mut self.assist.marks, rows, cols);
    }
}

// Store absolute row numbers between writes, but resize using retained-buffer
// coordinates. The VT grid maps both ends as it rewraps, including wide glyphs.
fn resize_job_ranges(
    parser: &mut vt100::Parser,
    marks: &mut HashMap<String, Mark>,
    rows: u16,
    cols: u16,
) {
    let screen = parser.screen();
    let (epoch, base) = screen.history_origin();
    let ranges: Vec<_> = marks
        .drain()
        .filter(|(_, m)| m.epoch == epoch && m.row >= base && m.last >= m.row)
        .collect();
    let mut positions = Vec::with_capacity(2 * ranges.len());
    for (_, m) in &ranges {
        let last = m.last - base;
        // The final physical row can itself wrap after narrowing a pane.
        let col = (0..screen.size().1)
            .rev()
            .find(|&c| {
                screen
                    .buffer_cell(last, c)
                    .is_some_and(|cell| cell.has_contents() || cell.is_wide_continuation())
            })
            .unwrap_or(0);
        positions.extend([Some((m.row - base, 0)), Some((last, col))]);
    }
    parser.set_size_with_anchors(rows, cols, &mut positions);
    let (epoch, origin) = parser.screen().history_origin();
    for ((id, _), pair) in ranges.into_iter().zip(positions.chunks_exact(2)) {
        if let [Some((first, _)), Some((last, _))] = pair {
            marks.insert(
                id,
                Mark {
                    epoch,
                    row: origin + first,
                    last: origin + last,
                },
            );
        }
    }
}

#[cfg(test)]
mod resize_tests {
    use super::{HashMap, Mark, resize_job_ranges};

    #[test]
    fn side_panels_preserve_job_boundaries_across_wraps() {
        let mut p = vt100::Parser::new(4, 16, 100);
        p.process("1234567界ABCDE\r\noutput-甲乙-xyz\r\nnext\r\n$".as_bytes());
        let mut marks = HashMap::from([
            (
                "job".to_owned(),
                Mark {
                    epoch: 0,
                    row: 1,
                    last: 1,
                },
            ),
            (
                "other".to_owned(),
                Mark {
                    epoch: 0,
                    row: 2,
                    last: 2,
                },
            ),
        ]);
        for (h, w) in [(3, 5), (5, 8), (2, 8), (3, 16), (5, 16)] {
            resize_job_ranges(&mut p, &mut marks, h, w);
            let s = p.screen();
            let base = s.history_origin().1;
            for (id, text) in [("job", "output-甲乙-xyz"), ("other", "next")] {
                let m = marks[id];
                assert_eq!(s.buffer_text((m.row - base, 0), (m.last - base, w)), text);
            }
        }
    }

    #[test]
    fn narrowing_evicts_old_marks_instead_of_pointing_at_a_different_job() {
        let mut p = vt100::Parser::new(3, 12, 1);
        p.process(b"123456789ABC\r\nkeep\r\n$");
        let mut marks = HashMap::from([
            (
                "old".to_owned(),
                Mark {
                    epoch: 0,
                    row: 0,
                    last: 0,
                },
            ),
            (
                "keep".to_owned(),
                Mark {
                    epoch: 0,
                    row: 1,
                    last: 1,
                },
            ),
            (
                "stale".to_owned(),
                Mark {
                    epoch: 9,
                    row: 1,
                    last: 1,
                },
            ),
        ]);
        resize_job_ranges(&mut p, &mut marks, 3, 4);
        assert_eq!(marks.len(), 1);
        assert_eq!(p.screen().history_origin(), (0, 1));
        assert_eq!(marks["keep"].row, 3);
        let mut positions = [None, Some((2, 0)), Some((100, 0))];
        p.set_size_with_anchors(3, 12, &mut positions);
        assert_eq!(positions, [None, Some((1, 0)), None]);
    }
}
