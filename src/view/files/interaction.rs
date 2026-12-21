// All operations in this queue belong to the currently displayed browser. A
// pending drag holds absolute destinations, never a mutable row index or cwd.
use super::*;

// The first highlighted folder binds this gesture to one connection. Even a
// reconnect to an identical host and directory invalidates it.
#[derive(Default)]
pub(super) struct DragTarget {
    connection: Option<Value>,
    pub(super) path: Option<String>,
    in_list: bool,
}
impl DragTarget {
    fn hover(&mut self, conn: &Value, folder: &str, row: bool, inside: bool) {
        if !row {
            self.in_list = inside;
            self.path = None;
        }
        if !inside || !self.in_list {
            return;
        }
        let origin = self.connection.get_or_insert_with(|| conn.clone());
        self.path = (!conn.is_null()
            && origin == conn
            && folder.starts_with('/')
            && !folder.chars().any(char::is_control))
        .then(|| folder.to_owned());
    }
    pub(super) fn invalidate(&mut self) {
        if self.connection.is_some() {
            self.connection = Some(Value::Null);
        }
        self.path = None;
    }
    fn accepts(&self, conn: &Value, target: &str) -> bool {
        self.connection.as_ref() == Some(conn) && self.path.as_deref() == Some(target)
    }
}

pub(super) struct Locate {
    directory: String,
    name: String,
    line: Option<usize>,
    offset: u64,
}

pub(super) enum Intent {
    Preview { path: String, line: Option<usize> },
    Upload { target: String, local: Vec<PathBuf> },
    Locate(Locate),
    OpenDirectory(String),
}

impl Intent {
    pub(super) fn description(&self) -> &'static str {
        match self {
            Self::Upload { .. } => "上传",
            Self::Preview { .. } => "预览",
            Self::Locate(_) | Self::OpenDirectory(_) => "定位",
        }
    }
    pub(super) fn path(&self) -> &str {
        match self {
            Self::Upload { target, .. } => target,
            Self::Preview { path, .. } | Self::OpenDirectory(path) => path,
            Self::Locate(l) => &l.directory,
        }
    }
}

// Keep ".." for the remote shell to resolve with its own symlink semantics.
// In particular, never guess a relative traceback's origin from today's cwd.
fn location(path: &str, cwd: &str, line: Option<usize>) -> Result<Intent> {
    ensure!(
        !path.is_empty() && !path.chars().any(char::is_control),
        "无效的远端路径"
    );
    let path = if path.starts_with('/') || path == "~" || path.starts_with("~/") {
        path.to_owned()
    } else {
        ensure!(
            cwd.starts_with('/') && !cwd.chars().any(char::is_control),
            "缺少这条命令执行时的目录"
        );
        child(cwd, path)
    };
    let (directory, name) = path.rsplit_once('/').unwrap_or(("", &path));
    if matches!(name, "" | "." | "..") || path == "~" {
        return Ok(Intent::OpenDirectory(path));
    }
    Ok(Intent::Locate(Locate {
        directory: if directory.is_empty() { "/" } else { directory }.to_owned(),
        name: name.to_owned(),
        line: line.filter(|n| *n > 0),
        offset: 0,
    }))
}

fn shell_path(path: &str) -> Result<String> {
    // PTYs interpret control bytes before Bash can process quoting.
    ensure!(
        path.starts_with('/') && !path.chars().any(char::is_control),
        "路径无效或包含终端控制字符"
    );
    Ok(format!("'{}'", path.replace('\'', "'\\''")))
}

fn insertion(path: &str, directory: bool, cd: bool) -> Result<String> {
    if cd {
        Ok(format!(
            "cd -- {}",
            shell_path(if directory { path } else { parent(path) })?
        ))
    } else {
        shell_path(path)
    }
}

impl View {
    pub(in crate::view) fn reveal_remote_path(
        &mut self,
        path: &str,
        cwd: &str,
        line: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let intent = location(path, cwd, line)?;
        self.files.open = true;
        self.hosts_open = false;
        self.last_fit = None;
        self.enqueue_file(intent, cx)
    }

    pub(super) fn enqueue_file(&mut self, intent: Intent, cx: &mut Context<Self>) -> Result<()> {
        ensure!(
            !self.connection.is_null() && self.state["state"] != "disconnected",
            "SSH 已断开"
        );
        ensure!(
            self.files.browser.pending.len() < 32,
            "等待中的文件操作过多"
        );
        self.files.browser.pending.push_back(intent);
        self.follow_directory(cx);
        cx.notify();
        Ok(())
    }

