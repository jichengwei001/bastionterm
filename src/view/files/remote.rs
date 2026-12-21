use super::*;

#[derive(Default)]
pub(super) struct Remote {
    op: &'static str,
    format: &'static str,
    recursive: bool,
    directory: bool,
    current: Value,
    plan: Value,
    previous: Value,
}

const FORMATS: [(&str, &str); 4] = [
    ("tgz", "tar.gz"),
    ("tar", "tar"),
    ("zip", "zip"),
    ("gz", "gz"),
];

fn detect_format(path: &str) -> &'static str {
    let name = path.to_ascii_lowercase();
    FORMATS
        .iter()
        .find(|(_, ext)| name.ends_with(&format!(".{ext}")))
        .map_or("tgz", |x| x.0)
}

fn proposed(path: &str, op: &str, format: &str) -> String {
    let suffix = FORMATS
        .iter()
        .find(|x| x.0 == format)
        .map_or("tar.gz", |x| x.1);
    if op == "pack" {
        return format!("{path}.{suffix}");
    }
    let lower = path.to_ascii_lowercase();
    let dot = format!(".{suffix}");
    let stripped = lower.strip_suffix(&dot).or_else(|| {
        (format == "tgz")
            .then(|| lower.strip_suffix(".tgz"))
            .flatten()
    });
    if let Some(short) = stripped {
        let p = &path[..short.len()];
        if !p.ends_with('/') && !matches!(p.rsplit('/').next(), Some("." | "..")) {
            return p.into();
        }
    }
    format!("{path}.out")
}

