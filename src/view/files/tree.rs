// A lazy projection of listings from a single SSH connection. No filesystem
// traversal here: only paths the user opens and the path to the shell are read.
use super::*;

#[derive(Default)]
pub(super) struct Tree {
    hide_dotfiles: bool,
    // A direct link or upload can reveal one dotfile until the next listing.
    pub(super) reveal_hidden: Option<String>,
    pub(super) pages: BTreeMap<String, Value>,
    open: BTreeSet<String>,
    errors: BTreeMap<String, String>,
    pub(super) rows: Vec<Value>,
    pub(super) pending: Option<String>,
}

pub(super) fn parent(path: &str) -> &str {
    path.rsplit_once('/')
        .map(|(p, _)| p)
        .filter(|p| !p.is_empty())
        .unwrap_or("/")
}

pub(super) fn selectable(e: &Value) -> bool {
    e["hint"].is_null() && e["bridge"] != true
}

pub(super) fn merge_page(mut page: Value, old: Option<&Value>) -> Value {
    if let Some(old) = old.filter(|old| old["path"] == page["path"]) {
        // A new item can shift a page boundary between two requests.
        let mut names = HashSet::new();
        let mut entries = items(&old["entries"])
            .iter()
            .chain(items(&page["entries"]))
            .filter(|e| names.insert(str_at(e, "name")))
            .cloned()
            .collect::<Vec<_>>();
        entries.sort_by_cached_key(|e| (e["directory"] != true, str_at(e, "name").to_lowercase()));
        page["entries"] = Value::Array(entries);
    }
    page
}

impl Tree {
    pub(super) fn expanded(&self, path: &str) -> bool {
        path == "/" || self.open.contains(path)
    }
    pub(super) fn reveal(&mut self, path: &str) {
        for (_, dir) in crumbs(path) {
            if dir == path {
                self.errors.remove(&dir);
            }
            if dir != "/" {
                self.open.insert(dir);
            }
        }
    }
    pub(super) fn collapse(&mut self, path: &str) {
        if path == "/" {
            self.open.clear();
        } else {
            self.open.remove(path);
        }
    }
    pub(super) fn retry_errors(&mut self) {
        self.errors.clear();
    }
    pub(super) fn drop_children(&mut self, dir: &str) {
        let prefix = child(dir, "");
        self.pages.retain(|p, _| !p.starts_with(&prefix));
        self.errors.retain(|p, _| !p.starts_with(&prefix));
    }
    pub(super) fn invalidate(&mut self, path: &str) {
        self.pages.remove(path);
        self.errors.remove(path);
    }
    pub(super) fn forget(&mut self, path: &str) {
        let prefix = format!("{path}/");
        let keep = |p: &String| p != path && !p.starts_with(&prefix);
        self.pages.retain(|p, _| keep(p));
        self.errors.retain(|p, _| keep(p));
        self.open.retain(keep);
    }
    pub(super) fn received(&mut self, page: Value) {
        let dir = str_at(&page, "path").to_owned();
        self.errors.remove(&dir);
        self.pages.insert(dir, page);
    }
    pub(super) fn failed(&mut self, path: String, message: String) {
        self.errors.insert(path, message);
    }