    pub(super) fn run_file_intent(&mut self, intent: Intent, cx: &mut Context<Self>) -> Result<()> {
        match intent {
            Intent::Upload { target, local } => self.upload_to(local, &target, cx)?,
            Intent::Preview { path, line } => self.open_preview(path, line, cx),
            Intent::OpenDirectory(path) => {
                self.files.browser.followed = str_at(&self.state, "cwd").to_owned();
                self.file_list(path, cx);
            }
            Intent::Locate(loc) => {
                self.files.browser.followed = str_at(&self.state, "cwd").to_owned();
                self.request_with_location(
                    "file-list",
                    json!({"path":loc.directory,"offset":loc.offset}),
                    false,
                    Some(loc),
                    cx,
                );
            }
        }
        Ok(())
    }

    pub(super) fn finish_locate(&mut self, loc: Locate, cx: &App) {
        let path = child(self.files.path(), &loc.name);
        if !self.files.browser.places.prefs.visible(&loc.name) {
            self.files.browser.tree.reveal_hidden = Some(path.clone());
            if self.files.tree_visible() {
                self.files.browser.redraw_tree(false);
            }
        }
        if let Some((i, entry)) = self
            .files
            .entries()
            .iter()
            .enumerate()
            .find(|(_, e)| selectable(e) && self.files.entry_path(e) == path)
        {
            let next = if entry["directory"] == true {
                Some(Intent::OpenDirectory(path))
            } else if loc.line.is_some() && entry["file"] == true && entry["link"] != true {
                Some(Intent::Preview {
                    path,
                    line: loc.line,
                })
            } else {
                None
            };
            let position = self
                .files
                .visible(cx)
                .iter()
                .position(|index| *index == i)
                .unwrap_or(i);
            let b = &mut self.files.browser;
            b.chosen.insert(i);
            b.anchor = Some(i);
            b.scroll
                .scroll_to_item_strict(position, ScrollStrategy::Center);
            if let Some(next) = next {
                b.pending.push_front(next);
            }
        } else if let Some(offset) = self.files.browser.listing["next_offset"]
            .as_u64()
            .filter(|n| *n > loc.offset)
        {
            self.files
                .browser
                .pending
                .push_front(Intent::Locate(Locate { offset, ..loc }));
        } else {
            self.files.browser.note = format!("未找到 {}", loc.name);
        }
    }

