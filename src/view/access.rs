//! Desktop-only agent access controls. The web view never obtains the
//! administration credential used by Endpoint::action("agents", ...).
use super::*;

const PAGE: usize = 60;

#[derive(Default)]
pub(super) struct Panel {
    editing: bool,
    creating: bool,
    all: bool,
    checked: HashSet<String>,
    confirm: Option<&'static str>,
    _filter: Option<Subscription>,
    scroll: ScrollHandle,
    start: usize,
}

impl View {
    fn access_update(&mut self, args: Value, cx: &mut Context<Self>) -> Result<()> {
        let config = self.endpoint.action("agents", &args)?;
        self.desktop = config;
        self.fields.clear();
        self.access = Panel::default();
        self.chooser = false;
        self.copied_config = false;
        self.dialog_scroll.set_offset(Point::default());
        self.refresh_config(cx);
        Ok(())
    }
    pub(super) fn open_access(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let id = str_at(&self.desktop, "selected");
        self.access_update(json!({"op":"list","id":id}), cx)?;
        self.dialog = Dialog::Mcp;
        if !self.access_config_ready() {
            self.edit_access(true, cx);
        }
        Ok(())
    }
    pub(super) fn access_config_ready(&self) -> bool {
        self.desktop["selected"].is_string() && self.desktop["mcp_config"].is_object()
    }
    pub(super) fn access_panel_open(&self) -> bool {
        self.dialog == Dialog::Mcp && self.access.editing
    }
    fn access_client(&self) -> &Value {
        items(&self.desktop["clients"])
            .iter()
            .find(|c| c["id"] == self.desktop["selected"])
            .unwrap_or(&Value::Null)
    }
    fn edit_access(&mut self, creating: bool, cx: &mut Context<Self>) {
        let selected = if creating {
            &Value::Null
        } else {
            self.access_client()
        };
        let checked: HashSet<String> = items(&selected["active_ids"])
            .iter()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect();
        let name = str_at(selected, "name").to_string();
        let all = selected["all"] == true;
        if selected["granted_count"].as_u64().unwrap_or(0) > checked.len() as u64 {
            self.note = "部分主机已删除或变更，原授权已失效。请重新勾选。".into();
        }
        let filter =
            cx.new(|cx| TextInput::new("search", String::new(), "搜索名称、地址或账号", cx));
        let observer = cx.observe(&filter, |v, _, cx| {
            v.access.start = 0;
            v.access.scroll.set_offset(Point::default());
            cx.notify();
        });
        self.access = Panel {
            editing: true,
            creating,
            all,
            checked,
            _filter: Some(observer),
            ..Default::default()
        };
        self.fields = vec![
            cx.new(|cx| TextInput::new("name", name, "例如 Codex、Claude Code 或 Pi", cx)),
            filter,
        ];
        self.chooser = false;
        self.dialog_scroll.set_offset(Point::default());
    }
    pub(super) fn access_click(
        &mut self,
        key: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(self.dialog == Dialog::Mcp, "请重新打开 MCP 设置");
        self.chooser = false;
        let current = str_at(&self.desktop, "selected").to_owned();
        let revision = self.desktop["revision"].clone();
        match key {
            "agent-edit" | "agent-add" => {
                self.edit_access(key == "agent-add", cx);
                w.focus(&self.fields[0].focus_handle(cx));
            }
            "agent-all" => {
                self.access.confirm = None;
                self.access.all = !self.access.all;
            }
            "agent-prev" | "agent-next" => {
                self.access.start = if key == "agent-next" {
                    self.access.start + PAGE
                } else {
                    self.access.start.saturating_sub(PAGE)
                };
                self.access.scroll.set_offset(Point::default());
            }
            "agent-save" => {
                let profile_list = items(&self.desktop["profiles"]);
                let grants: Vec<&Value> = profile_list
                    .iter()
                    .filter(|p| !self.access.all && self.access.checked.contains(str_at(p, "id")))
                    .collect();
                let name = self.fields[0].read(cx).content.to_string();
                let id = if self.access.creating { "" } else { &current };
                let args = json!({"op":"save", "revision":revision, "id":id,"name":name,
                    "all":self.access.all,"targets":grants});
                self.access_update(args, cx)?;
                self.note = "已保存。复制下方配置并在对应客户端重新加载。".into();
                w.focus(&self.modal_dismiss);
            }
            "agent-rotate" | "agent-revoke" => {
                let op = if key == "agent-rotate" {
                    "rotate"
                } else {
                    "revoke"
                };
                if self.access.confirm != Some(op) {
                    self.access.confirm = Some(op);
                    return Ok(());
                }
                self.access_update(json!({"op":op, "revision":revision,"id":current}), cx)?;
                self.note = if op == "rotate" {
                    "旧令牌已失效，请复制下方新配置。"
                } else {
                    "已撤销，旧令牌不能再调用 MCP。已启动的命令不会中断。"
                }
                .into();
                if !self.access_config_ready() {
                    self.edit_access(true, cx);
                }
                w.focus(&self.modal_dismiss);
            }
            "agent-back" => {
                self.access_update(json!({"op":"list","id":current}), cx)?;
                w.focus(&self.modal_dismiss);
            }
            "agent-stay" => self.access.confirm = None,
            _ if key.starts_with("agent-select-") => {
                self.access_update(json!({"op":"list","id":&key["agent-select-".len()..]}), cx)?;
            }
            _ if key.starts_with("agent-target-") => {
                let id = &key["agent-target-".len()..];
                if !self.access.checked.remove(id) {
                    self.access.checked.insert(id.to_owned());
                }
                self.access.confirm = None;
            }
            _ => anyhow::bail!("未知的 Agent 操作"),
        }
        Ok(())
    }

