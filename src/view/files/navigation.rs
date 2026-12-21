// Navigation never changes the terminal cwd. Persist only successful listings,
// scoped by the saved profile + SSH target used for bookmarks.
use super::*;

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
enum Sort {
    #[default]
    Name,
    Size,
    Time,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Preferences {
    pub(super) tree: bool,
    pub(super) show_hidden: bool,
    pub(super) recent: Vec<String>,
    sort: Sort,
    descending: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            tree: true,
            show_hidden: true,
            recent: vec![],
            sort: Sort::Name,
            descending: false,
        }
    }
}

impl Preferences {
    pub(super) fn visible(&self, name: &str) -> bool {
        self.show_hidden || !name.split('/').any(|part| part.starts_with('.'))
    }
    pub(super) fn sort_page(&self, page: &mut Value) {
        let Some(entries) = page["entries"].as_array_mut() else {
            return;
        };
        // The terminal sends paged listings. Keep folders first, and sort the
        // loaded siblings only. Offsets always come from the unmodified reply.
        let key = |e: &Value| {
            let value = match self.sort {
                Sort::Name => Some(0),
                Sort::Size => e["size"].as_u64().map(i128::from),
                Sort::Time => e["mtime"].as_i64().map(i128::from),
            };
            let name = str_at(e, "name");
            let key = (value, name.to_lowercase(), name.to_owned());
            (e["directory"] != true, value.is_none(), key)
        };
        if self.descending {
            entries.sort_by_cached_key(|e| {
                let (file, unknown, key) = key(e);
                (file, unknown, std::cmp::Reverse(key))
            });
        } else {
            entries.sort_by_cached_key(key);
        }
    }
}

// Back/forward is per live browsing session. Commit the cursor only after the
// new directory was actually returned by this SSH connection.
#[derive(Default)]
pub(super) struct Trail {
    paths: Vec<String>,
    cursor: usize,
    pending: Option<usize>,
}
impl Trail {
    fn step(&self, forward: bool) -> Option<usize> {
        let index = if forward {
            self.cursor + 1
        } else {
            self.cursor.checked_sub(1)?
        };
        (index < self.paths.len()).then_some(index)
    }
    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }
    fn visit(&mut self, path: &str) {
        if let Some(i) = self.pending.take()
            && self.paths[i] == path
        {
            self.cursor = i;
        } else if self.paths.get(self.cursor).is_none_or(|p| p != path) {
            self.paths.truncate(self.cursor + 1);
            self.paths.push(path.into());
            if self.paths.len() > 64 {
                self.paths.remove(0);
            }
            self.cursor = self.paths.len() - 1;
        }
    }
}
impl Browse {
    pub(super) fn visit(&mut self, path: &str) -> bool {
        if !path.starts_with('/') || path.chars().any(char::is_control) {
            return false;
        }
        self.trail.visit(path);
        let dirs = &mut self.places.prefs.recent;
        if dirs.first().is_some_and(|d| d == path) {
            return false;
        }
        dirs.retain(|d| d != path);
        dirs.insert(0, path.into());
        dirs.truncate(12);
        true
    }
}
impl View {
    pub(super) fn nav_action(
        &mut self,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(
            self.files_ready() && self.dialog == Dialog::None,
            "请等待当前操作完成"
        );
        w.focus(&self.files.focus);
        let b = &mut self.files.browser;
        b.bookmarks = false;
        if id == "fs-nav-recent" {
            b.recent = !b.recent;
            return Ok(());
        }
        b.recent = false;
        let prefs = &mut b.places.prefs;
        if let Some(index) = id.strip_prefix("fs-nav-go-") {
            let path = prefs
                .recent
                .get(index.parse::<usize>()?)
                .context("目录已更新")?
                .clone();
            self.file_list(path, cx);
        } else if matches!(id, "fs-nav-back" | "fs-nav-forward") {
            if let Some(i) = b.trail.step(id == "fs-nav-forward") {
                b.trail.pending = Some(i);
                let path = b.trail.paths[i].clone();
                self.file_list(path, cx);
            }
        } else {
            if id == "fs-nav-hidden" {
                prefs.show_hidden = !prefs.show_hidden;
                b.tree.reveal_hidden = None;
            } else {
                let key = match id {
                    "fs-nav-name" => Sort::Name,
                    "fs-nav-size" => Sort::Size,
                    "fs-nav-time" => Sort::Time,
                    _ => anyhow::bail!("无效排序"),
                };
                prefs.descending = if prefs.sort == key {
                    !prefs.descending
                } else {
                    key != Sort::Name
                };
                prefs.sort = key;
                prefs.sort_page(&mut b.listing);
                for page in b.tree.pages.values_mut() {
                    prefs.sort_page(page);
                }
            }
            b.clear_selection();
            if self.files.tree_visible() {
                self.files.browser.redraw_tree(true);
            } else {
                self.files
                    .browser
                    .scroll
                    .scroll_to_item(0, ScrollStrategy::Top);
            }
            store::save(&self.places_path(), &self.files.browser.places)?;
        }
        Ok(())
    }