    pub(super) fn preview_path(&self) -> Option<String> {
        let b = &self.files.browser;
        if b.chosen.len() != 1 {
            return None;
        }
        let entry = self.files.entries().get(*b.chosen.first()?)?;
        (selectable(entry) && entry["file"] == true && entry["link"] != true)
            .then(|| self.files.entry_path(entry))
    }
    pub(super) fn can_fill_remote_path(&self) -> bool {
        self.manual()
            && self.files_ready()
            && self.state["manual_file_ready"] == true
            && !self.parser.screen().alternate_screen()
    }
    pub(super) fn fill_remote_path(&mut self, cd: bool, cx: &mut Context<Self>) -> Result<()> {
        ensure!(
            self.can_fill_remote_path() && self.files.modal.origin == self.connection,
            "请先接管终端并回到空闲提示符"
        );
        let chosen = &self.files.browser.chosen;
        ensure!(chosen.len() == 1, "请选择一项");
        let entry = self
            .files
            .entries()
            .get(*chosen.first().unwrap())
            .context("文件已变更")?;
        let path = self.files.entry_path(entry);
        ensure!(path == self.files.modal.path, "所选文件已变更");
        let data = insertion(&path, entry["directory"] == true, cd)?;
        self.close_dialog();
        self.clear_selection();
        self.parser.set_scrollback(0);
        self.dialog_origin = Some(self.focus.clone());
        self.focus_terminal();
        // The service rechecks idle atomically on the same connection. No CR/LF.
        self.queue("input",json!({"session_id":self.selected,"connection_id":self.connection,"data":data,"require_idle":true}));
        cx.notify();
        Ok(())
    }
    pub(super) fn copy_remote_path(&mut self, quoted: bool, cx: &mut Context<Self>) -> Result<()> {
        let paths = self.files.paths();
        ensure!(!paths.is_empty(), "请选择文件");
        let text = if quoted {
            paths
                .iter()
                .map(|p| shell_path(p))
                .collect::<Result<Vec<_>>>()?
                .join(" ")
        } else {
            paths
                .iter()
                .map(|p| p.rsplit('/').next().unwrap_or(""))
                .collect::<Vec<_>>()
                .join("\n")
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.close_dialog();
        self.files.browser.note = if quoted {
            "带引号路径已复制"
        } else {
            "文件名已复制"
        }
        .into();
        Ok(())
    }
    pub(super) fn drop_zone(
        &self,
        zone: Div,
        target: String,
        row: bool,
        cx: &Context<Self>,
    ) -> Div {
        let t = self.theme;
        let hover = target.clone();
        let connection = self.connection.clone();
        zone.when(row && !target.is_empty(), |zone| {
            zone.drag_over::<ExternalPaths>(move |s, _, _, _| {
                s.bg(rgb(t.color("hover")))
                    .border_1()
                    .border_color(rgb(t.color("green")))
            })
        })
        .on_drag_move(
            cx.listener(move |v, e: &DragMoveEvent<ExternalPaths>, _, cx| {
                let inside = e.bounds.contains(&e.event.position);
                // Capture runs on the list before its rows. Reset to the
                // current folder on every move, then let the hovered row win.
                if !row || inside {
                    v.files.drag.hover(
                        &v.connection,
                        &hover,
                        row,
                        inside && v.dialog == Dialog::None && v.confirm.is_none(),
                    );
                    cx.notify();
                }
            }),
        )
        .on_drop(cx.listener(move |v, paths: &ExternalPaths, _, cx| {
            cx.stop_propagation();
            if v.dialog != Dialog::None || v.confirm.is_some() {
                return;
            }
            let visible = std::mem::take(&mut v.files.drag);
            if v.connection != connection || !visible.accepts(&v.connection, &target) {
                v.files.browser.note = "目标已变化，请重新拖放".into();
            } else if v.files.address.read(cx).content.as_ref() != v.files.path() {
                v.files.browser.note = "请先回车确认目录".into();
            } else if let Err(e) = v.enqueue_file(
                Intent::Upload {
                    target: target.clone(),
                    local: paths.paths().to_vec(),
                },
                cx,
            ) {
                v.files.browser.note = e.to_string();
            }
            cx.notify();
        }))
    }

    // Deferred overlay sits beside the list, so showing it cannot move the
    // destination underneath the pointer at drop time.
    pub(super) fn drop_hint(&self, path: &str, width: f32) -> Div {
        let t = self.theme;
        let host = str_at(&self.state["target"], "host");
        let name = str_at(&self.state, "name");
        let label = if self.files_ready() {
            "上传到"
        } else {
            "空闲后上传到"
        };
        div()
            .absolute()
            .left(px(width + 6.))
            .top(px(8.))
            .max_w(px(420.))
            .p(px(10.))
            .rounded(px(6.))
            .bg(rgb(t.color("panel")))
            .border_1()
            .border_color(rgb(t.color("green")))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(self.label(format!("{label}  {name}  ·  {host}"), "green", 12.))
            .child(
                self.label(path.to_owned(), "text", 12.)
                    .whitespace_normal()
                    .font_family(mono()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Browse, DragTarget, Intent, insertion, json, location, shell_path};
    #[test]
    fn drop_accepts_only_the_highlighted_folder_and_original_connection() {
        let mut drag = DragTarget::default();
        let a = json!("a");
        let b = json!("b");
        drag.hover(&a, "/current", false, true);
        drag.hover(&a, "/tree/child", true, true);
        assert!(drag.accepts(&a, "/tree/child"));
        assert!(!drag.accepts(&a, "/current"));
        assert!(!drag.accepts(&b, "/tree/child"));
        drag.hover(&a, "/current", false, false);
        drag.hover(&a, "/outside", true, true); // partially clipped row
        assert!(drag.path.is_none());
        drag.invalidate();
        drag.hover(&b, "/tree/child", false, true);
        assert!(!drag.accepts(&b, "/tree/child"));
    }
    #[test]
    fn queued_upload_cannot_move_with_parked_tree() {
        let mut first = Browse::default();
        first.pending.push_back(Intent::Upload {
            target: "/dropped".into(),
            local: vec!["report.log".into()],
        });
        first.listing = json!({"path":"/changed"});
        assert_eq!(first.pending[0].path(), "/dropped");
        let restored = Browse {
            tree: first.tree,
            ..Default::default()
        };
        assert!(restored.pending.is_empty());
    }
    #[test]
    fn jump_uses_recorded_directory_and_keeps_remote_path_semantics() {
        let Intent::Locate(loc) = location("../src/lib.rs", "/srv/app", Some(12)).unwrap() else {
            panic!()
        };
        assert_eq!(loc.directory, "/srv/app/../src");
        assert_eq!(loc.name, "lib.rs");
        assert_eq!(loc.line, Some(12));
        assert!(location("file.txt", "", None).is_err());
        assert!(
            matches!(location("~/logs/","",None).unwrap(),Intent::OpenDirectory(dir) if dir=="~/logs/")
        );
        assert!(
            matches!(location("/one","",None).unwrap(),Intent::Locate(loc) if loc.directory=="/")
        );
        assert!(location("/bad\npath", "", None).is_err());
    }
    #[test]
    fn insertion_quotes_literal_paths_without_submitting() {
        assert_eq!(insertion("/a/b c", false, true).unwrap(), "cd -- '/a'");
        assert_eq!(insertion("/a/b c", true, true).unwrap(), "cd -- '/a/b c'");
        assert_eq!(
            insertion("/a/it’s'$(cmd)", false, false).unwrap(),
            r#"'/a/it’s'\''$(cmd)'"#
        );
        for path in ["bad", "/a\nb", "/a\rb", "/a\tb", "/a\u{1b}"] {
            assert!(shell_path(path).is_err());
        }
    }
}
