use super::*;
pub(super) fn version_changed(error: &str) -> bool {
    ["远端文件已变化", "远端文件版本已变更", "目标已变更"]
        .iter()
        .any(|text| error.contains(text))
}

fn export_draft(path: &std::path::Path, text: &str) -> Result<()> {
    use std::io::Write;
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("保存目录不可用")?)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)
        .context("另存失败，请选择未使用的文件名")?;
    Ok(())
}
impl View {
    pub(super) fn save_draft(&mut self, id: &str, cx: &mut Context<Self>) -> Result<()> {
        let m = &self.files.modal;
        ensure!(
            self.dialog == Dialog::File && m.mode == "edit" && !m.hash.is_empty(),
            "没有可用的草稿"
        );
        let mut text = self.fields[0].read(cx).content.to_string();
        if m.crlf {
            text = text.replace('\n', "\r\n");
        }
        if id == "fs-draft-copy" {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.note = "草稿已复制".into();
            return Ok(());
        }
        let save = cx.prompt_for_new_path(
            &dirs::download_dir().unwrap_or_default(),
            Some("BastionTerm-draft.txt"),
        );
        let editor = self.fields[0].entity_id();
        cx.spawn(async move |this, cx| {
            let result: Result<Option<PathBuf>> = async {
                let Some(path) = save.await?? else {
                    return Ok(None);
                };
                if !this.update(cx, |v, _| {
                    v.dialog == Dialog::File
                        && v.fields.first().is_some_and(|f| f.entity_id() == editor)
                })? {
                    return Ok(None);
                }
                cx.background_executor()
                    .spawn(async move {
                        export_draft(&path, &text)?;
                        Ok(Some(path))
                    })
                    .await
            }
            .await;
            let _ = this.update(cx, |v, cx| {
                if v.dialog != Dialog::File
                    || !v.fields.first().is_some_and(|f| f.entity_id() == editor)
                {
                    return;
                }
                v.note = match result {
                    Ok(Some(path)) => format!("草稿已另存到 {}", path.display()),
                    Ok(None) => return,
                    Err(e) => e.to_string(),
                };
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }
    pub(in crate::view) fn file_title(&self) -> &'static str {
        match self.files.modal.mode {
            "remote" => self.remote_file_title(),
            "edit" => "在线编辑",
            "peek" => "快速预览",
            "delete" => "确认删除",
            "mkdir" => "新建目录",
            "create" => "新建文件",
            "move" => "移动到",
            "copy" => "复制到",
            "rename" => "重命名",
            _ => "文件操作",
        }
    }
    pub(in crate::view) fn file_dialog(
        &self,
        mut card: Stateful<Div>,
        w: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let m = &self.files.modal;
        let ok = self.files_ready() && m.origin == self.connection;
        let dirty = self.file_dirty(cx);
        let t = self.theme;
        let row = || div().flex().flex_none().gap(px(7.)).items_center();
        let apply = |label, enabled| self.btn("fs-apply", label, "primary", enabled, cx);
        let paths = self.files.paths();
        card = card.gap(px(12.)).child(
            self.label(
                if paths.len() > 1 && m.mode != "peek" {
                    format!("已选择 {} 项", paths.len())
                } else {
                    m.path.clone()
                },
                "secondary",
                12.,
            )
            .font_family(mono())
            .truncate()
            .flex_none(),
        );
        if m.origin != self.connection || self.state["state"] == "disconnected" {
            card = card.child(self.label("原 SSH 连接已断开，不能再写入。", "danger", 12.));
        }
        if !self.note.is_empty() {
            card = card.child(self.label(self.note.clone(), "amber", 12.).flex_none());
        }
        if m.mode == "peek" {
            return self.quick_card(card, w, cx);
        }
        if self.files.busy {
            return card.child(self.label("正在等待远端完成…", "muted", 12.));
        }
        if m.mode == "remote" {
            return self.remote_file_card(card, w, cx);
        }
        if m.mode == "options" {
            let one = paths.len() == 1;
            let selected = !paths.is_empty();
            let item = self
                .files
                .browser
                .chosen
                .first()
                .and_then(|&i| self.files.entries().get(i))
                .filter(|e| {
                    one && e["link"] != true && (e["directory"] == true || e["file"] == true)
                });
            if one {
                let hint = if self.can_fill_remote_path() {
                    "填入后按回车才会执行。"
                } else {
                    "接管终端并回到空闲提示符后，可填入路径或 cd。"
                };
                card = card.child(self.label(hint, "muted", 12.));
            }
            return card.child(
                div().flex().flex_wrap().gap(px(7.)).children(
                    [
                        ("fs-preview", "预览 · 空格", self.preview_path().is_some()),
                        ("fs-open", "打开 / 编辑", one),
                        ("fs-download", "下载", selected),
                        ("fs-name", "复制文件名", selected),
                        ("fs-path", "复制路径", selected),
                        ("fs-quoted", "复制带引号路径", selected),
                        ("fs-fill", "填入路径", one && self.can_fill_remote_path()),
                        ("fs-cd", "填入 cd", one && self.can_fill_remote_path()),
                        ("fs-create", "新建文件", true),
                        ("fs-mkdir", "新建目录", true),
                        ("fs-rename", "重命名", one),
                        ("fs-copy", "复制到", one),
                        ("fs-move", "移动到", one),
                        ("fs-remote-mode", "权限与属主", item.is_some()),
                        ("fs-remote-pack", "压缩", item.is_some()),
                        (
                            "fs-remote-unpack",
                            "解压",
                            item.is_some_and(|e| e["file"] == true),
                        ),
                        ("fs-delete", "删除", selected),
                    ]
                    .map(|(id, label, enabled)| {
                        self.btn(
                            id,
                            label,
                            if id == "fs-delete" { "danger" } else { "" },
                            enabled
                                && (ok
                                    || (m.origin == self.connection
                                        && matches!(
                                            id,
                                            "fs-path" | "fs-quoted" | "fs-name" | "fs-preview"
                                        ))),
                            cx,
                        )
                        .w(px(132.))
                        .h(px(34.))
                    }),
                ),
            );
        }
        if m.mode == "delete" {
            return card
                .child(self.label("将永久删除以下项目，目录中的内容也会删除。", "danger", 13.))
                .child(
                    div()
                        .id("delete-preview")
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .children(paths.iter().map(|p| self.label(p.clone(), "text", 12.))),
                )
                .child(row().justify_end().child(self.btn(
                    "fs-apply",
                    "确认删除",
                    "danger",
                    ok && !paths.is_empty(),
                    cx,
                )));
        }
        if m.mode != "edit" {
            return card.child(
                row()
                    .child(self.file_input(&self.fields[0]))
                    .child(apply("确认", ok)),
            );
        }
        if m.hash.is_empty() {
            return card;
        }
        card = card.w(px(940.));
        let back = self.btn("fs-back", "返回编辑", "", true, cx);
        if m.discard {
            return card.child(
                row()
                    .child(self.label("存在未保存的修改", "amber", 13.).flex_1())
                    .child(back)
                    .child(self.btn("fs-discard", "放弃修改", "danger", true, cx)),
            );
        }
        if m.restore {
            return card
                .child(self.label(
                    "恢复上次保存前的内容，并为当前远端版本创建备份。",
                    "text",
                    13.,
                ))
                .child(
                    row()
                        .justify_end()
                        .child(back)
                        .child(apply("确认还原", ok && !dirty)),
                );
        }
        let height = px((f32::from(w.viewport_size().height) * 0.9 - 256.).clamp(140., 680.));
        let draft_buttons = |r: Div| {
            r.child(self.btn("fs-draft-copy", "复制草稿", "", true, cx))
                .child(self.btn("fs-draft-save", "另存到本机", "", true, cx))
        };
        if m.preview {
            let after = self.fields[0].read(cx).content.as_ref();
            let mut footer = row().justify_end().child(back);
            let (caption, diff) = if let Some(remote) = &m.conflict {
                footer = draft_buttons(footer);
                let diff = match remote {
                    Ok(text) => {
                        let remote_text = if m.crlf {
                            text.replace("\r\n", "\n")
                        } else {
                            text.clone()
                        };
                        let mut rows = changed_lines(&remote_text, after);
                        if rows.is_empty() {
                            rows.push(("muted", "可见文本相同，文件版本或换行形式已变化。".into()));
                        }
                        rows
                    }
                    Err(e) => vec![("amber", format!("无法读取最新版本 · {e}"))],
                };
                ("远端已变化，已阻止覆盖    − 最新远端    + 本地草稿", diff)
            } else {
                footer = footer.child(apply("确认保存", ok && dirty));
                (
                    "保存前对比    − 原内容    + 修改后    ·    保存时自动备份",
                    changed_lines(&m.original, after),
                )
            };
            return card
                .child(self.label(caption, "secondary", 12.))
                .child(
                    div()
                        .id("changes")
                        .h(height)
                        .flex_none()
                        .overflow_y_scroll()
                        .bg(rgb(t.color("input-bg")))
                        .font_family(mono())
                        .py(px(8.))
                        .children(diff.into_iter().map(|(color, line)| {
                            self.label(line, color, 12.).px(px(9.)).line_height(px(19.))
                        })),
                )
                .child(footer);
        }
        card.child(
            row()
                .child(self.file_input(&self.fields[1]))
                .child(self.btn("fs-find", "查找下一个", "", true, cx))
                .child(self.file_input(&self.fields[2]))
                .child(self.btn("fs-replace", "全部替换", "", true, cx)),
        )
        .child(
            div()
                .h(height)
                .flex_none()
                .bg(rgb(t.color("input-bg")))
                .border_1()
                .border_color(rgb(t.color("border")))
                .rounded(px(5.))
                .overflow_hidden()
                .child(self.fields[0].clone()),
        )
        .child(
            row()
                .child(
                    self.label(
                        format!(
                            "UTF-8   ·   {}   ·   {}",
                            if m.crlf { "CRLF" } else { "LF" },
                            if dirty { "已修改" } else { "无改动" }
                        ),
                        "muted",
                        12.,
                    )
                    .flex_1(),
                )
                .when(dirty || m.conflict.is_some(), draft_buttons)
                .when(m.conflict.is_some(), |r| {
                    r.child(self.btn("fs-diff", "查看冲突", "", true, cx))
                })
                .when(m.conflict.is_none(), |r| {
                    r.child(self.btn(
                        "fs-restore",
                        "还原上次备份",
                        "",
                        ok && !dirty && self.files.browser.places.backups.contains_key(&m.path),
                        cx,
                    ))
                    .child(apply("对比并保存", ok && dirty))
                }),
        )
    }
}

fn changed_lines(before: &str, after: &str) -> Vec<(&'static str, String)> {
    let mut rows = vec![];
    let mut old = before.split('\n');
    let mut new = after.split('\n');
    for i in 1.. {
        match (old.next(), new.next()) {
            (None, None) => break,
            (a, b) if a == b => continue,
            (a, b) => {
                if let Some(text) = a {
                    rows.push(("danger", format!("{i:>5}  − {text}")));
                }
                if let Some(text) = b {
                    rows.push(("green", format!("{i:>5}  + {text}")));
                }
                if rows.len() >= 400 {
                    rows.push(("muted", "仅预览前 400 行差异，复制和另存包含全文".into()));
                    break;
                }
            }
        }
    }
    rows
}
#[cfg(test)]
mod tests {
    use super::{changed_lines, export_draft, version_changed};
    #[test]
    fn conflicting_version_does_not_override_an_existing_local_file() {
        assert!(version_changed("远端文件已变化，请重新打开后再保存"));
        assert!(!version_changed("连接已变化"));
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("draft");
        export_draft(&path, "草稿\r\n").unwrap();
        assert!(export_draft(&path, "覆盖").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "草稿\r\n");
    }
    #[test]
    fn preview_includes_final_newline_and_unicode_edits() {
        assert!(changed_lines("x\n", "x\n").is_empty());
        assert_eq!(changed_lines("甲\n", "乙\n").len(), 2);
        assert_eq!(changed_lines("x", "x\n").len(), 1);
    }
}
