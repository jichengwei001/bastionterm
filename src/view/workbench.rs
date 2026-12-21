use super::*;
use bastion_bridge_gpui::workspace;
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Layout {
    pub selected: String,
    pub files: bool,
    pub hosts: bool,
    pub history: bool,
    pub left: f32,
    pub right: f32,
    pub family: String,
    pub size: f32,
    pub line: f32,
    pub cursor: u8,
}
impl Default for Layout {
    fn default() -> Self {
        Self {
            selected: String::new(),
            files: false,
            hosts: false,
            history: false,
            left: 306.,
            right: 280.,
            family: mono().to_owned(),
            size: 13.,
            line: 1.3,
            cursor: 0,
        }
    }
}
#[derive(Default)]
pub(super) struct Controls {
    pub layout: Layout,
    saved: Layout,
    pub origin: f32,
    pub last_tick: Option<Instant>,
    pane: String,
    source: String,
    connection: Value,
    recipes: Vec<Value>,
    current: Value,
    keys: Vec<String>,
    jobs: Vec<Value>,
}
impl Controls {
    pub(super) fn new(dir: &std::path::Path, cx: &App) -> Self {
        let mut p: Layout = std::fs::read(dir.join("layout.json"))
            .ok()
            .and_then(|v| serde_json::from_slice(&v).ok())
            .unwrap_or_default();
        p.left = p.left.clamp(260., 900.);
        p.right = p.right.clamp(192., 900.);
        p.size = p.size.clamp(9., 28.);
        p.line = p.line.clamp(1., 2.);
        p.cursor = p.cursor.min(3);
        if p.family != mono() && !cx.text_system().all_font_names().contains(&p.family) {
            p.family = mono().to_owned();
        }
        Self {
            layout: p.clone(),
            saved: p,
            ..Default::default()
        }
    }
}
#[derive(Clone)]
pub(super) struct TabDrag(pub String, pub String);
impl Render for TabDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(rgb(0x2b4764))
            .text_color(rgb(0xffffff))
            .child(self.1.clone())
    }
}
fn stamp(time: &Value) -> String {
    time.as_f64()
        .and_then(|v| chrono::DateTime::from_timestamp(v as i64, 0))
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}
fn quality(v: &Value) -> String {
    let q = &v["quality"];
    let duration = q["connected_at"]
        .as_f64()
        .map(|start| {
            let seconds = (q["ended_at"]
                .as_f64()
                .unwrap_or_else(|| chrono::Utc::now().timestamp() as f64)
                - start)
                .max(0.) as u64;
            format!(
                "{:02}:{:02}:{:02}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
        })
        .unwrap_or_else(|| "—".into());
    let reason = q["reason"]
        .as_str()
        .map(|s| format!("\n断线原因  {s}"))
        .unwrap_or_default();
    format!(
        "{}  ·  连接时长 {duration}  ·  最近响应 {}{reason}",
        state_label(v),
        stamp(&q["last_response"])
    )
}
impl View {
    pub(super) fn persist_layout(&mut self) {
        if self.resizing.is_some() || self.state.is_null() {
            return;
        }
        let p = &mut self.work.layout;
        p.selected.clone_from(&self.selected);
        p.history = self.history;
        p.hosts = self.hosts_open;
        p.files = self.files.open;
        p.left = self.left_width;
        p.right = self.right_width;
        if *p != self.work.saved {
            if let Err(e) = store::save(&self.dir.join("layout.json"), p) {
                self.note = format!("布局保存失败：{e}");
            }
            self.work.saved = p.clone();
        }
    }
    pub(super) fn risks(&self, id: Option<&str>, cx: &App) -> Vec<String> {
        let mut result = self.file_loss_risks(id, cx);
        for s in &self.sessions {
            if id.is_some_and(|id| s["session_id"] != id) {
                continue;
            }
            let r = &s["risk"];
            let mut parts = vec![];
            if r["active"].is_string() {
                parts.push(format!(
                    "{} 正在执行任务 {}",
                    str_at(s, "agent_name"),
                    str_at(r, "active").chars().take(8).collect::<String>()
                ));
            }
            if s["queue_depth"].as_u64().unwrap_or(0) > 0 {
                parts.push(format!("{} 项等待执行", s["queue_depth"]));
            }
            for (k, msg) in [
                ("transfer", "文件操作进行中"),
                ("auth", "等待密码"),
                ("manual", "手动输入或程序尚未结束"),
                ("connecting", "正在连接"),
            ] {
                if r[k] == true || r[k].is_string() {
                    parts.push(msg.into());
                }
            }
            if !parts.is_empty() {
                result.push(format!("{} · {}", str_at(s, "tab_name"), parts.join("、")));
            }
        }
        result
    }
    pub(crate) fn request_quit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let risks = self.risks(None, cx);
        if risks.is_empty()
            && self.sessions.iter().all(|s| s["state"] == "disconnected")
            && !self.busy
            && self.reconnecting.is_empty()
        {
            cx.quit();
            return;
        }
        self.confirm_origin = w.focused(cx);
        self.confirm = Some(Confirm::Quit(self.quit_snapshot(cx)));
        w.activate_window();
        w.focus(&self.confirm_buttons[0]);
        cx.notify();
    }
    pub(super) fn quit_snapshot(&self, cx: &App) -> Value {
        json!([
            self.sessions
                .iter()
                .map(|s| json!([s["session_id"], s["connection_id"], s["risk"]]))
                .collect::<Vec<_>>(),
            self.file_loss_risks(None, cx)
        ])
    }
    pub(super) fn move_tab(&mut self, d: &TabDrag, target: &str, cx: &mut Context<Self>) {
        if d.0 != target && self.workspace_interactive() {
            self.queue(
                "workspace",
                json!({"op":"move","session_id":d.0,"target":target}),
            );
            cx.notify();
        }
    }
    pub(super) fn work_key(&mut self, k: &Keystroke, w: &Window) -> bool {
        if self.dialog != Dialog::None
            || self.confirm.is_some()
            || self.search.input.is_some()
            || !self.composition.text.is_empty()
        {
            return false;
        }
        let m = k.modifiers;
        if (if cfg!(target_os = "macos") {
            m.platform
        } else {
            m.control
        }) && !m.alt
        {
            let p = &mut self.work.layout;
            match k.key.as_str() {
                "=" | "+" => p.size = (p.size + 1.).min(28.),
                "-" => p.size = (p.size - 1.).max(9.),
                "0" => p.size = 13.,
                _ => return false,
            }
            self.last_fit = None;
            return true;
        }
        if k.key == "right"
            && m == Modifiers::default()
            && self.focus.is_focused(w)
            && self.ghost().is_some()
        {
            self.queue("complete",json!({"session_id":self.selected,"connection_id":self.connection,"key":self.state["suggestion"]["key"]}));
            return true;
        }
        false
    }
    pub(super) fn ghost(&self) -> Option<&str> {
        let s = self.parser.screen();
        if !self.manual()
            || s.scrollback() != 0
            || s.alternate_screen()
            || !self.composition.text.is_empty()
            || self.state["waiting_for_password"] == true
        {
            return None;
        }
        self.state["suggestion"]["suffix"].as_str()
    }
    pub(super) fn tick_telemetry(&mut self, cx: &mut Context<Self>) {
        if self.dialog == Dialog::Bench
            && matches!(self.work.pane.as_str(), "info" | "tabs")
            && self
                .work
                .last_tick
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
        {
            self.work.last_tick = Some(Instant::now());
            cx.notify();
        }
    }
    fn field_values(&self, cx: &App) -> Vec<String> {
        self.fields
            .iter()
            .map(|f| f.read(cx).content.to_string())
            .collect()
    }
    fn work_fields(
        &mut self,
        values: Vec<(String, String)>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.fields.clear();
        for (value, hint) in values {
            let kind = if self.work.pane == "share" {
                "editor"
            } else {
                "work"
            };
            let input = cx.new(|cx| TextInput::new(kind, value, &hint, cx));
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            self.fields.push(input);
        }
        if let Some(f) = self.fields.first() {
            w.focus(&f.focus_handle(cx))
        } else {
            w.focus(&self.modal_dismiss)
        }
    }
    fn preview_recipe(&self, cx: &App) -> Result<String> {
        let mut values = json!({});
        for (k, v) in self.work.keys.iter().zip(self.field_values(cx)) {
            values[k] = json!(v);
        }
        workspace::render(str_at(&self.work.current, "command"), &values)
    }
    fn work_fill(&mut self, cmd: String) -> Result<()> {
        ensure!(
            !cmd.trim().is_empty() && !cmd.chars().any(char::is_control) && cmd.len() <= 16384,
            "仅可填入单行、无控制字符的命令"
        );
        ensure!(
            self.work.source == self.selected
                && self.work.connection == self.connection
                && self.state["manual_file_ready"] == true,
            "请在原标签接管并回到空闲提示符"
        );
        self.queue("input",json!({"session_id":self.selected,"connection_id":self.work.connection,"data":cmd,"require_idle":true}));
        self.close_dialog();
        Ok(())
    }
    pub(super) fn work_action(
        &mut self,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let (op, key) = id
            .strip_prefix("wb-")
            .unwrap()
            .split_once('/')
            .unwrap_or((&id[3..], ""));
        let index = || key.parse::<usize>().unwrap_or(usize::MAX);
        let call = |a: Value| self.endpoint.action("workspace", &a);
        let mut fields = vec![];
        let blank = |hint: &str| (String::new(), hint.to_string());
        let page = match op {
            "min" => {
                self.confirm = None;
                w.minimize_window();
                return Ok(());
            }
            "info" => "info",
            "go" => {
                ensure!(
                    self.sessions.iter().any(|s| s["session_id"] == key),
                    "标签已关闭"
                );
                self.close_dialog();
                self.select(key);
                return Ok(());
            }
            "tabs" => {
                let s = self
                    .sessions
                    .iter()
                    .find(|s| s["session_id"] == self.selected)
                    .context("请先选择标签")?;
                fields.push((str_at(s, "tab_name").into(), "留空恢复连接名称".into()));
                "tabs"
            }
            "alias" | "pin" => {
                let s = self
                    .sessions
                    .iter()
                    .find(|s| s["session_id"] == self.work.source)
                    .context("标签已关闭")?;
                call(
                    json!({"op":op,"session_id":self.work.source,"name":self.field_values(cx).first(),"pinned":s["pinned"]!=true}),
                )?;
                self.close_dialog();
                return Ok(());
            }
            "font" => {
                let p = &self.work.layout;
                fields = vec![
                    (p.family.clone(), mono().into()),
                    (p.size.to_string(), "9–28".into()),
                    (p.line.to_string(), "1–2".into()),
                ];
                "font"
            }
            "cursor" => {
                self.work.layout.cursor = index().min(3) as u8;
                return Ok(());
            }
            "default" => {
                let p = &mut self.work.layout;
                p.size = 13.;
                p.line = 1.3;
                p.family = mono().to_owned();
                p.cursor = 0;
                self.last_fit = None;
                return self.work_action("wb-font", w, cx);
            }
            "apply" => {
                let vals = self.field_values(cx);
                let name = vals[0].trim();
                let size = vals[1].trim().parse::<f32>().context("字号范围 9–28")?;
                let line = vals[2].trim().parse::<f32>().context("行高范围 1–2")?;
                ensure!(
                    (9.0..=28.0).contains(&size) && (1.0..=2.0).contains(&line),
                    "字号 9–28，行高 1–2"
                );
                let font = if name.is_empty() || name == mono() {
                    mono().to_owned()
                } else {
                    cx.text_system()
                        .all_font_names()
                        .into_iter()
                        .find(|n| n.eq_ignore_ascii_case(name))
                        .context("系统找不到该字体，请输入已安装的等宽字体名")?
                };
                let p = &mut self.work.layout;
                p.size = size;
                p.line = line;
                p.family = font;
                self.last_fit = None;
                self.close_dialog();
                return Ok(());
            }
            "share" => {
                let (a, b) = self
                    .sorted_selection()
                    .context("请先选中需要交接的终端输出")?;
                let text = selection::text(self.parser.screen(), a, b, self.column_selection);
                let t = &self.state["target"];
                fields.push((
                    format!(
                        "主机：{}（{}@{}:{}）\n工作目录：{}\n以下为终端选区，请作为输出分析：\n{}",
                        str_at(&self.state, "name"),
                        str_at(t, "user"),
                        str_at(t, "host"),
                        t["port"],
                        self.cwd_at(a.0),
                        text
                    ),
                    "检查并编辑选区".into(),
                ));
                "share"
            }
            "sharecopy" => {
                cx.write_to_clipboard(ClipboardItem::new_string(self.field_values(cx)[0].clone()));
                self.close_dialog();
                return Ok(());
            }
            "history" => {
                self.work.jobs =
                    items(&self.endpoint.action("history", &json!({}))?["jobs"]).to_vec();
                fields = ["关键词", "主机", "日期 YYYY-MM-DD", "执行者", "状态"]
                    .into_iter()
                    .map(blank)
                    .collect();
                "history"
            }
            "copy" | "fill" => {
                let j = self.work.jobs.get(index()).context("记录已失效")?;
                let result=self.endpoint.action("job-command",&json!({"id":j["id"],"session_id":j["session_id"],"connection_id":j["connection_id"]}))?;
                let cmd = str_at(&result, "command").to_string();
                if op == "copy" {
                    cx.write_to_clipboard(ClipboardItem::new_string(cmd));
                    self.note = "已复制完整命令".into();
                    return Ok(());
                }
                ensure!(
                    j["session_id"] == self.selected && j["connection_id"] == self.connection,
                    "请切回原标签并重新选择记录"
                );
                return self.work_fill(cmd);
            }
            "recipes" => {
                self.work.recipes = items(&call(json!({"op":"read"}))?["recipes"]).to_vec();
                "recipes"
            }
            "new" | "edit" | "use" => {
                let r = if op == "new" {
                    Value::Null
                } else {
                    self.work
                        .recipes
                        .get(index())
                        .context("快捷命令已删除")?
                        .clone()
                };
                self.work.current = r.clone();
                if op == "use" {
                    self.work.keys = workspace::parameters(str_at(&r, "command"))?;
                    fields = self.work.keys.iter().map(|k| blank(k)).collect();
                    "preview"
                } else {
                    fields = [
                        ("project", "项目"),
                        ("name", "名称"),
                        ("command", "systemctl status {{服务}}"),
                    ]
                    .into_iter()
                    .map(|(k, h)| (str_at(&r, k).to_string(), h.to_string()))
                    .collect();
                    "edit"
                }
            }
            "save" | "remove" => {
                let v = self.field_values(cx);
                call(
                    json!({"op":op,"id":self.work.current["id"],"project":v[0],"name":v[1],"command":v[2]}),
                )?;
                return self.work_action("wb-recipes", w, cx);
            }
            "insert" => return self.work_fill(self.preview_recipe(cx)?),
            "clip" => {
                cx.write_to_clipboard(ClipboardItem::new_string(self.preview_recipe(cx)?));
                self.note = "已复制".into();
                return Ok(());
            }
            _ => anyhow::bail!("无效操作"),
        };
        if self.dialog != Dialog::Bench {
            self.work.source = self.selected.clone();
            self.work.connection = self.connection.clone();
        }
        self.dialog = Dialog::Bench;
        self.work.pane = page.into();
        self.dialog_scroll.set_offset(Point::default());
        self.work_fields(fields, w, cx);
        Ok(())
    }
    pub(super) fn bench_body(&self, cx: &Context<Self>) -> Div {
        let mut d = div().flex().flex_col().flex_none().mt(px(14.)).gap(px(9.));
        let row = || {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .flex_wrap()
        };
        let pane = self.work.pane.as_str();
        let nav = if matches!(pane, "edit" | "preview") {
            "recipes"
        } else {
            pane
        };
        let mut actions = row();
        for (id, label) in [
            ("recipes", "快捷命令"),
            ("history", "历史检索"),
            ("tabs", "标签"),
            ("font", "字体"),
            ("info", "连接与 MCP"),
        ] {
            actions = actions.child(self.btn(
                format!("wb-{id}"),
                label,
                if id == nav { "primary" } else { "bare" },
                id != "tabs" || !self.selected.is_empty(),
                cx,
            ));
        }
        if pane != "share" {
            d = d.child(actions);
        }
        let entry = |i: usize| {
            div()
                .min_w_0()
                .flex_1()
                .p(px(6.))
                .border_1()
                .rounded(px(4.))
                .border_color(rgb(self.theme.color("border-strong")))
                .bg(rgb(self.theme.color("input-bg")))
                .child(self.fields[i].clone())
        };
        let field = |i: usize, title: &str| {
            row()
                .child(self.label(title.to_owned(), "secondary", 12.).w(px(62.)))
                .child(entry(i))
        };
        let can = self.state["manual_file_ready"] == true
            && self.work.source == self.selected
            && self.work.connection == self.connection;
        let values = self.field_values(cx);
        let tab = |id: &Value| self.sessions.iter().find(|s| s["session_id"] == *id);
        match pane {
            "tabs" => {
                d = d
                    .child(self.label(quality(&self.state), "secondary", 12.))
                    .child(field(0, "短名称"))
                    .child(
                        row()
                            .child(self.btn("wb-alias", "保存名称", "primary", true, cx))
                            .child(self.btn(
                                "wb-pin",
                                if self.sessions.iter().any(|s| {
                                    s["session_id"] == self.selected && s["pinned"] == true
                                }) {
                                    "取消固定"
                                } else {
                                    "固定标签"
                                },
                                "",
                                true,
                                cx,
                            )),
                    )
                    .child(self.label(
                        "拖动标签可在同组内排序。短名称不影响连接配置和 MCP 会话编号。",
                        "muted",
                        12.,
                    ));
            }
            "font" => {
                d = d.child(field(0, "等宽字体")).child(
                    row()
                        .child(self.label("字号", "secondary", 12.).w(px(62.)))
                        .child(entry(1))
                        .child(self.label("行高", "secondary", 12.))
                        .child(entry(2)),
                );
                let mut cur = row().child(self.label("光标", "secondary", 12.).w(px(62.)));
                for (i, label) in ["跟随终端", "方块", "下划线", "竖线"]
                    .into_iter()
                    .enumerate()
                {
                    cur = cur.child(self.btn(
                        format!("wb-cursor/{i}"),
                        label,
                        if i == self.work.layout.cursor as usize {
                            "primary"
                        } else {
                            ""
                        },
                        true,
                        cx,
                    ));
                }
                d = d
                    .child(cur)
                    .child(self.label(
                        format!(
                            "{} 配合 + / − / 0 放大、缩小或恢复字号",
                            if cfg!(windows) { "Ctrl" } else { "⌘" }
                        ),
                        "muted",
                        12.,
                    ))
                    .child(
                        row()
                            .child(self.btn("wb-apply", "应用", "primary", true, cx))
                            .child(self.btn("wb-default", "恢复默认", "", true, cx)),
                    );
            }
            "recipes" => {
                d = d.child(
                    row()
                        .child(self.btn("wb-new", "＋ 新建快捷命令", "", true, cx))
                        .child(self.label("选择命令后预览，填入后按回车执行。", "muted", 12.)),
                );
                let mut group = None;
                for (i, r) in self.work.recipes.iter().enumerate() {
                    let project = str_at(r, "project");
                    if group != Some(project) {
                        group = Some(project);
                        d = d.child(
                            self.label(
                                if project.is_empty() {
                                    "未分类"
                                } else {
                                    project
                                }
                                .to_string(),
                                "green",
                                12.,
                            )
                            .mt(px(6.)),
                        );
                    }
                    d = d.child(
                        row()
                            .child(
                                self.btn(
                                    format!("wb-use/{i}"),
                                    str_at(r, "name").to_string(),
                                    "",
                                    true,
                                    cx,
                                )
                                .max_w(px(240.))
                                .overflow_hidden(),
                            )
                            .child(
                                self.label(str_at(r, "command").to_string(), "secondary", 11.)
                                    .font_family(mono())
                                    .min_w_0()
                                    .flex_1()
                                    .truncate(),
                            )
                            .child(self.btn(format!("wb-edit/{i}"), "编辑", "bare", true, cx)),
                    );
                }
            }
            "edit" => {
                d=d.child(field(0,"项目")).child(field(1,"名称")).child(field(2,"命令"))
 .child(self.label("参数用空格分隔，如 systemctl status {{服务}}。快捷命令保存在本机，请勿保存密码或令牌。","muted",12.))
 .child(row().child(self.btn("wb-save","保存","primary",true,cx)).when(self.work.current.is_object(),|r|r.child(self.btn("wb-remove","删除此命令","danger",true,cx))));
            }
            "preview" => {
                d = d.child(self.label(
                    str_at(&self.work.current, "name").to_string(),
                    "text",
                    14.,
                ));
                for (i, key) in self.work.keys.iter().enumerate() {
                    d = d.child(field(i, key));
                }
                let cmd = self.preview_recipe(cx);
                let ok = cmd.is_ok();
                d = d
                    .child(
                        self.label(cmd.unwrap_or_else(|e| e.to_string()), "secondary", 13.)
                            .font_family(mono()),
                    )
                    .child(
                        row()
                            .child(self.btn("wb-insert", "填入终端", "primary", ok && can, cx))
                            .child(self.btn("wb-clip", "复制命令", "", ok, cx)),
                    )
                    .child(self.label(
                        if can {
                            "只填入当前命令行，确认后按回车执行。"
                        } else {
                            "接管当前标签并回到空闲提示符后可填入。"
                        },
                        "muted",
                        12.,
                    ));
            }
            "history" => {
                d = d
                    .child(row().child(entry(0)).child(entry(1)))
                    .child(row().child(entry(2)).child(entry(3)).child(entry(4)))
                    .child(self.label(
                        "每个标签最近 20 条 Agent 记录。人工接管后可填入本标签的单行命令。",
                        "muted",
                        11.,
                    ));
                let mut count = 0;
                for (i, j) in self.work.jobs.iter().enumerate() {
                    let name = tab(&j["session_id"])
                        .map(|s| str_at(s, "tab_name"))
                        .unwrap_or_else(|| str_at(j, "name"));
                    let date = stamp(&j["started_at"]);
                    let status = match str_at(j, "status") {
                        "completed" if j["exit_code"] == 0 => "成功",
                        "completed" => "失败",
                        "running" => "运行中",
                        "cancelled" => "取消",
                        "disconnected" => "已断开",
                        _ => "结束",
                    };
                    let cmd = str_at(j, "command");
                    let agent = str_at(j, "agent_name");
                    let host = format!(
                        "{name} {} {}",
                        str_at(j, "name"),
                        tab(&j["session_id"])
                            .map(|s| str_at(&s["target"], "host"))
                            .unwrap_or("")
                    );
                    let st = format!("{status} {} {}", str_at(j, "status"), j["exit_code"]);
                    if [cmd, &host, &date, agent, &st]
                        .iter()
                        .zip(&values)
                        .any(|(v, k)| !v.to_lowercase().contains(&k.trim().to_lowercase()))
                    {
                        continue;
                    }
                    count += 1;
                    d = d.child(
                        div()
                            .flex_none()
                            .pt(px(6.))
                            .border_t_1()
                            .border_color(rgb(self.theme.color("border")))
                            .child(
                                row()
                                    .child(
                                        self.label(
                                            format!("{name} · {agent} · {date} · {status}"),
                                            "secondary",
                                            11.,
                                        )
                                        .min_w_0()
                                        .flex_1()
                                        .truncate(),
                                    )
                                    .child(self.btn(
                                        format!("wb-copy/{i}"),
                                        "复制",
                                        "bare",
                                        true,
                                        cx,
                                    ))
                                    .child(self.btn(
                                        format!("wb-fill/{i}"),
                                        "填入",
                                        "",
                                        can && j["session_id"] == self.selected
                                            && j["connection_id"] == self.connection
                                            && !cmd.chars().any(char::is_control),
                                        cx,
                                    )),
                            )
                            .child(self.label(cmd.to_owned(), "text", 12.).font_family(mono()))
                            .when(j["cwd"].is_string(), |d| {
                                d.child(self.label(
                                    format!("执行目录  {}", str_at(j, "cwd")),
                                    "muted",
                                    11.,
                                ))
                            }),
                    );
                }
                if count == 0 {
                    d = d.child(self.label("暂无匹配记录", "muted", 12.));
                }
            }
            "share" => {
                d = d
                    .child(self.label(
                        "请检查主机、目录和选区，删去敏感信息后再复制。",
                        "amber",
                        12.,
                    ))
                    .child(div().h(px(254.)).flex().child(entry(0)))
                    .child(row().child(self.btn(
                        "wb-sharecopy",
                        "复制交接内容",
                        "primary",
                        true,
                        cx,
                    )));
            }
            "info" => {
                let b = &self.state["bridge"];
                d = d
                    .child(self.label(quality(&self.state), "secondary", 12.))
                    .child(self.label(
                        format!(
                            "{}   ·   v{}   ·   {} 个窗口",
                            str_at(b, "url"),
                            str_at(b, "version"),
                            b["windows"]
                        ),
                        "text",
                        13.,
                    ))
                    .child(self.label("最近的 MCP 请求 · 仅保留本次运行的请求摘要", "muted", 12.));
                if b["windows"] == 0 {
                    d = d.child(self.label("请先打开终端窗口，再调用 MCP。", "amber", 12.));
                }
                for (i, e) in items(&b["requests"]).iter().enumerate() {
                    let dest = tab(&e["session_id"]);
                    let label = dest.map(|s| str_at(s, "tab_name")).unwrap_or(
                        if e["session_id"].is_string() {
                            "已关闭"
                        } else {
                            "全局"
                        },
                    );
                    d = d.child(
                        row()
                            .child(
                                self.label(
                                    format!(
                                        "{}  {}  {}  {}",
                                        stamp(&json!(e["at"].as_i64().unwrap_or_default() / 1000)),
                                        str_at(e, "agent"),
                                        str_at(e, "tool"),
                                        str_at(e, "status")
                                    ),
                                    "secondary",
                                    11.,
                                )
                                .flex_1()
                                .min_w_0(),
                            )
                            .child(
                                self.btn(
                                    format!("wb-go/{}", str_at(e, "session_id")),
                                    label.to_owned(),
                                    "bare",
                                    dest.is_some(),
                                    cx,
                                )
                                .id(SharedString::from(format!("mcp-{i}"))),
                            ),
                    );
                }
                if items(&b["requests"]).is_empty() {
                    d = d.child(self.label("尚无请求", "muted", 12.));
                }
            }
            _ => {}
        }
        d
    }
}