    pub(super) fn rebuild(&mut self, active: &str) {
        self.rows.clear();
        self.pending = None;
        if active.is_empty() {
            return;
        }
        // Carry the known path through unlistable, loading or paginated parents.
        // These placeholder ancestors must never become destructive selections.
        let mut bridges = BTreeMap::new();
        for (name, path) in crumbs(active).into_iter().skip(1) {
            bridges.insert(parent(&path).to_owned(), name);
        }
        let mut stack = vec![(String::from("/"), 0, Value::Null)];
        while let Some((path, depth, mut entry)) = stack.pop() {
            if !entry.is_null() {
                let descend = entry["directory"] == true && self.expanded(&path);
                entry["absolute"] = json!(path);
                entry["level"] = json!(depth - 1);
                self.rows.push(entry);
                if !descend {
                    continue;
                }
            }
            let page = self.pages.get(&path);
            let error = self.errors.get(&path);
            let rows = page.map(|p| items(&p["entries"])).unwrap_or_default();
            let missing = bridges
                .get(&path)
                .filter(|name| !rows.iter().any(|e| str_at(e, "name") == name.as_str()));
            if let Some(message) = error {
                stack.push((
                    path.clone(),
                    depth + 1,
                    json!({"hint":"retry","name":"读取失败，点击重试","message":message}),
                ));
            } else if page.is_none() {
                self.pending.get_or_insert_with(|| path.clone());
                if missing.is_none() {
                    stack.push((
                        path.clone(),
                        depth + 1,
                        json!({"hint":"loading","name":"读取目录…"}),
                    ));
                }
            } else if let Some(next) = page.and_then(|p| p["next_offset"].as_u64()) {
                stack.push((
                    path.clone(),
                    depth + 1,
                    json!({"hint":"more","name":"继续加载…","offset":next}),
                ));
            } else if rows.is_empty() && missing.is_none() {
                stack.push((
                    path.clone(),
                    depth + 1,
                    json!({"hint":"empty","name":"空目录"}),
                ));
            }
            for e in rows.iter().rev() {
                let name = str_at(e, "name");
                let absolute = child(&path, name);
                if self.hide_dotfiles
                    && name.starts_with('.')
                    && bridges.get(&path).is_none_or(|n| n != name)
                    && self.reveal_hidden.as_ref() != Some(&absolute)
                {
                    continue;
                }
                stack.push((absolute, depth + 1, e.clone()));
            }
            if let Some(name) = missing {
                stack.push((
                    child(&path, name),
                    depth + 1,
                    json!({"name":name,"directory":true,"bridge":true}),
                ));
            }
        }
    }
}

impl Browse {
    pub(super) fn clear_selection(&mut self) {
        self.chosen.clear();
        self.anchor = None;
        self.last_click = None;
    }

