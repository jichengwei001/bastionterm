use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    fs::File,
    io::{Read, Write},
};

#[derive(Default)]
pub(super) struct Panel {
    pub open: bool,
    listing: Value,
    busy: bool,
    note: String,
}
fn child(directory: &str, name: &str) -> String {
    format!("{}/{}", directory.trim_end_matches('/'), name)
}
fn transfer(client: Endpoint, mut args: Value, path: PathBuf, upload: bool) -> Result<()> {
    if upload {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("文件名不是 UTF-8")?;
        args["path"] = json!(child(str_at(&args, "path"), name));
    }
    let begin = client.action(
        if upload {
            "file-upload"
        } else {
            "file-download"
        },
        &args,
    )?;
    args["id"] = begin["id"].clone();
    let result = (|| -> Result<()> {
        if upload {
            let mut file = File::open(path)?;
            let mut buffer = vec![0; 128 * 1024];
            loop {
                let n = file.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                args["data"] = json!(STANDARD.encode(&buffer[..n]));
                client.action("file-write", &args)?;
            }
            client.action("file-finish", &args)?;
        } else {
            let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("保存位置无效")?)?;
            loop {
                let part = client.action("file-read", &args)?;
                if part["eof"] == true {
                    break;
                }
                temp.write_all(
                    &STANDARD.decode(part["data"].as_str().context("无效的文件分块")?)?,
                )?;
            }
            temp.as_file().sync_all()?;
            temp.persist(&path)?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = client.action("file-abort", &args);
    }
    result
}

impl View {
    pub(super) fn files_reset(&mut self) {
        self.files = Panel {
            open: self.files.open,
            ..Default::default()
        };
    }
    pub(super) fn file_list(&mut self, path: String, cx: &mut Context<Self>) {
        if self.connection.is_null() || self.files.busy {
            return;
        }
        let generation = self.terminal_generation;
        let conn = self.connection.clone();
        let args = json!({"session_id":self.selected,"connection_id":conn,"path":path});
        let client = self.endpoint.clone();
        self.files.busy = true;
        self.files.note = "正在读取目录…".into();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.action("file-list", &args) })
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.terminal_generation != generation || v.connection != conn {
                    return;
                }
                v.files.busy = false;
                match result {
                    Ok(list) => {
                        v.files.listing = list;
                        v.files.note.clear();
                    }
                    Err(e) => v.files.note = e.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn pick_file(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        if self.files.busy || self.files.listing.is_null() {
            return;
        }
        let upload = name.is_none();
        let dir = str_at(&self.files.listing, "path").to_owned();
        let remote = name
            .as_ref()
            .map_or_else(|| dir.clone(), |name| child(&dir, name));
        let conn = self.connection.clone();
        let args = json!({"session_id":self.selected,"connection_id":conn,"path":remote});
        let generation = self.terminal_generation;
        let client = self.endpoint.clone();
        let open = upload.then(|| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("上传文件".into()),
            })
        });
        let save = name.as_ref().map(|n| {
            let suggested = if n.contains(['\\', ':']) {
                "download"
            } else {
                n.as_str()
            };
            cx.prompt_for_new_path(&dirs::download_dir().unwrap_or_default(), Some(suggested))
        });
        self.files.busy = true;
        self.files.note = if upload {
            "正在上传…"
        } else {
            "正在下载…"
        }
        .into();
        cx.spawn(async move |this, cx| {
            let result: Result<Option<()>> = async {
                let chosen = if let Some(open) = open {
                    open.await??.and_then(|paths| paths.into_iter().next())
                } else {
                    save.unwrap().await??
                };
                let Some(path) = chosen else { return Ok(None) };
                if !this.update(cx, |v, _| {
                    v.terminal_generation == generation && v.connection == conn
                })? {
                    return Ok(None);
                }
                cx.background_executor()
                    .spawn(async move { transfer(client, args, path, upload) })
                    .await?;
                Ok(Some(()))
            }
            .await;
            let _ = this.update(cx, |v, cx| {
                if generation != v.terminal_generation || v.connection != conn {
                    return;
                }
                v.files.busy = false;
                match result {
                    Ok(Some(())) if upload => v.file_list(dir, cx),
                    Ok(Some(())) => v.files.note = "下载完成".into(),
                    Ok(None) => v.files.note.clear(),
                    Err(e) => v.files.note = e.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn files_pane(&self, width: f32, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let mut pane = div()
            .w(px(width))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(t.color("panel")))
            .border_r_1()
            .border_color(rgb(t.color("border")));
        if !self.files.open {
            return pane.child(
                self.btn("files", "", "bare", true, cx)
                    .w(px(width))
                    .h(px(52.))
                    .px_0()
                    .flex_col()
                    .child("▸")
                    .child(self.label("文件", "secondary", 11.)),
            );
        }
        let dir = str_at(&self.files.listing, "path");
        let ready =
            !self.connection.is_null() && self.state["state"] != "disconnected" && !self.files.busy;
        let mut list = div()
            .id("remote-entries")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        for (i, entry) in items(&self.files.listing["entries"]).iter().enumerate() {
            let name = str_at(entry, "name");
            let is_dir = entry["directory"] == true;
            let enabled = ready && (is_dir || entry["file"] == true);
            let label = if is_dir {
                format!("▸  {name}/")
            } else {
                format!("↓  {name}")
            };
            list = list.child(
                self.btn(format!("entry-{i}"), label, "bare", enabled, cx)
                    .w_full()
                    .justify_start()
                    .overflow_hidden(),
            );
        }
        pane = pane
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(8.))
                    .child(self.label("远端文件", "text", 13.))
                    .child(self.btn("files", "◂", "bare", true, cx)),
            )
            .child(div().px(px(8.)).overflow_hidden().child(self.label(
                if dir.is_empty() {
                    "SFTP".to_string()
                } else {
                    dir.to_string()
                },
                "secondary",
                11.,
            )))
            .child(
                div()
                    .flex()
                    .child(self.btn(
                        "up-dir",
                        "上一级",
                        "bare",
                        ready && !dir.is_empty() && dir != "/",
                        cx,
                    ))
                    .child(self.btn("refresh-dir", "刷新", "bare", ready, cx))
                    .child(self.btn("upload-file", "上传", "bare", ready && !dir.is_empty(), cx)),
            )
            .child(list);
        if !self.files.note.is_empty() {
            pane = pane.child(div().px(px(8.)).py(px(6.)).child(self.files.note.clone()));
        }
        pane
    }
    pub(super) fn file_click(&mut self, id: &str, cx: &mut Context<Self>) {
        let dir = str_at(&self.files.listing, "path");
        match id {
            "files" => {
                self.files.open = !self.files.open;
                if self.files.open && self.files.listing.is_null() {
                    self.file_list(".".into(), cx);
                }
            }
            "refresh-dir" => self.file_list(
                if dir.is_empty() {
                    ".".into()
                } else {
                    dir.into()
                },
                cx,
            ),
            "up-dir" => self.file_list(child(dir, ".."), cx),
            "upload-file" => self.pick_file(None, cx),
            _ => {
                if let Some(e) = id
                    .strip_prefix("entry-")
                    .and_then(|n| n.parse::<usize>().ok())
                    .and_then(|i| items(&self.files.listing["entries"]).get(i))
                {
                    let name = str_at(e, "name").to_owned();
                    if e["directory"] == true {
                        self.file_list(child(dir, &name), cx)
                    } else {
                        self.pick_file(Some(name), cx)
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Endpoint, PathBuf, transfer};
    use anyhow::{Context, Result};
    use serde_json::json;
    // The loopback integration harness supplies a disposable SFTP account and daemon.
    #[test]
    #[ignore = "requires a running loopback fixture"]
    fn native_picker_transfer_round_trip() -> Result<()> {
        let dir = PathBuf::from(std::env::var("BASTION_FILE_TEST_HOME")?);
        let endpoint = Endpoint::find(&dir).context("fixture unavailable")?;
        let session = std::env::var("BASTION_FILE_TEST_SESSION")?;
        let state = endpoint.action("snapshot", &json!({"session_id":session}))?;
        let mut args =
            json!({"session_id":session,"connection_id":state["connection_id"],"path":"/"});
        let local = tempfile::tempdir()?;
        let src = local.path().join(format!("{}.bin", uuid::Uuid::new_v4()));
        let data: Vec<_> = (0..300_123).map(|i| (i % 256) as u8).collect();
        std::fs::write(&src, &data)?;
        transfer(endpoint.clone(), args.clone(), src.clone(), true)?;
        args["path"] = json!(format!("/{}", src.file_name().unwrap().to_string_lossy()));
        let target = local.path().join("download");
        transfer(endpoint, args, target.clone(), false)?;
        assert_eq!(std::fs::read(target)?, data);
        Ok(())
    }
}
