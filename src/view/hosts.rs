//! Native host directory. Rows reference a saved profile, never a live terminal.
use super::*;
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::Path,
};

#[derive(Clone, Copy, Default, PartialEq)]
enum Filter {
    #[default]
    All,
    Favorite,
    Recent,
}

pub(super) struct Panel {
    pub(super) search: Entity<TextInput>,
    pub(super) favorite: bool,
    filter: Filter,
    collapsed: HashSet<String>,
    testing: bool,
    transfer: bool,
    scroll: UniformListScrollHandle,
}

impl Panel {
    pub(super) fn new(cx: &mut Context<View>) -> Self {
        let search =
            cx.new(|cx| TextInput::new("search", String::new(), "搜索名称、地址、账号或备注", cx));
        cx.observe(&search, |v, _, cx| {
            v.hosts.scroll.scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
        })
        .detach();
        Self {
            search,
            favorite: false,
            filter: Filter::All,
            collapsed: HashSet::new(),
            testing: false,
            transfer: false,
            scroll: UniformListScrollHandle::new(),
        }
    }
}

#[derive(Default)]
struct Group<'a> {
    children: BTreeMap<&'a str, Group<'a>>,
    entries: Vec<usize>,
    count: usize,
}
enum Row {
    Branch(String, usize),
    Host(usize, usize),
}

fn route(user: &str, host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("{user}@[{host}]:{port}")
    } else {
        format!("{user}@{host}:{port}")
    }
}

impl Group<'_> {
    fn flatten(self, path: &str, depth: usize, collapsed: &HashSet<String>, out: &mut Vec<Row>) {
        for (name, child) in self.children {
            let full = if path.is_empty() {
                name.to_owned()
            } else {
                format!("{path}/{name}")
            };
            out.push(Row::Branch(full.clone(), child.count));
            if !collapsed.contains(&full) {
                child.flatten(&full, depth + 1, collapsed, out);
            }
        }
        out.extend(self.entries.into_iter().map(|i| Row::Host(i, depth)));
    }
}

fn directory_rows(
    profiles: &[Value],
    filter: Filter,
    text: &str,
    collapsed: &HashSet<String>,
) -> Vec<Row> {
    let query = text.trim().to_lowercase();
    let mut indices: Vec<_> = profiles
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let visible = match filter {
                Filter::All => true,
                Filter::Favorite => p["favorite"] == true,
                Filter::Recent => p["last_used"].as_u64().unwrap_or(0) > 0,
            };
            let matches = visible
                && (query.is_empty()
                    || ["name", "host", "user", "notes", "group"]
                        .iter()
                        .any(|k| str_at(p, k).to_lowercase().contains(&query))
                    || p["port"].to_string().contains(&query));
            matches.then_some(i)
        })
        .collect();
    if filter == Filter::Recent {
        indices.sort_by_key(|&i| std::cmp::Reverse(profiles[i]["last_used"].as_u64()));
    } else {
        indices.sort_by_cached_key(|&i| str_at(&profiles[i], "name").to_lowercase());
    }
    if filter != Filter::All || !query.is_empty() {
        return indices.into_iter().map(|i| Row::Host(i, 0)).collect();
    }
    let mut root = Group::default();
    for i in indices {
        let mut group = &mut root;
        for name in str_at(&profiles[i], "group")
            .split('/')
            .filter(|s| !s.is_empty())
            .take(12)
        {
            group = group.children.entry(name).or_default();
            group.count += 1;
        }
        group.entries.push(i);
    }
    let mut out = Vec::new();
    root.flatten("", 0, collapsed, &mut out);
    out
}

impl View {
    pub(super) fn refresh_hosts(&mut self) -> Result<()> {
        self.profiles = items(&store::list(&self.dir)?["profiles"]).to_vec();
        Ok(())
    }

    pub(super) fn host_fields(&self, w: &Window, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .flex_none()
            .items_end()
            .gap(px(10.))
            .mt(px(12.))
            .child(self.field_ui(6, "分组（用 / 分层）", w, cx).flex_1())
            .child(self.field_ui(7, "备注", w, cx).flex_1())
            .child(
                self.modal_btn(
                    "host-pin",
                    if self.hosts.favorite {
                        "★ 已收藏"
                    } else {
                        "☆ 收藏"
                    },
                    "",
                    !self.busy,
                    cx,
                )
                .h(px(37.))
                .text_size(px(12.))
                .when(self.hosts.favorite, |b| {
                    b.text_color(rgb(self.theme.color("amber")))
                }),
            )
    }
    pub(super) fn host_test_button(&self, cx: &Context<Self>) -> Stateful<Div> {
        self.modal_btn(
            "host-test",
            if self.hosts.testing {
                "测试中…"
            } else {
                "测试连接"
            },
            "",
            !self.busy && !self.hosts.testing,
            cx,
        )
        .text_size(px(14.))
        .h(px(if cfg!(windows) { 39.33 } else { 42.1 }))
        .flex_1()
    }