    pub(super) fn redraw_tree(&mut self, locate: bool) {
        let path = str_at(&self.listing, "path");
        let selected = self
            .chosen
            .iter()
            .filter_map(|i| self.tree.rows.get(*i))
            .map(|e| str_at(e, "absolute").to_owned())
            .collect::<HashSet<_>>();
        let anchor = self
            .anchor
            .and_then(|i| self.tree.rows.get(i))
            .map(|e| str_at(e, "absolute").to_owned());
        self.tree.hide_dotfiles = !self.places.prefs.show_hidden;
        self.tree.rebuild(path);
        self.anchor = None;
        self.last_click = None;
        self.chosen.clear();
        if locate && path == "/" {
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        for (i, e) in self.tree.rows.iter().enumerate() {
            let p = str_at(e, "absolute");
            if e["hint"].is_null() && locate && p == path {
                self.scroll
                    .scroll_to_item_strict_with_offset(i, ScrollStrategy::Top, 4);
            }
            if !selectable(e) {
                continue;
            }
            if selected.contains(p) {
                self.chosen.insert(i);
                if locate && selected.len() == 1 {
                    self.scroll.scroll_to_item(i, ScrollStrategy::Center);
                }
            }
            if anchor.as_deref() == Some(p) {
                self.anchor = Some(i);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BTreeSet, Browse, Tree, Value, json, merge_page, selectable, str_at};
    fn page(path: &str, dirs: &[&str], files: &[&str]) -> Value {
        let entries = dirs
            .iter()
            .map(|n| json!({"name":n,"directory":true}))
            .chain(files.iter().map(|n| json!({"name":n,"file":true})))
            .collect::<Vec<_>>();
        json!({"path":path,"entries":entries})
    }
    fn paths(t: &Tree) -> Vec<&str> {
        t.rows.iter().map(|e| str_at(e, "absolute")).collect()
    }
    #[test]
    fn hidden_filter_keeps_cwd_and_explicitly_located_dotfile() {
        let mut b = Browse::default();
        b.places.prefs.show_hidden = false;
        b.listing = page("/.config", &[], &[".env", ".other", "visible"]);
        b.tree.received(page("/", &[".config", ".hidden"], &[]));
        b.tree.received(b.listing.clone());
        b.tree.reveal("/.config");
        b.redraw_tree(true);
        assert_eq!(paths(&b.tree), ["/.config", "/.config/visible"]);
        b.tree.reveal_hidden = Some("/.config/.env".to_owned());
        b.redraw_tree(true);
        assert_eq!(
            paths(&b.tree),
            ["/.config", "/.config/.env", "/.config/visible"]
        );
    }
    #[test]
    fn multiple_branches_keep_the_selected_file_by_path() {
        let mut b = Browse::default();
        b.listing = page("/b", &[], &["file"]);
        b.tree.received(page("/", &["a", "b"], &[]));
        b.tree.received(page("/a", &[], &["file"]));
        b.tree.received(b.listing.clone());
        b.tree.reveal("/a");
        b.tree.reveal("/b");
        b.redraw_tree(true);
        assert_eq!(paths(&b.tree), ["/a", "/a/file", "/b", "/b/file"]);
        b.chosen.extend([1, 3]);
        b.anchor = Some(3);
        b.tree.collapse("/a");
        b.redraw_tree(false);
        assert_eq!(b.chosen, BTreeSet::from([2]));
        assert_eq!(b.anchor, Some(2));
        assert_eq!(paths(&b.tree)[2], "/b/file");
        b.tree.collapse("/");
        b.redraw_tree(false);
        assert_eq!(paths(&b.tree), ["/a", "/b"]);
        assert!(b.chosen.is_empty());
    }
    #[test]
    fn follow_through_inaccessible_or_paginated_parents() {
        let mut t = Tree::default();
        let cwd = "/work/子 目录";
        t.received(page(cwd, &[], &[".env"]));
        t.reveal(cwd);
        t.rebuild(cwd);
        assert_eq!(t.pending.as_deref(), Some("/"));
        assert_eq!(paths(&t), ["/work", cwd, "/work/子 目录/.env"]);
        assert!(!selectable(&t.rows[0]));
        t.failed("/".into(), "denied".into());
        t.rebuild(cwd);
        assert_eq!(t.pending.as_deref(), Some("/work"));
        let mut p = page("/work", &["a"], &[]);
        p["next_offset"] = json!(1);
        t.received(p);
        t.rebuild(cwd);
        assert!(t.pending.is_none());
        assert_eq!(
            t.rows.iter().find(|e| e["hint"] == "more").unwrap()["absolute"],
            "/work"
        );
        let next = merge_page(page("/work", &["a", "子 目录"], &[]), t.pages.get("/work"));
        t.received(next);
        t.rebuild(cwd);
        assert_eq!(
            paths(&t),
            ["/work", "/work/a", cwd, "/work/子 目录/.env", "/"]
        );
        assert!(selectable(&t.rows[2]));
        assert_eq!(t.rows[3]["level"], 2);
        t.reveal(cwd);
        t.rebuild(cwd);
        assert!(t.pending.is_none());
        t.retry_errors();
        t.rebuild(cwd);
        assert_eq!(t.pending.as_deref(), Some("/"));
    }
    #[test]
    fn forgetting_a_moved_folder_keeps_its_sibling() {
        let mut t = Tree::default();
        for dir in ["/a", "/a/sub", "/ab"] {
            t.reveal(dir);
            t.received(page(dir, &[], &[]));
        }
        t.forget("/a");
        assert!(t.expanded("/ab") && !t.expanded("/a/sub"));
        assert_eq!(t.pages.len(), 1);
    }
}
