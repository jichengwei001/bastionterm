use super::queue::{Task, bytes, safe_basename};
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
mod icons;
mod interaction;
mod navigation;
mod preview;
mod remote;
use interaction::{Intent, Locate};
use navigation::{Preferences, Trail};
mod tree;
use tree::{Tree, merge_page, parent, selectable};

#[derive(Default, Serialize, Deserialize)]
struct Places {
    #[serde(default)]
    prefs: Preferences,
    #[serde(default)]
    bookmarks: BTreeSet<String>,
    #[serde(default)]
    backups: BTreeMap<String, String>,
}
#[derive(Default)]
struct Browse {
    trail: Trail,
    recent: bool,
    restore_path: Option<String>,
    tree: Tree,
    // Bound to the displayed SSH connection. Discarded by files_reset on a tab
    // switch, reconnection or disconnect, never carried into the parked tree.
    pending: std::collections::VecDeque<Intent>,
    editing: bool,
    searching: bool,
    refresh: bool,
    listing: Value,
    followed: String,
    query: String,
    chosen: BTreeSet<usize>,
    anchor: Option<usize>,
    last_click: Option<(usize, Instant)>,
    note: String,
    places: Places,
    loaded: bool,
    bookmarks: bool,
    scroll: UniformListScrollHandle,
}

#[derive(Default)]
struct Modal {
    remote: remote::Remote,
    conflict: Option<Result<String, String>>,
    mode: &'static str,
    path: String,
    origin: Value,
    original: String,
    hash: String,
    crlf: bool,
    discard: bool,
    preview: bool,
    restore: bool,
    quick: Option<preview::Preview>,
}

// Never park input, queued gestures or in-flight work with another tab.
struct Parked {
    tree: Tree,
    trail: Trail,
    followed: String,
}

pub(super) struct Panel {
    pub open: bool,
    pub busy: bool,
    pub tasks: bool,
    tree_mode: bool,
    parked: BTreeMap<String, Parked>,
    drag: interaction::DragTarget,
    focus: FocusHandle,
    address: Entity<TextInput>,
    filter: Entity<TextInput>,
    browser: Browse,
    modal: Modal,
}
fn child(directory: &str, name: &str) -> String {
    format!("{}/{}", directory.trim_end_matches('/'), name)
}
fn crumbs(path: &str) -> Vec<(String, String)> {
    let mut rows = vec![("/".into(), "/".into())];
    let mut prefix = String::new();
    for part in path.split('/').filter(|s| !s.is_empty()) {
        prefix = child(&prefix, part);
        rows.push((part.to_owned(), prefix.clone()));
    }
    rows
}
impl Panel {
    pub(super) fn new(cx: &mut Context<View>) -> Self {
        let filter =
            cx.new(|cx| TextInput::new("search", String::new(), "筛选名称，回车递归搜索", cx));
        cx.observe(&filter, |v, _, cx| {
            if v.files.tree_visible() {
                return;
            }
            v.files
                .browser
                .scroll
                .scroll_to_item(0, ScrollStrategy::Top);
            let selected = v.files.visible(cx).into_iter().collect::<HashSet<_>>();
            v.files.browser.chosen.retain(|i| selected.contains(i));
            cx.notify();
        })
        .detach();
        let address =
            cx.new(|cx| TextInput::new("search", String::new(), "输入目录，回车跳转", cx));
        cx.observe(&address, |_, _, cx| cx.notify()).detach();
        Self {
            open: false,
            busy: false,
            tasks: false,
            tree_mode: true,
            parked: Default::default(),
            drag: Default::default(),
            focus: cx.focus_handle(),
            filter,
            address,
            browser: Default::default(),
            modal: Default::default(),
        }
    }
    pub(super) fn path(&self) -> &str {
        str_at(&self.browser.listing, "path")
    }
    fn tree_visible(&self) -> bool {
        self.tree_mode && !self.browser.searching && self.browser.query.is_empty()
    }
    fn entry_path(&self, e: &Value) -> String {
        e["absolute"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| child(self.path(), str_at(e, "name")))
    }
    fn entries(&self) -> &[Value] {
        if self.tree_visible() {
            return &self.browser.tree.rows;
        }
        items(&self.browser.listing["entries"])
    }
    fn paths(&self) -> Vec<String> {
        self.browser
            .chosen
            .iter()
            .filter_map(|i| self.entries().get(*i))
            .filter(|e| selectable(e))
            .map(|e| self.entry_path(e))
            .collect()
    }
    fn visible(&self, cx: &App) -> Vec<usize> {
        if self.tree_visible() {
            return (0..self.entries().len()).collect();
        }
        let needle = self.filter.read(cx).content.trim().to_lowercase();
        let full = self.browser.query.to_lowercase() == needle;
        self.entries()
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                ((self.browser.places.prefs.visible(str_at(e, "name"))
                    || self
                        .browser
                        .tree
                        .reveal_hidden
                        .as_ref()
                        .is_some_and(|p| *p == self.entry_path(e)))
                    && (full
                        || needle.is_empty()
                        || str_at(e, "name").to_lowercase().contains(&needle)))
                .then_some(i)
            })
            .collect()
    }
}

fn open_folder_icon(theme: Theme) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let scale = 19. / 24.;
            let at =
                |x: f32, y: f32| point(bounds.left() + px(x * scale), bounds.top() + px(y * scale));
            let mut path = PathBuilder::stroke(px(1.7 * scale));
            path.move_to(at(2.5, 18.4));
            path.line_to(at(2.5, 7.));
            path.curve_to(at(4.3, 5.), at(2.5, 5.));
            path.line_to(at(9., 5.));
            path.line_to(at(11.3, 7.4));
            path.line_to(at(17.7, 7.4));
            path.curve_to(at(19.3, 9.2), at(19.3, 7.4));
            path.line_to(at(19.3, 10.6));
            path.move_to(at(2.8, 18.5));
            path.line_to(at(5.7, 11.65));
            path.curve_to(at(7.6, 10.6), at(6.15, 10.6));
            path.line_to(at(21., 10.6));
            path.curve_to(at(21.9, 12.1), at(22.6, 10.6));
            path.line_to(at(19., 18.8));
            path.curve_to(at(17.1, 20.), at(18.6, 20.));
            path.line_to(at(4.1, 20.));
            path.curve_to(at(2.8, 18.5), at(2.2, 20.));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(theme.color("secondary")));
            }
        },
    )
    .size(px(19.))
    .flex_none()
}