    pub(super) fn access_bar(&self, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let mut rows = div()
            .id("agent-list")
            .flex_none()
            .max_h(px(115.))
            .overflow_y_scroll();
        for a in items(&self.desktop["clients"]) {
            let active = self.desktop["selected"] == a["id"];
            let desc = if a["all"] == true {
                "全部主机".into()
            } else {
                let enabled = items(&a["active_ids"]).len();
                if a["granted_count"] != enabled {
                    format!("{enabled} 台 · 有失效授权")
                } else {
                    format!("已授权 {enabled} 台")
                }
            };
            rows = rows.child(
                self.modal_btn(
                    format!("agent-select-{}", str_at(a, "id")),
                    "",
                    "bare",
                    true,
                    cx,
                )
                .h(px(32.))
                .w_full()
                .justify_start()
                .gap(px(8.))
                .mt(px(2.))
                .when(active, |row| row.bg(rgb(t.color("hover"))))
                .child(self.label(
                    if active { "●" } else { "○" },
                    if active { "green" } else { "muted" },
                    12.,
                ))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(px(13.))
                        .child(str_at(a, "name").to_owned()),
                )
                .child(self.label(desc, "secondary", 11.)),
            );
        }
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(6.))
            .mt(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(self.label("选择 Agent", "secondary", 12.).flex_1())
                    .child(self.modal_btn(
                        "agent-edit",
                        "管理授权",
                        "",
                        self.access_config_ready(),
                        cx,
                    ))
                    .child(self.modal_btn("agent-add", "＋ 新建", "primary", true, cx)),
            )
            .child(rows)
            .when(!self.note.is_empty(), |d| {
                d.child(self.label(self.note.clone(), "secondary", 12.))
            })
    }

    pub(super) fn access_panel(&self, w: &Window, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let editor = &self.access;
        let new = editor.creating;
        let mut card = div().flex_none().flex().flex_col().gap(px(11.)).mt(px(12.));
        if let Some(op) = editor.confirm {
            let revoke = op == "revoke";
            let action = if revoke {
                "撤销令牌"
            } else {
                "重置令牌"
            };
            return card
                .child(self.label(
                    format!(
                        "确定为「{}」{action}？",
                        str_at(self.access_client(), "name")
                    ),
                    "text",
                    15.,
                ))
                .child(
                    self.label(
                        if revoke {
                            "该 Agent 的令牌将立即失效。正在执行的远端命令不会中断。"
                        } else {
                            "旧令牌将立即失效，请复制新配置并更新客户端。"
                        },
                        "secondary",
                        13.,
                    )
                    .line_height(px(21.)),
                )
                .when(!self.note.is_empty(), |d| {
                    d.child(self.label(self.note.clone(), "danger", 12.))
                })
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(self.modal_btn("agent-stay", "返回", "", true, cx).flex_1())
                        .child(
                            self.modal_btn(
                                if revoke {
                                    "agent-revoke"
                                } else {
                                    "agent-rotate"
                                },
                                action,
                                "danger",
                                true,
                                cx,
                            )
                            .flex_1(),
                        ),
                );
        }
        card = card
            .child(self.field_ui(0, if new { "新建 Agent" } else { "Agent 名称" }, w, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(self.label(
                        if editor.all {
                            "当前及今后所有主机".to_owned()
                        } else {
                            format!("已选 {} 台主机", editor.checked.len())
                        },
                        "secondary",
                        12.,
                    ))
                    .child(self.modal_checkbox("agent-all", "允许全部主机", editor.all, true, cx)),
            );
        if !editor.all {
            let query = self.fields[1].read(cx).content.trim().to_lowercase();
            let mut list = div()
                .id("agent-targets")
                .track_scroll(&editor.scroll)
                .max_h(px(182.))
                .overflow_y_scroll()
                .flex_none()
                .border_1()
                .border_color(rgb(t.color("border")))
                .rounded(px(6.))
                .p(px(4.));
            let mut count = 0;
            for p in items(&self.desktop["profiles"]) {
                let host = str_at(p, "host");
                let endpoint = if host.contains(':') {
                    format!("[{host}]")
                } else {
                    host.to_owned()
                };
                let label = format!("{}@{}:{}", str_at(p, "user"), endpoint, p["port"]);
                let name = str_at(p, "name");
                if !query.is_empty()
                    && !label.to_lowercase().contains(&query)
                    && !name.to_lowercase().contains(&query)
                {
                    continue;
                }
                count += 1;
                if count <= editor.start || count > editor.start + PAGE {
                    continue;
                }
                let id = str_at(p, "id");
                let checked = editor.checked.contains(id);
                let row = self
                    .modal_btn(format!("agent-target-{id}"), "", "bare", true, cx)
                    .justify_start()
                    .w_full()
                    .gap(px(8.))
                    .h(px(39.))
                    .when(checked, |r| r.bg(rgb(t.color("hover"))))
                    .child(self.label(
                        if checked { "✓" } else { "□" },
                        if checked { "green" } else { "muted" },
                        14.,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(self.label(name.to_owned(), "text", 12.).truncate())
                            .child(
                                self.label(label, "muted", 11.)
                                    .font_family(mono())
                                    .truncate(),
                            ),
                    );
                list = list.child(row);
            }
            if count == 0 {
                list = list.child(self.label("没有匹配的已保存主机", "muted", 12.).p(px(10.)));
            }
            card = card.child(self.field_ui(1, "授权范围", w, cx)).child(list);
            if count > PAGE {
                card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            self.label(
                                format!(
                                    "{}–{} / {count}",
                                    editor.start + 1,
                                    count.min(editor.start + PAGE)
                                ),
                                "secondary",
                                12.,
                            )
                            .flex_1(),
                        )
                        .child(self.modal_btn("agent-prev", "上一页", "", editor.start > 0, cx))
                        .child(self.modal_btn(
                            "agent-next",
                            "下一页",
                            "",
                            editor.start + PAGE < count,
                            cx,
                        )),
                );
            }
        }
        let hint = if editor.all {
            "包括临时连接和以后新增的主机。仅向可信客户端开放全部主机。"
        } else if editor.checked.is_empty() {
            "未选中主机。此令牌暂时不能访问任何 SSH 会话。"
        } else {
            "只允许所选配置。连接地址、端口或账号变化后要重新授权。"
        };
        card = card
            .child(self.label(hint, "muted", 12.).line_height(px(18.)))
            .when(!self.note.is_empty(), |d| {
                d.child(self.label(self.note.clone(), "danger", 12.))
            })
            .child(
                div()
                    .flex()
                    .gap(px(7.))
                    .child(
                        self.modal_btn(
                            if self.access_config_ready() {
                                "agent-back"
                            } else {
                                "dismiss"
                            },
                            "取消",
                            "",
                            true,
                            cx,
                        )
                        .h(px(36.))
                        .flex_1(),
                    )
                    .child(
                        self.modal_btn(
                            "agent-save",
                            if new { "创建令牌" } else { "保存授权" },
                            "primary",
                            true,
                            cx,
                        )
                        .h(px(36.))
                        .flex_1(),
                    ),
            );
        if !new {
            card = card.child(
                div()
                    .flex()
                    .gap(px(6.))
                    .justify_end()
                    .child(self.modal_btn("agent-rotate", "重置令牌", "bare", true, cx))
                    .child(self.modal_btn("agent-revoke", "撤销令牌", "danger", true, cx)),
            );
        }
        card
    }
}