    pub(super) fn nav_bar(&self, enabled: bool, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let b = &self.files.browser;
        let p = &b.places.prefs;
        let button = |id: &'static str, label: &str, tip: &'static str, active, ready: bool| {
            self.btn(id, label.to_owned(), "bare", enabled && ready, cx)
                .px(px(4.))
                .h(px(22.))
                .text_size(px(11.))
                .when(active, |v| {
                    v.bg(rgb(t.color("hover")))
                        .text_color(rgb(t.color("green")))
                })
                .when(self.workspace_interactive(), |v| {
                    v.tooltip(hover_tip(tip, t))
                })
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .px(px(6.))
            .gap(px(2.))
            .child(button(
                "fs-nav-back",
                "←",
                "后退",
                false,
                b.trail.step(false).is_some(),
            ))
            .child(button(
                "fs-nav-forward",
                "→",
                "前进",
                false,
                b.trail.step(true).is_some(),
            ))
            .child(button(
                "fs-nav-recent",
                "最近",
                "最近目录",
                b.recent,
                !p.recent.is_empty(),
            ))
            .child(button(
                "fs-nav-hidden",
                "隐藏项",
                if p.show_hidden {
                    "隐藏点开头的文件"
                } else {
                    "显示点开头的文件"
                },
                p.show_hidden,
                true,
            ))
            .child(div().flex_1().min_w_0())
            .children(
                [
                    ("fs-nav-name", "名称", Sort::Name),
                    ("fs-nav-size", "大小", Sort::Size),
                    ("fs-nav-time", "时间", Sort::Time),
                ]
                .map(|(id, label, key)| {
                    let arrow = if p.sort != key {
                        ""
                    } else if p.descending {
                        "↓"
                    } else {
                        "↑"
                    };
                    button(
                        id,
                        &format!("{label}{arrow}"),
                        "排序已加载项，再点一次反转顺序",
                        p.sort == key,
                        true,
                    )
                }),
            )
    }

    pub(super) fn file_arrow(
        &mut self,
        key: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let tree = self.files.tree_visible();
        let visible = self.files.visible(cx);
        let entries = self.files.entries();
        let indexes = visible
            .iter()
            .copied()
            .filter(|&i| selectable(&entries[i]))
            .collect::<Vec<_>>();
        let b = &self.files.browser;
        let current = b
            .anchor
            .filter(|i| b.chosen.contains(i) && indexes.contains(i))
            .or_else(|| indexes.iter().copied().find(|i| b.chosen.contains(i)))
            .or_else(|| {
                tree.then(|| {
                    indexes
                        .iter()
                        .copied()
                        .find(|&i| entries[i]["absolute"] == self.files.path())
                })
                .flatten()
            });
        let position = current.and_then(|i| indexes.iter().position(|n| *n == i));
        let next = match key {
            "up" => indexes
                .get(position.map_or(indexes.len().saturating_sub(1), |i| i.saturating_sub(1)))
                .copied(),
            "down" => indexes.get(position.map_or(0, |i| i + 1)).copied(),
            "left" if !tree => {
                if self.files_ready() && !self.files.path().is_empty() && self.files.path() != "/" {
                    self.file_list(parent(self.files.path()).to_owned(), cx);
                }
                return Ok(());
            }
            "left" | "right" if tree => {
                let Some(i) = current else { return Ok(()) };
                let path = self.files.entry_path(&entries[i]);
                let folder = entries[i]["directory"] == true;
                let open = folder && b.tree.expanded(&path);
                if key == "left" && !open {
                    indexes
                        .iter()
                        .copied()
                        .find(|&j| entries[j]["absolute"] == parent(&path))
                } else if key == "right" && open {
                    indexes
                        .iter()
                        .copied()
                        .find(|&j| parent(str_at(&entries[j], "absolute")) == path)
                } else if folder {
                    let b = &mut self.files.browser;
                    if open {
                        b.tree.collapse(&path);
                    } else {
                        b.tree.reveal(&path);
                    }
                    b.redraw_tree(false);
                    Some(i)
                } else {
                    None
                }
            }
            "f2" | "enter" | "right" => {
                let Some(i) = current else { return Ok(()) };
                if key == "right" && entries[i]["directory"] != true {
                    return Ok(());
                }
                ensure!(b.chosen.len() <= 1, "请选择单个项目");
                ensure!(self.files_ready(), "请等待当前操作完成");
                self.files.browser.chosen = BTreeSet::from([i]);
                self.files.browser.anchor = Some(i);
                return self.act(if key == "f2" { "fs-rename" } else { "fs-open" }, w, cx);
            }
            _ => None,
        };
        if let Some(i) = next
            && let Some(row) = visible.iter().position(|&n| n == i)
        {
            let b = &mut self.files.browser;
            b.chosen = BTreeSet::from([i]);
            b.anchor = Some(i);
            b.last_click = None;
            b.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Browse, Places, Preferences, Sort, Trail};
    use serde_json::json;
    #[test]
    fn trail_failure_keeps_cursor_and_new_visit_replaces_forward() {
        let mut t = Trail::default();
        for p in ["/x", "/y", "/z", "/z"] {
            t.visit(p);
        }
        assert_eq!(t.paths.len(), 3);
        t.pending = t.step(false);
        t.cancel();
        assert_eq!(t.cursor, 2);
        t.pending = t.step(false);
        t.visit("/y");
        assert_eq!(t.step(true), Some(2));
        t.visit("/new");
        assert_eq!(t.step(true), None);
        assert_eq!(t.paths, ["/x", "/y", "/new"]);
    }
    #[test]
    fn saved_preferences_survive_and_old_bookmarks_still_load() {
        let mut b = Browse::default();
        b.places = serde_json::from_value(json!({"bookmarks":["/x"]})).unwrap();
        assert!(b.places.prefs.tree && b.places.prefs.visible(".env"));
        b.places.prefs.tree = false;
        b.places.prefs.show_hidden = false;
        for i in 0..20 {
            b.visit(&format!("/{i}"));
        }
        b.visit("/18");
        let restored: Places =
            serde_json::from_slice(&serde_json::to_vec(&b.places).unwrap()).unwrap();
        assert!(!restored.prefs.tree && !restored.prefs.visible("src/.git/config"));
        assert_eq!(restored.prefs.recent.len(), 12);
        assert_eq!(restored.prefs.recent[0], "/18");
        assert!(restored.bookmarks.contains("/x"));
    }
    #[test]
    fn sort_loaded_siblings_keeps_folders_first_and_unknown_last() {
        let mut prefs = Preferences::default();
        let mut page = json!({"next_offset":4,"entries":[
            {"name":"small","size":1,"mtime":2},{"name":"big","size":2,"mtime":1},
            {"name":"none"},{"name":"dir","directory":true}]});
        prefs.sort = Sort::Size;
        prefs.descending = true;
        prefs.sort_page(&mut page);
        assert_eq!(page["entries"][0]["name"], "dir");
        assert_eq!(page["entries"][1]["name"], "big");
        assert_eq!(page["entries"][3]["name"], "none");
        prefs.sort = Sort::Time;
        prefs.sort_page(&mut page);
        assert_eq!(page["entries"][1]["name"], "small");
        assert_eq!(page["next_offset"], 4);
    }
}