impl View {
    pub(super) fn remote_file_title(&self) -> &'static str {
        match self.files.modal.remote.op {
            "pack" => "压缩文件",
            "unpack" => "解压文件",
            _ => "权限与属主",
        }
    }
    fn remote_args(&self, cx: &Context<Self>) -> Value {
        let m = &self.files.modal;
        let r = &m.remote;
        let value = |i: usize| self.fields[i].read(cx).content.to_string();
        let mut args = json!({"session_id":self.selected,"connection_id":m.origin,"path":m.path});
        if r.op == "mode" {
            args["mode"] = json!(value(0).trim());
            args["owner"] = json!(value(1).trim());
            args["group"] = json!(value(2).trim());
            args["recursive"] = json!(r.recursive);
        } else {
            args["operation"] = json!(r.op);
            args["format"] = json!(r.format);
            args["destination"] = json!(value(0));
        }
        args
    }

    pub(super) fn remote_file_click(
        &mut self,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(self.files_ready(), "请等待当前终端空闲");
        let action = id.trim_start_matches("fs-remote-");
        if matches!(action, "mode" | "pack" | "unpack") {
            let entry = self
                .files
                .browser
                .chosen
                .first()
                .and_then(|&i| self.files.entries().get(i))
                .filter(|e| {
                    self.files.browser.chosen.len() == 1
                        && e["link"] != true
                        && (e["directory"] == true || e["file"] == true)
                })
                .context("请单选一个普通文件或目录")?;
            let directory = entry["directory"] == true;
            ensure!(action != "unpack" || !directory, "请选择一个压缩包");
            self.file_modal("remote", w, cx);
            let m = &mut self.files.modal;
            let op = match action {
                "pack" => "pack",
                "unpack" => "unpack",
                _ => "mode",
            };
            let format = if op == "unpack" {
                detect_format(&m.path)
            } else {
                "tgz"
            };
            m.remote = Remote {
                op,
                format,
                directory,
                ..Default::default()
            };
            let fields = if op == "mode" {
                vec![
                    (String::new(), "如 640"),
                    (String::new(), "用户名或 UID"),
                    (String::new(), "组名或 GID"),
                ]
            } else {
                vec![(proposed(&m.path, op, format), "目标绝对路径")]
            };
            for (value, hint) in fields {
                let input = cx.new(|cx| TextInput::new("search", value, hint, cx));
                cx.observe(&input, |_, _, cx| cx.notify()).detach();
                self.fields.push(input);
            }
            w.focus(&self.fields[0].focus_handle(cx));
            if op == "mode" {
                self.remote_request(false, cx)?;
            }
            return Ok(());
        }
        ensure!(
            self.dialog == Dialog::File
                && self.files.modal.mode == "remote"
                && self.files.modal.origin == self.connection,
            "目标已变，请重新选择文件"
        );
        self.note.clear();
        let m = &mut self.files.modal;
        let r = &mut m.remote;
        match action {
            "recursive" if r.op == "mode" && r.directory => r.recursive = !r.recursive,
            "preview" | "confirm" => return self.remote_request(action == "confirm", cx),
            s if s.starts_with("format-") && r.op != "mode" => {
                let (fmt, _) = FORMATS
                    .into_iter()
                    .find(|x| x.0 == &s[7..])
                    .context("格式无效")?;
                ensure!(!(fmt == "gz" && r.directory), "gzip 仅支持单文件");
                if self.fields[0].read(cx).content.as_ref() == proposed(&m.path, r.op, r.format) {
                    let next = proposed(&m.path, r.op, fmt);
                    self.fields[0].update(cx, |f, cx| f.load_value(next, true, cx));
                }
                r.format = fmt;
            }
            _ => anyhow::bail!("操作已失效，请重新选择文件"),
        }
        Ok(())
    }

    fn remote_request(&mut self, commit: bool, cx: &mut Context<Self>) -> Result<()> {
        let base = self.remote_args(cx);
        let mut args = base.clone();
        let r = &mut self.files.modal.remote;
        if commit {
            let fingerprint = str_at(&r.plan, "fingerprint");
            ensure!(
                r.previous == base && !fingerprint.is_empty() && r.plan["conflict"] == false,
                "输入已变更或目标有冲突，请重新预览"
            );
            args["fingerprint"] = json!(fingerprint);
        }
        r.plan = Value::Null;
        let op = if r.op == "mode" {
            "file-permissions"
        } else {
            "file-archive"
        };
        let generation = self.terminal_generation;
        let client = self.endpoint.clone();
        let editor = self.fields[0].entity_id();
        self.files.busy = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.action(op, &args) })
                .await;
            let _ = this.update(cx, |v, cx| {
                if generation != v.terminal_generation
                    || v.connection != base["connection_id"]
                    || v.state["state"] == "disconnected"
                {
                    return;
                }
                v.files.busy = false;
                if commit {
                    // Failed recursive changes can still have modified some children.
                    v.invalidate_changed(
                        op,
                        &[str_at(&base, "path").into()],
                        str_at(&base, "destination"),
                    );
                }
                cx.notify();
                if v.dialog != Dialog::File
                    || v.files.modal.mode != "remote"
                    || !v
                        .fields
                        .first()
                        .is_some_and(|input| input.entity_id() == editor)
                {
                    return;
                }
                match result {
                    Err(error) => v.note = error.to_string(),
                    Ok(_) if commit => v.close_dialog(),
                    Ok(plan) => {
                        let r = &mut v.files.modal.remote;
                        if r.op == "mode" {
                            r.current = json!([plan["mode"], plan["owner"], plan["group"]]);
                        }
                        r.previous = base;
                        r.plan = plan;
                    }
                }
            });
        })
        .detach();
        Ok(())
    }

    pub(super) fn remote_file_card(
        &self,
        mut card: Stateful<Div>,
        _: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let m = &self.files.modal;
        let r = &m.remote;
        let args = self.remote_args(cx);
        let ready = self.files_ready() && m.origin == self.connection;
        let same = r.previous == args && !str_at(&r.plan, "fingerprint").is_empty();
        let conflict = r.plan["conflict"] == true;
        let row = || div().flex().flex_none().gap(px(7.)).items_center();
        let permission = r.op == "mode";
        let changed = !permission
            || ["mode", "owner", "group"]
                .iter()
                .any(|k| !str_at(&args, k).is_empty());
        if permission {
            if r.current.is_array() {
                card = card.child(self.label(
                    format!(
                        "当前权限 {}    属主 {}    组 {}",
                        r.current[0].as_str().unwrap_or(""),
                        r.current[1].as_str().unwrap_or(""),
                        r.current[2].as_str().unwrap_or("")
                    ),
                    "secondary",
                    13.,
                ));
            }
            let mut fields = row();
            for (i, label) in ["权限（八进制）", "属主", "组"].into_iter().enumerate() {
                fields = fields.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(self.label(label, "muted", 12.))
                        .child(row().child(self.file_input(&self.fields[i]))),
                );
            }
            card = card.child(fields).child(self.label(
                "留空保持不变。使用当前账号权限，失败时已完成的修改不会回滚。",
                "muted",
                12.,
            ));
            if r.directory {
                card = card.child(
                    row()
                        .child(self.btn(
                            "fs-remote-recursive",
                            if r.recursive {
                                "递归已开启"
                            } else {
                                "递归已关闭"
                            },
                            if r.recursive { "release" } else { "" },
                            ready,
                            cx,
                        ))
                        .child(self.label(
                            if r.recursive {
                                "应用到目录及其内容，跳过符号链接"
                            } else {
                                "仅修改所选目录"
                            },
                            if r.recursive { "amber" } else { "muted" },
                            12.,
                        )),
                );
            }
        } else {
            let mut formats = row();
            for (fmt, ext) in FORMATS {
                formats = formats.child(self.btn(
                    format!("fs-remote-format-{fmt}"),
                    ext,
                    if fmt == r.format { "primary" } else { "" },
                    ready && !(r.directory && fmt == "gz"),
                    cx,
                ));
            }
            let target = if r.op == "unpack" && r.format != "gz" {
                "新目录"
            } else {
                "新文件"
            };
            card = card
                .child(formats)
                .child(
                    row()
                        .child(self.label(target, "secondary", 13.))
                        .child(self.file_input(&self.fields[0])),
                )
                .child(self.label(
                    "仅写入新目标，最多 512 项、64 MiB。解压仅保留普通文件和目录。",
                    "muted",
                    12.,
                ));
        }
        if same && (!permission || changed || r.recursive) {
            let entries = items(&r.plan["entries"]);
            let skipped = r.plan["skipped"].as_u64().unwrap_or(0);
            let mut info = format!("范围共 {} 项", entries.len());
            if skipped != 0 {
                info.push_str(&format!(" · 跳过 {skipped} 个链接"));
            }
            if !permission {
                info.push_str(if conflict {
                    " · 目标已存在，请更改路径"
                } else {
                    " · 目标可用（不会覆盖）"
                });
                card = card.child(
                    self.label(
                        format!("目标  {}", str_at(&args, "destination")),
                        "secondary",
                        12.,
                    )
                    .font_family(mono()),
                );
            }
            card = card
                .child(self.label(info, if conflict { "danger" } else { "secondary" }, 13.))
                .child(
                    div()
                        .id("remote-preview")
                        .min_h(px(28.))
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .children(entries.iter().filter_map(Value::as_str).map(|s| {
                            self.label(s.to_owned(), "secondary", 12.)
                                .font_family(mono())
                        })),
                );
        }
        card.child(
            row()
                .justify_end()
                .child(self.btn("dismiss", "取消", "", true, cx))
                .child(self.btn("fs-remote-preview", "预览范围", "", ready, cx))
                .child(self.btn(
                    "fs-remote-confirm",
                    match r.op {
                        "pack" => "确认压缩",
                        "unpack" => "确认解压",
                        _ => "确认修改",
                    },
                    "primary",
                    ready && same && changed && !conflict,
                    cx,
                )),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{detect_format, proposed};
    #[test]
    fn archive_target_defaults() {
        for (p, fmt, out) in [
            ("/包.TAR.GZ", "tgz", "/包"),
            ("/data.tgz", "tgz", "/data"),
            ("/.zip", "zip", "/.zip.out"),
            ("/a.ZIP", "zip", "/a"),
            ("/logs.gz", "gz", "/logs"),
            ("/logs.tar", "tar", "/logs"),
        ] {
            assert_eq!(detect_format(p), fmt);
            assert_eq!(proposed(p, "unpack", fmt), out);
        }
        assert_eq!(proposed("/a", "pack", "tgz"), "/a.tar.gz");
    }
}