impl View {
    pub(super) fn extra_focused(&self, w: &Window, cx: &App) -> Option<&Entity<TextInput>> {
        [&self.hosts.search, &self.files.address, &self.files.filter]
            .into_iter()
            .find(|f| f.focus_handle(cx).is_focused(w))
    }
    pub(super) fn split_grip(&self, left: bool, cx: &Context<Self>) -> Div {
        let t = self.theme;
        div()
            .flex_none()
            .w(px(4.))
            .h_full()
            .cursor(CursorStyle::ResizeLeftRight)
            .bg(rgb(t.color("panel")))
            .hover(move |s| s.bg(rgb(t.color("green"))))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _, _, cx| {
                    v.resizing = Some(left);
                    cx.stop_propagation();
                }),
            )
    }
    pub(super) fn left_pane(&self, width: f32, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let button = |id, label, active: bool| {
            self.btn(id, label, "bare", true, cx)
                .size(px(30.))
                .px_0()
                .text_size(px(18.))
                .when(active, |b| {
                    b.bg(rgb(t.color("hover")))
                        .text_color(rgb(t.color("green")))
                })
        };
        let rail = div()
            .w(px(36.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(4.))
            .gap(px(4.))
            .bg(rgb(t.color("panel")))
            .border_r_1()
            .border_color(rgb(t.color("border")))
            .child(button("hosts", "▤", self.hosts_open))
            .child(button("files", "", self.files.open).child(open_folder_icon(t)));
        let mut pane = div().flex().h_full().w(px(width)).flex_none().child(rail);
        if self.hosts_open || self.files.open {
            pane = pane
                .child(if self.hosts_open {
                    self.hosts_pane(width - 40., cx)
                } else {
                    self.files_pane(width - 40., cx)
                })
                .child(self.split_grip(true, cx));
        }
        pane
    }
    fn places_path(&self) -> PathBuf {
        use sha2::{Digest, Sha256};
        let key = serde_json::to_vec(&(&self.state["profile_id"], &self.state["target"])).unwrap();
        self.dir
            .join(format!("places-{:x}.json", Sha256::digest(key)))
    }
    pub(super) fn park_files(&mut self) {
        if !self.files.busy
            && let Some(id) = self.connection.as_str()
            && self.state["state"] != "disconnected"
        {
            let b = &mut self.files.browser;
            let mut tree = std::mem::take(&mut b.tree);
            tree.rows.clear();
            tree.pending = None;
            tree.reveal_hidden = None;
            let mut trail = std::mem::take(&mut b.trail);
            trail.cancel();
            self.files.parked.insert(
                id.into(),
                Parked {
                    tree,
                    trail,
                    followed: std::mem::take(&mut b.followed),
                },
            );
        }
        self.files_reset();
    }
    pub(super) fn files_reset(&mut self) {
        self.files.drag.invalidate();
        self.files.browser = Browse::default();
        self.files.busy = false;
        self.files.tasks = false;
    }
    pub(super) fn pending_upload(&self) -> bool {
        self.files
            .browser
            .pending
            .iter()
            .any(|i| matches!(i, Intent::Upload { .. }))
    }
    pub(super) fn files_ready(&self) -> bool {
        (self.state["state"] == "ready" || self.state["manual_file_ready"] == true)
            && !self.connection.is_null()
            && !self.busy
            && !self.reconnecting.contains(&self.selected)
            && self.state["waiting_for_password"] != true
            && self.state["file_operation"] != true
            && !self.files.busy
            && !self.transferring()
    }
    pub(super) fn follow_directory(&mut self, cx: &mut Context<Self>) {
        if !cx.has_active_drag() {
            self.files.drag = Default::default();
        }
        self.update_transfers(cx);
        self.files.parked.retain(|id, _| {
            self.sessions
                .iter()
                .any(|s| s["connection_id"] == id.as_str() && s["state"] != "disconnected")
        });
        if !self.files.open || self.connection.is_null() {
            return;
        }
        if !self.files.browser.loaded {
            let mut restore = true;
            if let Some(id) = self.connection.as_str()
                && let Some(parked) = self.files.parked.remove(id)
            {
                restore =
                    parked.followed.is_empty() || parked.followed == str_at(&self.state, "cwd");
                self.files.browser.tree = parked.tree;
                self.files.browser.trail = parked.trail;
            }
            self.files.browser.loaded = true;
            self.files
                .address
                .update(cx, |f, cx| f.load_value(String::new(), true, cx));
            self.files
                .filter
                .update(cx, |f, cx| f.load_value(String::new(), true, cx));
            self.files.tasks = self.transferring();
            if let Ok(bytes) = std::fs::read(self.places_path()) {
                self.files.browser.places = serde_json::from_slice(&bytes).unwrap_or_default();
            }
            let b = &mut self.files.browser;
            self.files.tree_mode = b.places.prefs.tree;
            b.restore_path = b
                .places
                .prefs
                .recent
                .first()
                .filter(|p| restore && p.starts_with('/') && !p.chars().any(char::is_control))
                .cloned();
            for page in b.tree.pages.values_mut() {
                b.places.prefs.sort_page(page);
            }
        }
        let cwd = str_at(&self.state, "cwd");
        if self.dialog == Dialog::None && self.confirm.is_none() && self.files_ready() {
            if let Some(intent) = self.files.browser.pending.pop_front() {
                if let Err(e) = self.run_file_intent(intent, cx) {
                    self.files.browser.note = e.to_string();
                }
                cx.notify();
            } else if !cwd.is_empty() && self.files.browser.followed != cwd {
                let b = &mut self.files.browser;
                b.followed = cwd.into();
                let path = b
                    .restore_path
                    .take()
                    .filter(|p| p != cwd)
                    .unwrap_or_default();
                self.file_list(path, cx);
            } else if self.files.browser.refresh {
                self.files.browser.refresh = false;
                self.file_list(self.files.path().into(), cx);
            } else if self.files.tree_visible()
                && !self.files.browser.editing
                && let Some(path) = self.files.browser.tree.pending.take()
            {
                self.fetch_branch(path, 0, cx);
            }
        }
    }
    fn fetch_branch(&mut self, path: String, offset: u64, cx: &mut Context<Self>) {
        self.file_request("file-list", json!({"path":path,"offset":offset}), true, cx);
    }
    fn accept_listing(
        &mut self,
        mut page: Value,
        query: String,
        append: bool,
        branch: bool,
        cx: &mut Context<Self>,
    ) {
        let path = str_at(&page, "path").to_owned();
        let b = &mut self.files.browser;
        if append {
            page = merge_page(
                page,
                if branch {
                    b.tree.pages.get(&path)
                } else {
                    Some(&b.listing)
                },
            );
        }
        b.places.prefs.sort_page(&mut page);
        if query.is_empty() {
            b.tree.received(page.clone());
        }
        if branch {
            if path == str_at(&b.listing, "path") && b.query.is_empty() {
                b.listing = page;
            }
            let reveal =
                !append && (path == "/" || self.files.path().starts_with(&format!("{path}/")));
            if self.files.tree_visible() {
                self.files.browser.redraw_tree(reveal);
            }
            return;
        }
        let changed = !append && query.is_empty() && b.visit(&path);
        b.recent = false;
        if !append {
            b.tree.reveal_hidden = None;
        }
        b.restore_path = None;
        b.clear_selection();
        b.listing = page;
        b.bookmarks = false;
        b.editing = false;
        b.searching = !query.is_empty();
        b.query = query.clone();
        b.refresh = false;
        self.files
            .address
            .update(cx, |f, cx| f.load_value(path.clone(), true, cx));
        if !append {
            self.files
                .filter
                .update(cx, |f, cx| f.load_value(query, true, cx));
        }
        if self.files.tree_mode && !b.searching {
            b.tree.reveal(&path);
            b.redraw_tree(true);
        } else if !append {
            b.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        if changed && let Err(e) = store::save(&self.places_path(), &self.files.browser.places) {
            self.files.browser.note = format!("无法保存目录偏好 · {e}");
        }
    }
    fn invalidate_changed(&mut self, op: &str, paths: &[String], destination: &str) {
        let mut current = self.files.path().to_owned();
        let b = &mut self.files.browser;
        b.clear_selection();
        for p in paths {
            b.tree.invalidate(parent(p));
            if matches!(op, "file-delete" | "file-move") {
                b.tree.forget(p);
                if current == *p || current.starts_with(&format!("{p}/")) {
                    current = parent(p).into();
                }
            }
        }
        if !destination.is_empty() {
            b.tree.invalidate(parent(destination));
            b.tree.forget(destination);
        }
        if current != str_at(&b.listing, "path") {
            b.listing = json!({"path":current,"entries":[]});
        }
        b.refresh = true;
    }
    pub(super) fn refresh_after_upload(&mut self, paths: &[String], cx: &mut Context<Self>) {
        for path in paths {
            self.files.browser.tree.invalidate(parent(path));
            self.files.browser.tree.drop_children(path);
            self.files.browser.tree.invalidate(path);
        }
        self.file_list(self.files.path().into(), cx);
    }
    pub(super) fn file_list(&mut self, path: String, cx: &mut Context<Self>) {
        self.file_call(
            "file-list",
            json!({"follow":path.is_empty(),"path":path}),
            cx,
        );
    }
    fn file_call(&mut self, op: &'static str, args: Value, cx: &mut Context<Self>) {
        self.file_request(op, args, false, cx);
    }
    fn file_request(
        &mut self,
        op: &'static str,
        args: Value,
        branch: bool,
        cx: &mut Context<Self>,
    ) {
        self.request_with_location(op, args, branch, None, cx);
    }
    fn request_with_location(
        &mut self,
        op: &'static str,
        mut args: Value,
        branch: bool,
        locate: Option<Locate>,
        cx: &mut Context<Self>,
    ) {
        if self.connection.is_null() || self.files.busy || self.transferring() {
            return;
        }
        let generation = self.terminal_generation;
        let conn = self.connection.clone();
        args["session_id"] = json!(self.selected);
        args["connection_id"] = conn.clone();
        let client = self.endpoint.clone();
        self.files.busy = true;
        if !branch {
            self.files.browser.note = if matches!(op, "file-list" | "file-search") {
                "读取目录…"
            } else {
                "处理中…"
            }
            .into();
        }
        let path = str_at(&args, "path").to_owned();
        let destination = str_at(&args, "destination").to_owned();
        let changed = if op == "file-delete" {
            items(&args["paths"])
                .iter()
                .filter_map(|p| p.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        } else {
            vec![path.clone()]
        };
        let query = str_at(&args, "query").to_owned();
        let append = args["offset"].as_u64().unwrap_or(0) > 0;
        let original = args["text"].as_str().map(str::to_owned);
        cx.spawn(async move|this,cx|{
            let result=cx.background_executor().spawn(async move{
                if op=="file-delete"{
                    for (i,name) in items(&args["paths"]).iter().enumerate(){
                        let mut req=json!({"session_id":args["session_id"],"connection_id":args["connection_id"],"path":name});
                        req["recursive"]=args["recursive"].clone();
                        if let Err(error)=client.action(op,&req){anyhow::bail!("已删除 {i} 项，停止于 {} · {error}",name.as_str().unwrap_or(""))}
                    }
                    return Ok(Value::Null)
                }
                client.action(op,&args)
            }).await;
            let _=this.update(cx,|v,cx|{
                if v.terminal_generation!=generation||v.connection!=conn||v.state["state"]=="disconnected"{return}
                v.files.busy=false;
                if !branch {v.files.browser.note.clear();}
                match result{
                    Ok(list) if branch && str_at(&list,"path")!=path=>{
                        v.files.browser.tree.failed(path,"远端返回的路径与请求不同".into());
                        v.files.browser.redraw_tree(false);
                    }
                    Ok(list) if matches!(op,"file-list"|"file-search")=>{
                        v.accept_listing(list,query,append,branch,cx);
                        if let Some(locate)=locate { v.finish_locate(locate,cx); }
                    },
                    Ok(result) if op=="file-open" && v.files.modal.conflict.is_some()=>{
                        if v.dialog!=Dialog::File||v.files.modal.path!=path||v.files.modal.origin!=conn{return}
                        v.files.modal.conflict=Some(Ok(str_at(&result,"text").to_owned()));
                        v.note.clear();
                    }
                    Ok(result) if matches!(op,"file-open"|"file-save"|"file-restore")=>{
                        if v.dialog!=Dialog::File||v.files.modal.path!=path{return}
                        if op!="file-open"{v.invalidate_changed(op,&changed,&destination);}
                        let text=original.unwrap_or_else(||str_at(&result,"text").into());
                        let m=&mut v.files.modal;
                        m.hash=str_at(&result,"sha256").to_owned();
                        m.crlf=text.contains("\r\n")&&!text.replace("\r\n","").contains('\n');
                        m.original=if m.crlf{text.replace("\r\n","\n")}else{text};
                        m.preview=false;
                        m.restore=false;
                        m.discard=false;
                        if op!="file-save"{
                            let text=m.original.clone();
                            v.fields[0].update(cx,|f,cx|f.load_document(text,cx));
                        }
                        if let Some(backup)=result["backup"].as_str(){
                            v.files.browser.places.backups.insert(path,backup.into());
                            v.note=if op=="file-save"{"已保存，原文件已备份"}else{"已还原，旧版本已备份"}.into();
                            if let Err(e)=store::save(&v.places_path(),&v.files.browser.places){v.note=format!("备份位置未记住 · {e}");}
                        }
                    }
                    Ok(_)=>{
                        v.invalidate_changed(op,&changed,&destination);
                        if v.dialog==Dialog::File{v.close_dialog();}
                    }
                    Err(e) if matches!(op,"file-save"|"file-restore") && dialog::version_changed(&e.to_string())=>{
                        if v.dialog!=Dialog::File || v.files.modal.path!=path || v.files.modal.origin!=conn{return}
                        // Keep the original version/hash and the editor intact. The
                        // second read is strictly a comparison on the same PTY.
                        let m=&mut v.files.modal;
                        m.conflict=Some(Err("远端已变化，正在读取最新内容…".into()));
                        m.restore=false;
                        m.preview=true;
                        v.file_call("file-open",json!({"path":path}),cx);
                    }
                    Err(e) if op=="file-open" && v.files.modal.conflict.is_some()=>{
                        v.files.modal.conflict=Some(Err(e.to_string()));
                    }
                    Err(e) if branch=>{
                        v.files.browser.tree.failed(path,e.to_string());
                        v.files.browser.redraw_tree(false);
                    }
                    Err(e)=>{
                        if op=="file-delete"{v.invalidate_changed(op,&changed,&destination);}
                        if v.dialog==Dialog::File{v.note=e.to_string();}
                        else {
                            if op=="file-list"&&path.is_empty(){
                                let cwd=str_at(&v.state,"cwd").to_owned();
                                let b=&mut v.files.browser;
                                b.listing=json!({"path":cwd,"entries":[]});
                                b.clear_selection();b.query.clear();b.searching=false;
                                b.tree.invalidate(&cwd);b.tree.reveal(&cwd);b.tree.failed(cwd,e.to_string());b.redraw_tree(true);
                            }
                            if op=="file-list"{
                                v.files.browser.trail.cancel();
                                if !path.is_empty() && v.files.path().is_empty() {
                                    v.files.browser.followed.clear();
                                }
                                let actual=v.files.path().to_owned();
                                v.files.address.update(cx,|f,cx|f.load_value(actual,true,cx));
                            }
                            v.files.browser.note=e.to_string();
                        }
                    }
                }
                cx.notify();
            });
        }).detach();
    }
    fn upload_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) -> Result<()> {
        ensure!(
            self.files_ready() && !self.files.path().is_empty(),
            "请先选择可用的远端目录"
        );
        ensure!(
            self.files.address.read(cx).content.as_ref() == self.files.path(),
            "请先回车确认目标目录，再上传"
        );
        self.upload_to(paths, &self.files.path().to_owned(), cx)
    }
    fn upload_to(
        &mut self,
        paths: Vec<PathBuf>,
        target: &str,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(
            target.starts_with('/') && self.files_ready(),
            "当前目标不可上传"
        );
        let mut names = HashSet::new();
        let tasks = paths
            .into_iter()
            .map(|local| {
                let name = safe_basename(
                    local
                        .file_name()
                        .and_then(|n| n.to_str())
                        .context("文件名无效")?,
                )?;
                ensure!(
                    names.insert(name.to_owned()),
                    "所选项含同名文件或目录，请分批上传"
                );
                Ok(Task {
                    remote: child(target, name),
                    folder: local.is_dir(),
                    local,
                    upload: true,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        self.start_batch(tasks, cx);
        Ok(())
    }
    fn picker(&mut self, download: bool, folder: bool, cx: &mut Context<Self>) -> Result<()> {
        ensure!(
            self.files_ready() && !self.files.path().is_empty(),
            "当前连接不可传输"
        );
        let mut tasks = vec![];
        if download {
            let mut names = HashSet::new();
            let selected = self.files.paths().into_iter().collect::<HashSet<_>>();
            for &i in &self.files.browser.chosen {
                let e = &self.files.entries()[i];
                let name = str_at(e, "name");
                let full = self.files.entry_path(e);
                if full
                    .match_indices('/')
                    .any(|(i, _)| selected.contains(&full[..i]))
                {
                    continue;
                }
                ensure!(
                    e["link"] != true && (e["file"] == true || e["directory"] == true),
                    "无法下载链接或特殊文件"
                );
                let base = safe_basename(name.rsplit('/').next().unwrap())?;
                ensure!(
                    names.insert(base.to_lowercase()),
                    "所选项含同名文件或目录，请分批下载"
                );
                tasks.push(Task {
                    remote: full,
                    folder: e["directory"] == true,
                    local: base.into(),
                    upload: false,
                });
            }
            ensure!(!tasks.is_empty(), "请先选择下载项");
        }
        let pick = cx.prompt_for_paths(PathPromptOptions {
            files: !download && !folder,
            directories: download || folder,
            multiple: !download,
            prompt: Some(
                if download {
                    "下载到此文件夹"
                } else if folder {
                    "上传文件夹"
                } else {
                    "上传文件"
                }
                .into(),
            ),
        });
        let generation = self.terminal_generation;
        let conn = self.connection.clone();
        let dir = self.files.path().to_owned();
        cx.spawn(async move |this, cx| {
            let paths: Result<_> = async { Ok(pick.await??) }.await;
            let _ = this.update(cx, |v, cx| {
                if v.terminal_generation != generation
                    || v.connection != conn
                    || v.files.path() != dir
                {
                    return;
                }
                let result = (|| -> Result<()> {
                    let Some(paths) = paths? else { return Ok(()) };
                    ensure!(v.files_ready(), "SSH 忙，请稍后重试");
                    if download {
                        if let Some(folder) = paths.first() {
                            for t in &mut tasks {
                                t.local = folder.join(&t.local);
                            }
                            v.start_batch(tasks, cx);
                        }
                    } else {
                        v.upload_paths(paths, cx)?;
                    }
                    Ok(())
                })();
                if let Err(e) = result {
                    v.files.browser.note = e.to_string();
                }
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }
    fn file_modal(&mut self, mode: &'static str, w: &mut Window, cx: &mut Context<Self>) {
        let path = if matches!(mode, "mkdir" | "create") {
            // The context menu acts on its own branch. Toolbar actions always
            // use the directory shown in the breadcrumb.
            if self.dialog == Dialog::File
                && self.files.browser.chosen.len() == 1
                && self.files.tree_visible()
            {
                let e = &self.files.entries()[*self.files.browser.chosen.first().unwrap()];
                let path = str_at(e, "absolute");
                if e["directory"] == true {
                    path.to_owned()
                } else {
                    parent(path).to_owned()
                }
            } else {
                self.files.path().to_owned()
            }
        } else {
            self.files
                .paths()
                .into_iter()
                .next()
                .unwrap_or_else(|| self.files.path().to_owned())
        };
        self.files.modal = Modal {
            mode,
            path: path.clone(),
            origin: self.connection.clone(),
            ..Default::default()
        };
        self.dialog = Dialog::File;
        self.fields.clear();
        self.note.clear();
        let (value, hint) = match mode {
            "edit" => (String::new(), ""),
            "rename" => (path.rsplit('/').next().unwrap_or("").to_string(), "新名称"),
            "copy" | "move" => (path.clone(), "完整目标路径，包含名称"),
            "mkdir" => (String::new(), "新目录名称"),
            "create" => (String::new(), "文件名称"),
            _ => return,
        };
        let input = cx.new(|cx| {
            TextInput::new(
                if mode == "edit" { "editor" } else { "search" },
                value,
                hint,
                cx,
            )
        });
        cx.observe(&input, |_, _, cx| cx.notify()).detach();
        w.focus(&input.focus_handle(cx));
        self.fields.push(input);
        if mode == "edit" {
            self.fields.extend(
                ["查找", "替换为"]
                    .map(|s| cx.new(|cx| TextInput::new("search", String::new(), s, cx))),
            );
            self.file_call("file-open", json!({"path":path}), cx);
        }
    }
    pub(super) fn file_dirty(&self, cx: &App) -> bool {
        self.dialog == Dialog::File
            && self.files.modal.mode == "edit"
            && self
                .fields
                .first()
                .is_some_and(|f| f.read(cx).content.as_ref() != self.files.modal.original)
    }
    fn apply_file(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let m = &self.files.modal;
        ensure!(
            m.origin == self.connection && self.files_ready(),
            "SSH 已切换或正忙"
        );
        let text = self
            .fields
            .first()
            .map(|f| f.read(cx).content.to_string())
            .unwrap_or_default();
        match m.mode {
            "edit" => {
                ensure!(!m.hash.is_empty(), "文件读取未完成");
                if m.conflict.is_some() {
                    self.files.modal.preview = true;
                    return Ok(());
                }
                if m.restore {
                    ensure!(!self.file_dirty(cx), "请先保存或放弃当前修改");
                    self.file_call("file-restore",json!({"path":m.path,"sha256":m.hash,"backup":self.files.browser.places.backups.get(&m.path)}),cx);
                } else if !m.preview {
                    ensure!(
                        text.len() <= 1024 * 1024 && !text.contains('\0'),
                        "仅支持 1 MiB 以内的 UTF-8 文本"
                    );
                    self.files.modal.preview = true;
                } else {
                    let text = if m.crlf {
                        text.replace('\n', "\r\n")
                    } else {
                        text
                    };
                    self.file_call(
                        "file-save",
                        json!({"path":m.path,"sha256":m.hash,"text":text}),
                        cx,
                    );
                }
            }
            "mkdir" | "create" | "rename" => {
                ensure!(
                    !text.is_empty()
                        && !matches!(text.as_str(), "." | "..")
                        && !text.contains(['/', '\0']),
                    "请输入有效的名称"
                );
                if m.mode == "rename" {
                    let parent = m.path.rsplit_once('/').context("路径无效")?.0;
                    self.file_call(
                        "file-move",
                        json!({"path":m.path,"destination":child(parent,&text)}),
                        cx,
                    );
                } else {
                    self.file_call(
                        if m.mode == "mkdir" {
                            "file-mkdir"
                        } else {
                            "file-create"
                        },
                        json!({"path":child(&m.path,&text)}),
                        cx,
                    );
                }
            }
            "copy" | "move" => {
                ensure!(
                    text.starts_with('/') && text != m.path,
                    "请输入不同的绝对路径"
                );
                self.file_call(
                    if m.mode == "copy" {
                        "file-copy"
                    } else {
                        "file-move"
                    },
                    json!({"path":m.path,"destination":text}),
                    cx,
                );
            }
            "delete" => {
                let mut paths = self.files.paths();
                let selected = paths.iter().cloned().collect::<HashSet<_>>();
                paths.retain(|p| {
                    !p.match_indices('/')
                        .any(|(i, _)| selected.contains(&p[..i]))
                });
                ensure!(!paths.is_empty(), "请选择要删除的项");
                self.file_call("file-delete", json!({"paths":paths,"recursive":true}), cx);
            }
            _ => {}
        }
        Ok(())
    }
    pub(super) fn file_click(
        &mut self,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let dir = self.files.path().to_owned();
        let value = |i: usize| self.fields[i].read(cx).content.to_string();
        let first = self.files.paths().into_iter().next();
        if self.dialog == Dialog::File
            && self.files.busy
            && !(self.files.modal.mode == "peek" && id == "dismiss")
        {
            return Ok(());
        }
        if self.dialog == Dialog::File
            && !matches!(
                id,
                "dismiss"
                    | "fs-back"
                    | "fs-discard"
                    | "fs-draft-copy"
                    | "fs-draft-save"
                    | "fs-diff"
            )
        {
            ensure!(
                self.files.modal.origin == self.connection,
                "SSH 已切换，操作已取消"
            );
        }
        match id {
            n if n.starts_with("fs-remote-") => self.remote_file_click(n, w, cx)?,
            n if n.starts_with("fs-nav-") => self.nav_action(n, w, cx)?,
            "files" => {
                self.files.open = !self.files.open;
                self.hosts_open = false;
                self.last_fit = None;
                self.follow_directory(cx);
            }
            "fs-tree" | "fs-list" | "fs-filter" | "fs-filter-close" => {
                let searching = id == "fs-filter" && !self.files.browser.searching;
                if matches!(id, "fs-list" | "fs-tree") {
                    self.files.tree_mode = id == "fs-tree";
                    self.files.browser.places.prefs.tree = self.files.tree_mode;
                    store::save(&self.places_path(), &self.files.browser.places)?;
                }
                let b = &mut self.files.browser;
                b.clear_selection();
                b.searching = searching;
                b.editing = false;
                self.files
                    .filter
                    .update(cx, |f, cx| f.load_value(String::new(), true, cx));
                self.files
                    .address
                    .update(cx, |f, cx| f.load_value(dir.clone(), true, cx));
                if searching {
                    w.focus(&self.files.filter.focus_handle(cx));
                } else {
                    w.focus(&self.files.focus);
                }
                if !b.query.is_empty() {
                    if let Some(page) = b.tree.pages.get(&dir) {
                        b.listing = page.clone();
                        b.query.clear();
                    } else {
                        self.file_list(dir, cx);
                        return Ok(());
                    }
                }
                if !searching && self.files.tree_mode {
                    b.tree.reveal(&dir);
                    b.redraw_tree(true);
                } else {
                    b.scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
            }
            "fs-cancel-path" => {
                self.files.browser.editing = false;
                self.files
                    .address
                    .update(cx, |f, cx| f.load_value(dir, true, cx));
                w.focus(&self.focus);
            }
            "fs-edit-path" => {
                self.files.browser.editing = true;
                w.focus(&self.files.address.focus_handle(cx));
            }
            "fs-collapse" => {
                let b = &mut self.files.browser;
                b.tree.collapse("/");
                b.clear_selection();
                b.redraw_tree(false);
                b.scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
            "fs-locate" => {
                let cwd = str_at(&self.state, "cwd").to_owned();
                self.file_list(if cwd.is_empty() { ".".into() } else { cwd }, cx);
            }
            "fs-refresh" => {
                self.files.browser.tree.retry_errors();
                self.file_list(if dir.is_empty() { ".".into() } else { dir }, cx);
            }
            "fs-up" => self.file_list(child(&dir, ".."), cx),
            "fs-go" => {
                let path = self.files.address.read(cx).content.to_string();
                if !path.is_empty() {
                    w.focus(&self.focus);
                    let path = if dir.is_empty() || path.starts_with('/') || path.starts_with('~') {
                        path
                    } else {
                        child(&dir, &path)
                    };
                    self.file_list(path, cx);
                }
            }
            "fs-search" | "fs-next" => {
                let offset = if id == "fs-next" {
                    self.files.browser.listing["next_offset"]
                        .as_u64()
                        .unwrap_or(0)
                } else {
                    0
                };
                let query = if offset > 0 {
                    self.files.browser.query.clone()
                } else {
                    self.files.filter.read(cx).content.trim().to_string()
                };
                self.file_call(
                    if query.is_empty() {
                        "file-list"
                    } else {
                        "file-search"
                    },
                    json!({"path":dir,"offset":offset,"query":query}),
                    cx,
                );
            }
            "fs-star" => {
                let p = &mut self.files.browser.places.bookmarks;
                if !p.remove(&dir) {
                    p.insert(dir);
                }
                store::save(&self.places_path(), &self.files.browser.places)?;
            }
            "fs-bookmarks" => {
                self.files.browser.recent = false;
                self.files.browser.bookmarks = !self.files.browser.bookmarks;
            }
            "fs-upload" | "fs-folder" | "fs-download" => {
                self.picker(id == "fs-download", id == "fs-folder", cx)?;
                if self.dialog == Dialog::File {
                    self.close_dialog();
                }
            }
            "fs-all-visible" => {
                let visible = self
                    .files
                    .visible(cx)
                    .into_iter()
                    .filter(|&i| {
                        let e = &self.files.entries()[i];
                        selectable(e)
                            && (!self.files.tree_visible() || parent(str_at(e, "absolute")) == dir)
                    })
                    .collect::<Vec<_>>();
                self.files.browser.chosen = if !self.files.browser.chosen.is_empty() {
                    BTreeSet::new()
                } else {
                    visible.into_iter().collect()
                };
            }
            "fs-pending-cancel" => {
                self.files.browser.pending.clear();
            }
            "fs-preview" => {
                let path = self.preview_path().context("请选择一个普通文件")?;
                if self.dialog == Dialog::File {
                    self.close_dialog();
                }
                self.enqueue_file(Intent::Preview { path, line: None }, cx)?;
            }
            "fs-peek-first" | "fs-peek-prev" | "fs-peek-next" | "fs-peek-tail" | "fs-peek-copy" => {
                self.preview_button(id, cx)?;
            }
            "fs-fill" | "fs-cd" => self.fill_remote_path(id == "fs-cd", cx)?,
            "fs-name" | "fs-quoted" => self.copy_remote_path(id == "fs-quoted", cx)?,
            "fs-path" => {
                cx.write_to_clipboard(ClipboardItem::new_string(if first.is_some() {
                    self.files.paths().join("\n")
                } else {
                    dir
                }));
                self.close_dialog();
                self.files.browser.note = "路径已复制".into();
            }
            "fs-open" => {
                if let Some(i) = self.files.browser.chosen.first().copied() {
                    ensure!(
                        self.files.entries()[i]["directory"] == true
                            || self.files.entries()[i]["file"] == true
                                && self.files.entries()[i]["link"] != true,
                        "仅支持编辑普通文件"
                    );
                    if self.files.entries()[i]["directory"] == true {
                        self.close_dialog();
                        self.file_list(first.context("未选择目录")?, cx);
                    } else {
                        self.file_modal("edit", w, cx);
                    }
                }
            }
            "fs-options" => self.file_modal("options", w, cx),
            "fs-create" => self.file_modal("create", w, cx),
            "fs-mkdir" => self.file_modal("mkdir", w, cx),
            "fs-move" => self.file_modal("move", w, cx),
            "fs-copy" => self.file_modal("copy", w, cx),
            "fs-rename" => self.file_modal("rename", w, cx),
            "fs-delete" => self.file_modal("delete", w, cx),
            "fs-apply" => self.apply_file(cx)?,
            "fs-restore" => self.files.modal.restore = true,
            "fs-draft-copy" | "fs-draft-save" => self.save_draft(id, cx)?,
            "fs-diff" => self.files.modal.preview = true,
            "fs-back" => {
                let m = &mut self.files.modal;
                m.preview = false;
                m.discard = false;
                m.restore = false;
                w.focus(&self.fields[0].focus_handle(cx));
            }
            "fs-find" | "fs-replace" => {
                let from = value(1);
                let to = value(2);
                if id == "fs-find" {
                    if !self.fields[0].update(cx, |f, cx| f.find_text(&from, cx)) {
                        self.note = "未找到匹配项".into();
                    }
                } else {
                    let n = self.fields[0].update(cx, |f, cx| f.replace_all(&from, &to, cx));
                    self.note = format!("已替换 {n} 处");
                }
            }
            "dismiss" if self.file_dirty(cx) => {
                self.files.modal.discard = true;
            }
            "dismiss" | "fs-discard" => {
                self.release_preview(w, cx);
                self.close_dialog();
                self.files.modal = Default::default();
            }
            _ => {
                if let Some(i) = id
                    .strip_prefix("fs-crumb-")
                    .and_then(|n| n.parse::<usize>().ok())
                {
                    if let Some((_, path)) = crumbs(&dir).get(i) {
                        self.file_list(path.clone(), cx);
                    }
                } else if let Some(i) = id
                    .strip_prefix("fs-place-")
                    .and_then(|n| n.parse::<usize>().ok())
                {
                    if let Some(path) = self.files.browser.places.bookmarks.iter().nth(i) {
                        self.file_list(path.clone(), cx);
                    }
                } else {
                    self.queue_action(id, cx)?;
                }
            }
        }
        Ok(())
    }
    pub(super) fn file_key(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.confirm.is_some() {
            return false;
        }
        let k = &e.keystroke;
        let key = k.key.as_str();
        let command = k.modifiers.platform || k.modifiers.control;
        let id = if self.dialog == Dialog::File {
            let m = &self.files.modal;
            match key {
                "space" | " " if m.mode == "peek" && k.modifiers == Modifiers::default() => {
                    if e.is_held {
                        return true;
                    }
                    "dismiss"
                }
                "escape" if m.discard || m.restore || m.preview => "fs-back",
                "escape" => "dismiss",
                "s" if command
                    && m.mode == "edit"
                    && !m.discard
                    && !m.restore
                    && self.file_dirty(cx) =>
                {
                    "fs-apply"
                }
                "f" if command && m.mode == "edit" && !m.preview && !m.discard && !m.restore => {
                    w.focus(&self.fields[1].focus_handle(cx));
                    return true;
                }
                "enter" if m.mode == "edit" && self.fields[1].focus_handle(cx).is_focused(w) => {
                    "fs-find"
                }
                "enter"
                    if !matches!(m.mode, "edit" | "remote")
                        && self
                            .fields
                            .first()
                            .is_some_and(|f| f.focus_handle(cx).is_focused(w)) =>
                {
                    "fs-apply"
                }
                _ => return false,
            }
        } else if self.dialog == Dialog::None {
            if self.files.open
                && self.files.focus.is_focused(w)
                && k.modifiers == Modifiers::default()
            {
                match key {
                    "up" | "down" | "left" | "right" | "enter" | "f2" => {
                        if (!e.is_held || !matches!(key, "f2" | "enter"))
                            && let Err(e) = self.file_arrow(key, w, cx)
                        {
                            self.files.browser.note = e.to_string();
                        }
                        return true;
                    }
                    "space" | " " => {
                        if !e.is_held
                            && let Err(error) = self.act("fs-preview", w, cx)
                        {
                            self.files.browser.note = error.to_string();
                        }
                        return true;
                    }
                    "escape" => {
                        self.focus_terminal();
                        w.focus(&self.focus);
                        return true;
                    }
                    _ => {}
                }
            }
            let Some(field) = self.extra_focused(w, cx) else {
                return false;
            };
            if field.read(cx).composing() {
                return false;
            }
            if key == "escape" {
                if self.files.address.focus_handle(cx).is_focused(w) {
                    self.files.browser.editing = false;
                    let path = self.files.path().to_owned();
                    self.files
                        .address
                        .update(cx, |f, cx| f.load_value(path, true, cx));
                } else if self.files.filter.focus_handle(cx).is_focused(w) && self.files_ready() {
                    let _ = self.act("fs-filter", w, cx);
                }
                self.focus_terminal();
                w.focus(&self.focus);
                return true;
            }
            if key != "enter" || !self.files.open || !self.files_ready() {
                return false;
            }
            if self.files.address.focus_handle(cx).is_focused(w) {
                "fs-go"
            } else if !self.files.path().is_empty() {
                "fs-search"
            } else {
                return false;
            }
        } else {
            return false;
        };
        if let Err(e) = self.act(id, w, cx) {
            self.note = e.to_string();
        }
        true
    }
    fn file_item_event(
        &mut self,
        i: usize,
        e: &MouseDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if i >= self.files.entries().len() || self.dialog != Dialog::None {
            return;
        }
        if self.files.address.read(cx).content.as_ref() != self.files.path() {
            return;
        }
        w.focus(&self.files.focus);
        self.terminal_focused = false;
        let menu = e.button == MouseButton::Right;
        let multi = e.modifiers.platform || e.modifiers.control;
        let entry = &self.files.entries()[i];
        let path = self.files.entry_path(entry);
        let directory = entry["directory"] == true;
        if self.files.tree_visible() {
            if !entry["hint"].is_null() {
                if !menu && self.files_ready() && matches!(str_at(entry, "hint"), "more" | "retry")
                {
                    self.fetch_branch(path, entry["offset"].as_u64().unwrap_or(0), cx);
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if directory && !menu && !multi && !e.modifiers.shift {
                if self.files_ready() && e.click_count < 2 {
                    self.file_list(path, cx);
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if !selectable(entry) {
                return;
            }
        }
        if e.modifiers.shift
            && !menu
            && let Some(anchor) = self.files.browser.anchor
        {
            let range = anchor.min(i)..=anchor.max(i);
            self.files.browser.chosen = self
                .files
                .visible(cx)
                .into_iter()
                .filter(|n| range.contains(n) && selectable(&self.files.entries()[*n]))
                .collect();
        } else if multi && !menu {
            let chosen = &mut self.files.browser.chosen;
            if !chosen.remove(&i) {
                chosen.insert(i);
            }
            self.files.browser.anchor = Some(i);
        } else if !menu || !self.files.browser.chosen.contains(&i) {
            self.files.browser.chosen = BTreeSet::from([i]);
            self.files.browser.anchor = Some(i);
        }
        let plain = !menu && !multi && !e.modifiers.shift;
        let double = plain
            && self
                .files
                .browser
                .last_click
                .take()
                .is_some_and(|(last, when)| {
                    last == i && (e.click_count == 2 || when.elapsed() < Duration::from_millis(350))
                });
        self.files.browser.last_click = (plain && !double).then(|| (i, Instant::now()));
        if (menu && !self.files.busy) || (double && self.files_ready()) {
            if let Err(e) = self.act(if menu { "fs-options" } else { "fs-open" }, w, cx) {
                self.files.browser.note = e.to_string();
            }
        }
        cx.stop_propagation();
        cx.notify();
    }
    fn file_row(&self, i: usize, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let e = &self.files.entries()[i];
        let dir = e["directory"] == true;
        let name = str_at(e, "name");
        let stamp = e["mtime"]
            .as_i64()
            .and_then(|n| chrono::DateTime::from_timestamp(n, 0))
            .map(|d| {
                d.with_timezone(&chrono::Local)
                    .format("%y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        let len = if dir {
            String::new()
        } else {
            e["size"].as_u64().map(bytes).unwrap_or_default()
        };
        let row = div()
            .w_full()
            .flex()
            .cursor_pointer()
            .hover(move |s| s.bg(rgb(t.color("hover"))))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, e, w, cx| v.file_item_event(i, e, w, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |v, e, w, cx| v.file_item_event(i, e, w, cx)),
            );
        let row = if dir {
            // A link or a synthetic ancestor must consume the drop too.
            // Otherwise the enclosing list would upload to a different folder.
            let target = if selectable(e) && e["link"] != true {
                self.files.entry_path(e)
            } else {
                String::new()
            };
            self.drop_zone(row, target, true, cx)
        } else {
            row
        };
        let selected = self.files.browser.chosen.contains(&i);
        if self.files.tree_visible() {
            let path = str_at(e, "absolute");
            let open = dir && self.files.browser.tree.expanded(path);
            let current = dir && path == self.files.path();
            let depth = e["level"].as_u64().unwrap_or_default().min(12);
            let hint = str_at(e, "hint");
            let indent = 6. + depth as f32 * 13.;
            let row = row
                .h(px(27.))
                .items_center()
                .pl(px(indent))
                .pr(px(6.))
                .gap(px(4.));
            if !hint.is_empty() {
                let tip = if hint == "retry" {
                    format!("{path} · {}", str_at(e, "message"))
                } else {
                    path.to_owned()
                };
                return row.pl(px(indent + 20.)).child(
                    self.label(
                        name.to_owned(),
                        match hint {
                            "retry" => "amber",
                            "more" => "green",
                            _ => "muted",
                        },
                        11.,
                    )
                    .id(("tree-hint", i))
                    .when(self.workspace_interactive(), |label| {
                        label.tooltip(hover_tip(tip, t))
                    }),
                );
            }
            let tip = format!(
                "{}  {} {} {}  {}",
                path,
                len,
                str_at(e, "mode"),
                str_at(e, "owner"),
                stamp
            );
            let mut caret = div()
                .w(px(15.))
                .h_full()
                .flex_none()
                .flex()
                .items_center()
                .justify_center();
            if dir {
                caret = caret
                    .child(self.label(if open { "▾" } else { "▸" }, "secondary", 14.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _, w, cx| {
                            cx.stop_propagation();
                            if v.dialog != Dialog::None || !v.files.tree_visible() {
                                return;
                            }
                            let Some(e) = v.files.entries().get(i) else {
                                return;
                            };
                            let path = str_at(e, "absolute").to_owned();
                            w.focus(&v.files.focus);
                            let b = &mut v.files.browser;
                            if b.tree.expanded(&path) {
                                b.tree.collapse(&path);
                            } else {
                                b.tree.reveal(&path);
                            }
                            b.redraw_tree(false);
                            cx.notify();
                        }),
                    );
            }
            return row
                .when(selected || current, |r| r.bg(rgb(t.color("hover"))))
                .when(selected, |r| {
                    r.border_l_2()
                        .border_color(rgb(t.color("green")))
                        .pl(px(indent - 2.))
                })
                .child(caret)
                .child(icons::entry(t, name, dir, open, e["link"] == true))
                .child(
                    self.label(
                        name.to_owned(),
                        if current || selected { "green" } else { "text" },
                        12.,
                    )
                    .when(current, |l| l.font_weight(FontWeight::SEMIBOLD))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .id(("tree-item", i))
                    .when(self.workspace_interactive(), |label| {
                        label.tooltip(hover_tip(tip, t))
                    }),
                );
        }
        row.h(px(44.))
            .px(px(8.))
            .flex_col()
            .justify_center()
            .when(selected, |s| {
                s.bg(rgb(t.color("hover")))
                    .border_l_2()
                    .border_color(rgb(t.color("green")))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(icons::entry(t, name, dir, false, e["link"] == true))
                    .child(
                        self.label(name.to_owned(), if dir { "green" } else { "text" }, 12.)
                            .flex_1()
                            .truncate(),
                    )
                    .child(self.label(len, "secondary", 10.).flex_none()),
            )
            .child(
                self.label(
                    format!("{}   {}   {stamp}", str_at(e, "mode"), str_at(e, "owner")),
                    "muted",
                    10.,
                )
                .font_family(mono())
                .truncate(),
            )
    }
    fn file_input(&self, input: &Entity<TextInput>) -> Div {
        let t = self.theme;
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(t.color("border-strong")))
            .bg(rgb(t.color("input-bg")))
            .py(px(2.))
            .child(input.clone())
    }
    fn files_pane(&self, width: f32, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let dir = self.files.path();
        let b = &self.files.browser;
        let ready = self.files_ready();
        let pending_dir = self.files.address.read(cx).content.as_ref() != dir;
        let enabled = ready && !dir.is_empty() && !pending_dir;
        let n = b.chosen.len();
        let tree = self.files.tree_visible();
        let bar = || {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.))
                .px(px(6.))
                .w_full()
        };
        let btn = |id, label, ok| self.btn(id, label, "bare", ok, cx).px(px(5.)).h(px(24.));
        let tool =
            |id: &'static str, icon: &'static str, tip: &'static str, active: bool, ok: bool| {
                let size = if width < 280. { 24. } else { 26. };
                let b = self
                    .btn(id, "", "bare", ok, cx)
                    .px_0()
                    .size(px(size))
                    .when(active, |b| b.bg(rgb(t.color("hover"))))
                    .child(icons::tool(t, icon, active));
                if !tip.is_empty() && self.workspace_interactive() {
                    b.tooltip(hover_tip(tip, t))
                } else {
                    b
                }
            };
        let spacer = || div().flex_1().min_w_0();
        let mut pane = div()
            .flex()
            .flex_col()
            .h_full()
            .w(px(width))
            .flex_none()
            .bg(rgb(t.color("panel")))
            .gap(px(3.))
            .pt(px(4.))
            .overflow_hidden()
            .child(
                bar()
                    .child(tool("fs-tree", "tree", "目录树", tree, ready))
                    .child(tool(
                        "fs-list",
                        "list",
                        "详细列表",
                        !tree && !b.searching,
                        ready,
                    ))
                    .child(tool(
                        "fs-filter",
                        "search",
                        "筛选与递归搜索",
                        b.searching,
                        enabled,
                    ))
                    .child(spacer())
                    .child(tool(
                        "fs-star",
                        "star",
                        "",
                        b.places.bookmarks.contains(dir),
                        enabled,
                    ))
                    .child(tool(
                        "fs-bookmarks",
                        "bookmarks",
                        "目录收藏",
                        b.bookmarks,
                        !b.places.bookmarks.is_empty(),
                    ))
                    .child(tool("fs-upload", "upload", "上传文件", false, enabled))
                    .child(tool(
                        "fs-download",
                        "download",
                        "下载所选项",
                        false,
                        enabled && n > 0,
                    ))
                    .child(tool(
                        "fs-jobs",
                        "jobs",
                        "传输任务",
                        self.files.tasks || self.transferring(),
                        true,
                    ))
                    .child(tool("fs-options", "more", "更多文件操作", false, enabled)),
            );
        let mut nav = bar().h(px(30.));
        if b.editing {
            nav = nav
                .child(self.file_input(&self.files.address))
                .child(btn("fs-go", "前往", ready))
                .child(btn("fs-cancel-path", "×", true));
        } else {
            nav = nav
                .when(tree, |r| {
                    r.child(tool(
                        "fs-collapse",
                        "collapse",
                        "全部折叠",
                        false,
                        !dir.is_empty(),
                    ))
                })
                .child(tool(
                    "fs-locate",
                    "locate",
                    "定位到终端当前目录",
                    false,
                    ready,
                ))
                .child(tool("fs-refresh", "refresh", "", false, ready))
                .when(!tree, |r| {
                    r.child(tool("fs-up", "up", "", false, enabled && dir != "/"))
                });
            let mut path = div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .overflow_hidden();
            let segments = crumbs(dir);
            let last = segments.len() - 1;
            let max_width = (width - 136.).max(90.);
            let mut remaining = max_width - 24.;
            let mut first = last;
            for i in (1..=last).rev() {
                let cost = 22.
                    + segments[i]
                        .0
                        .chars()
                        .map(|c| if c.is_ascii() { 7. } else { 13. })
                        .sum::<f32>();
                if cost > remaining {
                    break;
                }
                remaining -= cost;
                first = i;
            }
            for (i, (name, full)) in segments.into_iter().enumerate() {
                if i > 0 && i < first {
                    continue;
                }
                if i > 0 {
                    path = path.child(
                        self.label(
                            if i == first && i > 1 {
                                "… ›"
                            } else {
                                "›"
                            },
                            "muted",
                            12.,
                        )
                        .flex_none(),
                    );
                }
                let label = self
                    .label(name, if i == last { "text" } else { "secondary" }, 12.)
                    .truncate()
                    .min_w_0();
                path = path.child(
                    self.btn(format!("fs-crumb-{i}"), "", "bare", ready, cx)
                        .px(px(4.))
                        .h(px(24.))
                        .when(i == last, |b| b.flex_shrink().min_w_0().overflow_hidden())
                        .child(label)
                        .when(self.workspace_interactive(), |label| {
                            label.tooltip(hover_tip(full, t))
                        }),
                );
            }
            nav = nav
                .child(path)
                .child(tool("fs-edit-path", "edit", "输入目录路径", false, ready));
        }
        pane = pane.child(nav).child(self.nav_bar(ready, cx));
        if b.recent {
            pane = pane.child(
                div()
                    .id("fs-recent")
                    .max_h(px(112.))
                    .overflow_y_scroll()
                    .flex_none()
                    .children(b.places.prefs.recent.iter().enumerate().map(|(i, path)| {
                        self.btn(format!("fs-nav-go-{i}"), path.clone(), "bare", ready, cx)
                            .justify_start()
                            .w_full()
                            .overflow_hidden()
                            .tooltip(hover_tip(path.clone(), t))
                    })),
            );
        }
        if b.bookmarks {
            pane = pane.child(
                div()
                    .id("fs-marks")
                    .max_h(px(112.))
                    .overflow_y_scroll()
                    .flex_none()
                    .children(b.places.bookmarks.iter().enumerate().map(|(i, path)| {
                        self.btn(format!("fs-place-{i}"), path.clone(), "bare", ready, cx)
                            .justify_start()
                            .w_full()
                            .overflow_hidden()
                    })),
            );
        }
        if b.searching {
            pane = pane.child(
                bar()
                    .child(self.file_input(&self.files.filter))
                    .child(btn("fs-search", "递归搜索", enabled))
                    .child(btn("fs-filter-close", "×", ready)),
            );
        }
        let visible = self.files.visible(cx);
        let list = if visible.is_empty() {
            self.label(
                if self.connection.is_null() || self.state["state"] == "disconnected" {
                    "请先连接主机"
                } else if !ready {
                    "等待 SSH 空闲…"
                } else if dir.is_empty() {
                    "等待终端目录，或点刷新"
                } else if self.files.entries().is_empty() && b.query.is_empty() {
                    "空目录，可拖入文件上传"
                } else {
                    "没有匹配项"
                },
                "muted",
                12.,
            )
            .px(px(12.))
            .pt(px(10.))
            .flex_1()
            .into_any_element()
        } else {
            uniform_list(
                "remote-entries",
                visible.len(),
                cx.processor(move |v, range: Range<usize>, _, cx| {
                    range
                        .filter_map(|n| visible.get(n).copied())
                        .filter(|i| *i < v.files.entries().len())
                        .map(|i| v.file_row(i, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(b.scroll.clone())
            .flex_1()
            .min_h_0()
            .into_any_element()
        };
        let list = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .border_t_1()
            .border_color(rgb(t.color("border")))
            .child(list);
        pane = pane.child(
            self.drop_zone(list, dir.to_owned(), false, cx)
                .id("files-list")
                .track_focus(&self.files.focus),
        );
        if !tree && b.listing["limited"] == true {
            pane = pane.child(btn("fs-next", "继续加载", enabled));
        }
        pane = pane.child(self.agent_file_bar(cx));
        if let Some(first) = b.pending.front() {
            let text = format!(
                "等待空闲 · {} · {} 项",
                first.description(),
                b.pending.len()
            );
            pane = pane.child(
                bar()
                    .child(
                        self.label(text, "amber", 11.)
                            .truncate()
                            .flex_1()
                            .id("waiting-files")
                            .tooltip(hover_tip(first.path().to_owned(), t)),
                    )
                    .child(btn("fs-pending-cancel", "全部取消", true)),
            );
        }
        let count = items(&b.listing["entries"]).len();
        let status = if n == 1 && self.preview_path().is_some() {
            "1 项 · 空格预览".into()
        } else if n > 0 {
            format!("已选 {n} 项")
        } else if b.searching {
            format!("匹配 {} 项", self.files.visible(cx).len())
        } else {
            format!("当前目录 {count} 项")
        };
        pane = pane.child(
            bar()
                .border_t_1()
                .border_color(rgb(t.color("border")))
                .py(px(3.))
                .child(btn(
                    "fs-all-visible",
                    if n > 0 { "取消选择" } else { "全选" },
                    enabled && (count > 0 || n > 0),
                ))
                .child(self.label(status, "muted", 11.).flex_1().truncate())
                .child(tool("fs-create", "add-file", "新建文件", false, enabled))
                .child(tool("fs-mkdir", "add-folder", "新建目录", false, enabled))
                .child(tool(
                    "fs-folder",
                    "folder-upload",
                    "上传目录",
                    false,
                    enabled,
                )),
        );
        if !b.note.is_empty() {
            pane = pane.child(
                self.label(
                    b.note.clone(),
                    if self.files.busy { "muted" } else { "amber" },
                    11.,
                )
                .px(px(9.))
                .pb(px(5.)),
            );
        }
        if self.files.tasks {
            pane = pane.child(self.queue_panel(cx));
        }
        if cx.has_active_drag()
            && let Some(path) = self.files.drag.path.as_ref()
        {
            pane = pane.child(deferred(self.drop_hint(path, width)).with_priority(8));
        }
        pane
    }
}
mod dialog;
