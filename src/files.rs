//! File operations use the SFTP subsystem on the authenticated terminal transport.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use russh_sftp::{
    client::{SftpSession, fs::File},
    protocol::{FileAttributes, OpenFlags},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Mutex,
};
use uuid::Uuid;

const CHUNK: usize = 128 * 1024;
enum Transfer {
    Download(File),
    Upload {
        file: File,
        temporary: String,
        target: String,
    },
}
pub(crate) struct Files {
    client: Arc<SftpSession>,
    transfers: Arc<Mutex<HashMap<String, (Instant, Arc<Mutex<Option<Transfer>>>)>>>,
}
impl Files {
    pub fn new(client: SftpSession) -> Self {
        client.set_timeout(30);
        let files = Self {
            client: Arc::new(client),
            transfers: Default::default(),
        };
        let weak = Arc::downgrade(&files.transfers);
        let ssh = Arc::downgrade(&files.client);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let (Some(map), Some(client)) = (weak.upgrade(), ssh.upgrade()) else {
                    break;
                };
                let mut expired = Vec::new();
                map.lock().await.retain(|_, (last, handle)| {
                    if last.elapsed() < Duration::from_secs(300) || Arc::strong_count(handle) > 1 {
                        return true;
                    }
                    expired.push(handle.clone());
                    false
                });
                for handle in expired {
                    if let Some(Transfer::Upload {
                        mut file,
                        temporary,
                        ..
                    }) = handle.lock().await.take()
                    {
                        let _ = file.shutdown().await;
                        let _ = client.remove_file(temporary).await;
                    }
                }
            }
        });
        files
    }
    pub async fn action(&self, op: &str, a: &Value) -> Result<Value> {
        let fs = &self.client;
        let path = a["path"].as_str().unwrap_or(".");
        if op == "file-list" {
            let path = fs.canonicalize(path).await?;
            let mut entries = Vec::new();
            for e in fs.read_dir(path.clone()).await? {
                let name = e.file_name();
                if name == "." || name == ".." || name.contains('/') {
                    continue;
                }
                let mut kind = e.file_type();
                if kind.is_symlink() {
                    if let Ok(m) = fs
                        .metadata(format!("{}/{}", path.trim_end_matches('/'), name))
                        .await
                    {
                        kind = m.file_type();
                    }
                }
                entries.push(json!({"name":name,"directory":kind.is_dir(),"file":kind.is_file(),"size":e.metadata().size}));
            }
            entries.sort_by_cached_key(|e| {
                (
                    e["directory"] != true,
                    e["name"].as_str().unwrap().to_lowercase(),
                )
            });
            return Ok(json!({"path":path,"entries":entries}));
        }
        if op == "file-upload" || op == "file-download" {
            let id = Uuid::new_v4().simple().to_string();
            let transfer = if op == "file-download" {
                ensure!(
                    fs.metadata(path).await?.file_type().is_file(),
                    "请选择普通文件"
                );
                Transfer::Download(fs.open(path).await?)
            } else {
                let (dir, name) = path.rsplit_once('/').context("需要绝对路径")?;
                ensure!(
                    path.starts_with('/') && !matches!(name, "" | "." | ".."),
                    "文件名无效"
                );
                ensure!(!fs.try_exists(path).await?, "目标已存在，请更换文件名");
                let temporary = format!("{dir}/.bastionterm-{id}.part");
                let mut attrs = FileAttributes::empty();
                attrs.permissions = Some(0o600);
                let file = fs
                    .open_with_flags_and_attributes(
                        temporary.clone(),
                        OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                        attrs,
                    )
                    .await?;
                Transfer::Upload {
                    file,
                    temporary,
                    target: path.to_owned(),
                }
            };
            self.transfers.lock().await.insert(
                id.clone(),
                (Instant::now(), Arc::new(Mutex::new(Some(transfer)))),
            );
            return Ok(json!({"id":id,"chunk_size":CHUNK}));
        }
        let id = a["id"].as_str().context("缺少传输 ID")?;
        let handle = self
            .transfers
            .lock()
            .await
            .get_mut(id)
            .map(|(last, handle)| {
                *last = Instant::now();
                handle.clone()
            })
            .context("传输已结束")?;
        let mut guard = handle.lock().await;
        let transfer = guard.as_mut().context("传输已结束")?;
        match (op, transfer) {
            ("file-read", Transfer::Download(file)) => {
                let mut data = vec![0; CHUNK];
                let n = file.read(&mut data).await?;
                if n > 0 {
                    return Ok(json!({"data":STANDARD.encode(&data[..n]),"eof":false}));
                }
            }
            ("file-write", Transfer::Upload { file, .. }) => {
                let data = STANDARD.decode(a["data"].as_str().context("缺少文件内容")?)?;
                ensure!(data.len() <= CHUNK, "分块过大");
                file.write_all(&data).await?;
                return Ok(json!({"ok":true}));
            }
            (
                "file-finish",
                Transfer::Upload {
                    file,
                    temporary,
                    target,
                },
            ) => {
                file.shutdown().await?;
                fs.rename(temporary.clone(), target.clone()).await?;
            }
            (
                "file-abort",
                Transfer::Upload {
                    file, temporary, ..
                },
            ) => {
                let _ = file.shutdown().await;
                fs.remove_file(temporary.clone()).await?;
            }
            ("file-abort", Transfer::Download(_)) => {}
            _ => bail!("传输操作不匹配"),
        }
        guard.take();
        self.transfers.lock().await.remove(id);
        Ok(json!({"ok":true,"eof":true}))
    }
}