    fn host_probe(&mut self, cx: &mut Context<Self>) -> Result<()> {
        ensure!(
            self.dialog == Dialog::Profiles && !self.busy && !self.hosts.testing,
            "请稍候"
        );
        let form = self.fields[0].clone();
        let mut args = json!({});
        for (key, field) in ["name", "host", "port", "user", "password", "key_path"]
            .iter()
            .zip(&self.fields)
        {
            args[*key] = json!(field.read(cx).content.to_string());
        }
        let target = store::parse(&args)?;
        let caption = route(&target.user, &target.host, target.port);
        let fields = [1, 2, 3, 5].map(|i| self.fields[i].read(cx).content.clone());
        if self.matches_profile_target(cx) {
            args["profile_id"] = self.profile["id"].clone();
        }
        let client = self.endpoint.clone();
        self.hosts.testing = true;
        const TESTING: &str = "正在测试网络、SSH 握手和认证…";
        self.note = TESTING.into();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.action("profile-test", &args) })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.hosts.testing = false;
                if v.dialog == Dialog::Profiles
                    && v.fields.first() == Some(&form)
                    && v.note == TESTING
                {
                    let message = match result {
                        Ok(r) => str_at(&r, "message").to_owned(),
                        Err(e) => e.to_string(),
                    };
                    if [1, 2, 3, 5].map(|i| v.fields[i].read(cx).content.clone()) == fields {
                        v.note = format!("{caption} · {message}");
                    } else {
                        v.note.clear();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    fn host_transfer(&mut self, format: Option<&'static str>, cx: &mut Context<Self>) {
        if self.hosts.transfer {
            return;
        }
        self.hosts.transfer = true;
        let dir = self.dir.clone();
        let open = format.is_none().then(|| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("导入主机列表（JSON / CSV）".into()),
            })
        });
        let save = format.map(|f| {
            cx.prompt_for_new_path(
                &dirs::download_dir().unwrap_or_default(),
                Some(&format!("BastionTerm-hosts.{f}")),
            )
        });
        cx.spawn(async move |this, cx| {
            let result: Result<Option<String>> = async {
                let selection = if let Some(picker) = open {
                    picker.await??.and_then(|v| v.into_iter().next())
                } else {
                    save.unwrap().await??
                };
                let Some(path) = selection else {
                    return Ok(None);
                };
                cx.background_executor()
                    .spawn(async move { transfer(&dir, &path, format) })
                    .await
                    .map(Some)
            }
            .await;
            let _ = this.update(cx, |v, cx| {
                v.hosts.transfer = false;
                match result {
                    Ok(Some(message)) => {
                        v.note = message;
                        if format.is_none()
                            && v.dialog == Dialog::None
                            && let Err(e) = v.refresh_hosts()
                        {
                            v.note = e.to_string();
                        }
                    }
                    Ok(None) => {}
                    Err(e) => v.note = e.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn host_click(
        &mut self,
        id: &str,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let (op, key) = id.split_once('/').unwrap_or((id, ""));
        match op {
            "host-pin" => self.hosts.favorite = !self.hosts.favorite,
            "host-test" => self.host_probe(cx)?,
            "host-all" | "host-favorites" | "host-recent" => {
                self.refresh_hosts()?;
                self.hosts.filter = match op {
                    "host-recent" => Filter::Recent,
                    "host-favorites" => Filter::Favorite,
                    _ => Filter::All,
                };
                self.hosts.scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
            "host-new" => {
                self.refresh_hosts()?;
                self.fill(Value::Null, Value::Null, cx);
                self.dialog = Dialog::Profiles;
            }
            "host-folder" => {
                if !self.hosts.collapsed.remove(key) {
                    self.hosts.collapsed.insert(key.to_owned());
                }
            }
            "host-import" => self.host_transfer(None, cx),
            "host-json" => self.host_transfer(Some("json"), cx),
            "host-csv" => self.host_transfer(Some("csv"), cx),
            "host-star" | "host-edit" | "host-connect" => {
                let p = self
                    .profiles
                    .iter()
                    .find(|p| p["id"] == key)
                    .cloned()
                    .context("请刷新主机列表")?;
                if op == "host-star" {
                    store::favorite(&self.dir, &json!({"id":key,"favorite":p["favorite"]!=true}))?;
                    self.refresh_hosts()?;
                } else if op == "host-edit"
                    || (p["has_password"] != true && str_at(&p, "key_path").is_empty())
                {
                    self.fill(p.clone(), p, cx);
                    self.dialog = Dialog::Profiles;
                    if op == "host-connect" {
                        self.note = "请填写登录凭据后连接".into();
                    }
                } else {
                    ensure!(!self.busy, "正在连接");
                    self.busy = true;
                    self.queue("connect", json!({"profile_id":key}));
                }
            }
            _ => anyhow::bail!("未知主机操作"),
        }
        Ok(())
    }

    fn host_row(&self, row: &Row, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let item = div().flex().h(px(42.)).items_center().w_full().min_w_0();
        match row {
            Row::Branch(path, count) => {
                let name = path.rsplit('/').next().unwrap_or(path);
                let glyph = if self.hosts.collapsed.contains(path) {
                    "▸"
                } else {
                    "▾"
                };
                let depth = path.matches('/').count().min(6);
                item.pl(px(depth as f32 * 9.)).child(
                    self.btn(format!("host-folder/{path}"), "", "bare", true, cx)
                        .w_full()
                        .justify_between()
                        .px(px(5.))
                        .tooltip(hover_tip(path.clone(), t))
                        .child(
                            self.label(format!("{glyph}  {name}"), "secondary", 12.)
                                .min_w_0()
                                .truncate(),
                        )
                        .child(self.label(count.to_string(), "muted", 11.)),
                )
            }
            Row::Host(index, depth) => {
                let Some(p) = self.profiles.get(*index) else {
                    return item;
                };
                let id = str_at(p, "id");
                let star = p["favorite"] == true;
                let title = str_at(p, "name").to_owned();
                let route = route(
                    str_at(p, "user"),
                    str_at(p, "host"),
                    p["port"].as_u64().unwrap_or(22) as u16,
                );
                let tip = [
                    title.as_str(),
                    route.as_str(),
                    str_at(p, "group"),
                    str_at(p, "notes"),
                ]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
                item.pl(px((*depth).min(6) as f32 * 9.))
                    .child(
                        self.btn(
                            format!("host-star/{id}"),
                            if star { "★" } else { "☆" },
                            "bare",
                            true,
                            cx,
                        )
                        .text_size(px(15.))
                        .w(px(21.))
                        .px_0()
                        .text_color(rgb(t.color(if star { "amber" } else { "muted" })))
                        .tooltip(hover_tip(if star { "取消收藏" } else { "收藏" }, t)),
                    )
                    .child(
                        self.btn(format!("host-connect/{id}"), "", "bare", !self.busy, cx)
                            .h(px(40.))
                            .flex_1()
                            .min_w_0()
                            .px(px(5.))
                            .justify_start()
                            .tooltip(hover_tip(tip, t))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        self.label(title, "text", 12.)
                                            .line_height(px(17.))
                                            .truncate(),
                                    )
                                    .child(
                                        self.label(route, "muted", 10.)
                                            .line_height(px(15.))
                                            .truncate(),
                                    ),
                            ),
                    )
                    .child(
                        self.btn(format!("host-edit/{id}"), "编辑", "bare", !self.busy, cx)
                            .px(px(4.))
                            .text_color(rgb(t.color("secondary"))),
                    )
            }
        }
    }

    pub(super) fn hosts_pane(&self, width: f32, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let rows = directory_rows(
            &self.profiles,
            self.hosts.filter,
            &self.hosts.search.read(cx).content,
            &self.hosts.collapsed,
        );
        let mut tabs = div().flex().flex_none().gap(px(3.));
        for (id, label, filter) in [
            ("host-all", "全部", Filter::All),
            ("host-favorites", "收藏", Filter::Favorite),
            ("host-recent", "最近连接", Filter::Recent),
        ] {
            tabs = tabs.child(
                self.btn(id, label, "bare", true, cx)
                    .flex_1()
                    .px(px(4.))
                    .when(self.hosts.filter == filter, |b| {
                        b.bg(rgb(t.color("hover")))
                            .text_color(rgb(t.color("green")))
                    }),
            );
        }
        let list = if rows.is_empty() {
            self.label(
                if self.profiles.is_empty() {
                    "添加或导入第一台主机"
                } else {
                    "暂无匹配主机"
                },
                "muted",
                12.,
            )
            .flex_1()
            .mt(px(10.))
            .into_any_element()
        } else {
            uniform_list(
                "host-rows",
                rows.len(),
                cx.processor(move |v, range: Range<usize>, _, cx| {
                    range
                        .map(|index| v.host_row(&rows[index], cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.hosts.scroll.clone())
            .flex_1()
            .min_h_0()
            .into_any_element()
        };
        let transfer = !self.hosts.transfer;
        let can_export = transfer && !self.profiles.is_empty();
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(7.))
            .h_full()
            .w(px(width))
            .px(px(9.))
            .pb(px(9.))
            .bg(rgb(t.color("panel")))
            .border_r_1()
            .border_color(rgb(t.color("border")))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .h(px(35.))
                    .child(self.label(format!("主机 · {}", self.profiles.len()), "text", 13.))
                    .child(
                        self.btn("host-new", "＋ 新建", "bare", !self.busy, cx)
                            .text_color(rgb(t.color("green"))),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(rgb(t.color("border-strong")))
                    .bg(rgb(t.color("input-bg")))
                    .child(self.hosts.search.clone()),
            )
            .child(tabs)
            .child(list)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .gap(px(4.))
                    .child(
                        self.btn("host-import", "导入", "", transfer, cx)
                            .px(px(4.))
                            .flex_1(),
                    )
                    .child(
                        self.btn("host-json", "导出 JSON", "", can_export, cx)
                            .px(px(4.))
                            .flex_1(),
                    )
                    .child(
                        self.btn("host-csv", "导出 CSV", "", can_export, cx)
                            .px(px(4.))
                            .flex_1(),
                    ),
            )
            .child(
                self.label("仅导入新增主机，不传递凭据或私钥路径。", "muted", 10.)
                    .flex_none(),
            )
    }
}

fn transfer(dir: &Path, path: &Path, format: Option<&str>) -> Result<String> {
    if let Some(format) = format {
        let parent = path.parent().context("保存位置无效")?;
        ensure!(
            parent.canonicalize()? != dir.canonicalize()?,
            "请保存到应用数据目录以外的位置"
        );
        let result = store::export_profiles(dir, &json!({"format":format}))?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(str_at(&result, "content").as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(format!("已导出 {} 台主机", result["count"]))
    } else {
        let format = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        ensure!(
            matches!(format.as_str(), "json" | "csv"),
            "请选择 JSON 或 CSV 文件"
        );
        let mut text = String::new();
        let input = std::fs::File::open(path)?;
        ensure!(input.metadata()?.is_file(), "请选择普通文件");
        input
            .take(3 * 1024 * 1024 + 1)
            .read_to_string(&mut text)
            .context("请使用 UTF-8 编码")?;
        let result = store::import_profiles(dir, &json!({"format":format,"content":text}))?;
        Ok(format!(
            "已导入 {} 台，跳过 {} 条重复记录",
            result["imported"], result["skipped"]
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{Filter, Row, directory_rows, transfer};
    use anyhow::Result;
    use bastion_bridge_gpui::store;
    use serde_json::json;
    use std::collections::HashSet;

    #[test]
    fn collapsed_groups_do_not_hide_search_or_favorites() {
        let profiles = vec![
            json!({"name":"QA","host":"127.0.0.1","port":2217,"user":"Fixture","group":"研发/华东","notes":"负责人","favorite":true,"last_used":23}),
            json!({"name":"Demo","host":"::1","group":"研发/华南","last_used":32}),
            json!({"name":"Idle","host":"localhost"}),
        ];
        let collapsed = HashSet::from(["研发".to_string()]);
        assert!(
            matches!(directory_rows(&profiles, Filter::All, "", &collapsed).as_slice(),
            [Row::Branch(path,2),Row::Host(2,0)] if path=="研发")
        );
        for q in ["qa", "127.0", "2217", "fixture", "华东", "负责人"] {
            assert!(
                matches!(
                    directory_rows(&profiles, Filter::All, q, &collapsed).as_slice(),
                    [Row::Host(0, 0)]
                ),
                "{q}"
            );
        }
        assert!(matches!(
            directory_rows(&profiles, Filter::Favorite, "", &collapsed).as_slice(),
            [Row::Host(0, 0)]
        ));
        assert!(matches!(
            directory_rows(&profiles, Filter::Recent, "", &collapsed).as_slice(),
            [Row::Host(1, 0), Row::Host(0, 0)]
        ));
    }

    #[test]
    fn export_does_not_replace_live_configuration() -> Result<()> {
        let local = tempfile::tempdir()?;
        let tmp = tempfile::tempdir()?;
        let config = local.path().join("profiles.json");
        store::upsert(
            local.path(),
            &json!({"name":"本地", "host":"localhost", "user":"test"}),
        )?;
        let original = std::fs::read(&config)?;
        assert!(transfer(local.path(), &config, Some("json")).is_err());
        assert_eq!(std::fs::read(&config)?, original);
        let path = tmp.path().join("hosts.CSV");
        transfer(local.path(), &path, Some("csv"))?;
        assert!(transfer(local.path(), &path, None)?.contains("跳过 1"));
        Ok(())
    }
}
