//! Request/reply framing for the file sidebar on the existing shell channel.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::mpsc::{Receiver, Sender, channel};
use uuid::Uuid;

pub(crate) const MAX_FRAME: usize = 10 * 1024 * 1024;
const CHUNK: usize = 48 * 1024;

#[derive(Default)]
pub(crate) struct Files {
    cache_listing: bool,
    pub buffer: Vec<u8>,
    pub cwd: Option<Value>,
    pub id: Option<String>,
    pub handshake: Option<Vec<u8>>,
    reply: Option<Sender<Result<Value>>>,
    outgoing: std::collections::VecDeque<Vec<u8>>,
}

pub(crate) fn setup(token: &str) -> String {
    // Ctrl-C inside an interactive read can skip the command trailer. A
    // returning Bash prompt proves that the foreground command has ended.
    let setup = r#"__bt_token=TOKEN; builtin eval -- "$(builtin printf %s "$__bt_source" | command base64 -d)"; unset __bt_source;
__bt_prompt() {
    if [[ -n "${__bt_running:-}" ]]; then builtin printf '\036%sE130\037' "$__bt_running"; unset __bt_running; fi;
    if [[ "$PWD" != "${__bt_seen:-}" ]]; then
        __bt_seen=$PWD;
        __bt_files cwd cwd '' 2>/dev/null || builtin printf '\036TOKENF{"id":"cwd","error":"远端文件功能未就绪，请检查 Bash 和 base64","path64":"%s"}\037' "$(builtin printf %s "$PWD" | base64 | tr -d '\r\n')";
    fi;
    if [[ ${__bt_manual:-0} == 1 ]] && builtin read -t 0; then
        builtin printf '\036TOKENF{"id":"prompt","pending":true}\037';
    else
        builtin printf '\036TOKENF{"id":"prompt"}\037';
    fi;
};
PROMPT_COMMAND=__bt_prompt; "#;
    setup.replace("TOKEN", token).replace('\n', " ")
}

// Entries and names are NUL-delimited. Metadata follows each batch of names
// so stat never has to quote paths or print them next to delimiters.
fn directory_listing(encoded: &str, offset: u64) -> Result<Value> {
    let bytes = STANDARD.decode(encoded)?;
    ensure!(bytes.last() == Some(&0), "目录数据不完整");
    let mut fields = bytes[..bytes.len() - 1].split(|b| *b == 0);
    let path = std::str::from_utf8(fields.next().context("缺少目录路径")?)?;
    let mut entries = Vec::<Value>::new();
    let mut limited = false;
    let mut batch = 0;
    for field in fields {
        if field == b"!" {
            limited = true;
            break;
        }
        let (kind, bytes) = field.split_first().context("缺少目录项")?;
        if *kind == b'@' {
            let stats = String::from_utf8_lossy(bytes);
            if stats.lines().count() == entries.len() - batch {
                for (entry, info) in entries[batch..].iter_mut().zip(stats.lines()) {
                    let mut fields = info.splitn(4, ' ');
                    if let (Some(mode), Some(size), Some(mtime), Some(owner)) =
                        (fields.next(), fields.next(), fields.next(), fields.next())
                    {
                        entry["size"] = json!(size.parse::<u64>().ok());
                        entry["mtime"] = json!(mtime.parse::<i64>().ok());
                        entry["mode"] = json!(mode);
                        entry["owner"] = json!(owner);
                    }
                }
            }
            batch = entries.len();
            continue;
        }
        let name = std::str::from_utf8(bytes).context("目录包含非 UTF-8 文件名")?;
        ensure!(
            matches!(*kind, b'd' | b'f' | b'o' | b'D' | b'F' | b'O')
                && !name.split('/').any(|s| matches!(s, "" | "." | "..")),
            "目录项格式无效"
        );
        entries.push(json!({"name":name,"directory":kind.eq_ignore_ascii_case(&b'd'),"file":kind.eq_ignore_ascii_case(&b'f'),"link":kind.is_ascii_uppercase(),
            "size":null, "mtime":null, "mode":"","owner":""}));
    }
    ensure!(!limited || !entries.is_empty(), "目录项过长");
    entries.sort_by_cached_key(|e| {
        (
            e["directory"] != true,
            e["name"].as_str().unwrap_or("").to_lowercase(),
        )
    });
    let next = limited.then_some(offset + entries.len() as u64);
    Ok(json!({"path":path,"entries":entries,"limited":limited,"next_offset":next}))
}

const MAX_TEXT: usize = 1024 * 1024;
const MAX_IMAGE: u64 = 3 * 1024 * 1024;
fn image_mime(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

// Trim incomplete UTF-8 characters when a byte range cuts through a codepoint.
// The next page starts with the entire character, never its trailing bytes.
fn text_window(bytes: &[u8], offset: u64, more: bool) -> Result<(String, u64)> {
    let mut begin = 0;
    if offset > 0 {
        while begin < 3 && bytes.get(begin).is_some_and(|b| b & 0xc0 == 0x80) {
            begin += 1;
        }
    }
    let bytes = &bytes[begin..];
    ensure!(!bytes.contains(&0), "二进制文件请下载后查看");
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) if more && e.error_len().is_none() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()])?
        }
        Err(_) => bail!("仅支持 UTF-8 文本或常用图片格式"),
    };
    Ok((text.into(), offset + begin as u64))
}

pub(crate) fn preview(hub: &crate::session::Hub, id: &str, args: &Value) -> Result<Value> {
    let path = args["path"].as_str().context("缺少文件路径")?;
    let mode = args["mode"].as_str().unwrap_or("head");
    ensure!(matches!(mode, "head" | "tail"), "预览模式无效");
    let uint = |key: &str, default: u64| {
        if args.get(key).is_none() {
            Ok(default)
        } else {
            args[key].as_u64().context("预览参数必须是非负整数")
        }
    };
    let offset = uint("offset", 0)?;
    let length = uint("length", 65536)?;
    let line = uint("line", 1)?;
    ensure!(
        offset < 1_000_000_000_000_000_000
            && (4..=262144).contains(&length)
            && (1..1_000_000_000).contains(&line),
        "预览范围无效"
    );
    ensure!(
        line == 1 || (mode == "head" && offset == 0),
        "按行定位与偏移或尾部模式不可同时使用"
    );
    let hash = u8::from(args["version"] == true);
    let fetch = |limit: u64| -> Result<(Value, Vec<u8>)> {
        let range = format!("{mode}:{offset}:{limit}:{line}:{hash}");
        let response = hub.file_action(
            id,
            "file-preview",
            &json!({"connection_id":args["connection_id"],"path":path,"range":range}),
        )?;
        let bytes = STANDARD.decode(response["data"].as_str().context("缺少文件内容")?)?;
        let skip = response["skip"].as_u64().context("缺少文件偏移")? as usize;
        ensure!(skip <= bytes.len(), "文件长度已变化，请重新读取");
        let take = (bytes.len() - skip).min(limit as usize);
        Ok((response, bytes[skip..skip + take].to_vec()))
    };
    let (page, bytes) = fetch(length)?;
    let size = page["size"].as_u64().context("缺少远端文件长度")?;
    let pos = page["offset"].as_u64().context("缺少文件偏移")?;
    if pos == 0
        && line == 1
        && let Some(mime) = image_mime(&bytes)
    {
        ensure!(hash == 0, "图片请使用文件下载工具");
        ensure!(size <= MAX_IMAGE, "图片预览上限为 3 MiB，请下载后查看");
        let data = if size > length { fetch(size)?.1 } else { bytes };
        ensure!(
            size == data.len() as u64 && image_mime(&data) == Some(mime),
            "图片已变更，请重新打开"
        );
        return Ok(
            json!({"kind":"image","mime":mime,"data":STANDARD.encode(&data),"size":size,"length":size,"offset":0,"start_line":0,"next_offset":null,"truncated":false}),
        );
    }
    let (text, start) = text_window(&bytes, pos, pos + (bytes.len() as u64) < size)?;
    let next = start + text.len() as u64;
    let more = line == 1 && next < size;
    ensure!(!more || next > pos, "文件长度已变化，请重新读取");
    let digest = page["sha256"].as_str().filter(|s| s.len() == 64);
    let mut answer = json!({"kind":"text","mime":"text/plain","text":text,"offset":start,"length":text.len(),"size":size,
        "truncated":start>0||more||line>1,"next_offset":more.then_some(next),"start_line":if start==0{line}else{0}});
    if let Some(version) = digest {
        if !more && start == 0 && line == 1 {
            ensure!(
                version == format!("{:x}", Sha256::digest(text.as_bytes())),
                "远端内容变化，请重新读取"
            );
        }
        answer["sha256"] = json!(version);
    }
    Ok(answer)
}

fn text_file(hub: &crate::session::Hub, id: &str, args: &Value, path: &str) -> Result<String> {
    let mut a = json!({"connection_id":args["connection_id"], "path":path});
    let transfer = hub.file_action(id, "file-download", &a)?;
    a["id"] = transfer["id"].clone();
    let read = || -> Result<String> {
        let expected = transfer["size"].as_u64().context("缺少远端文件长度")?;
        ensure!(
            expected <= MAX_TEXT as u64,
            "在线编辑仅支持 1 MiB 以内的文本，请下载后查看"
        );
        let mut contents = Vec::new();
        loop {
            let part = hub.file_action(id, "file-read", &a)?;
            if part["eof"] == true {
                break;
            }
            contents.extend(STANDARD.decode(part["data"].as_str().context("缺少文件内容")?)?);
            ensure!(contents.len() <= MAX_TEXT, "文件超过在线编辑大小限制");
        }
        ensure!(
            contents.len() as u64 == expected,
            "远端文件长度变化，请重新打开"
        );
        ensure!(!contents.contains(&0), "二进制文件请下载后查看");
        String::from_utf8(contents).context("在线编辑仅支持 UTF-8 文本")
    };
    read().inspect_err(|_| {
        let _ = hub.file_action(id, "file-abort", &a);
    })
}

// Keep edits on the normal transfer path. The remote side checks the editor's
// original digest both before accepting data and just before publishing it.
pub(crate) fn action(hub: &crate::session::Hub, id: &str, op: &str, args: &Value) -> Result<Value> {
    if !matches!(
        op,
        "file-open" | "file-save" | "file-restore" | "file-preview"
    ) {
        return hub.file_action(id, op, args);
    }
    let _slot = crate::session::ui_file_slot(&hub.get(id)?, args)?;
    if op == "file-preview" {
        return preview(hub, id, args);
    }
    let path = args["path"].as_str().context("缺少文件路径")?;
    if op == "file-open" {
        let text = text_file(hub, id, args, path)?;
        return Ok(json!({"sha256":format!("{:x}",Sha256::digest(text.as_bytes())),"text":text}));
    }
    let expected = args["sha256"].as_str().context("缺少原文件校验值")?;
    ensure!(
        expected.len() == 64 && expected.bytes().all(|c| c.is_ascii_hexdigit()),
        "原文件校验值无效"
    );
    let copy;
    let text = if op == "file-restore" {
        let backup = args["backup"].as_str().context("缺少备份路径")?;
        let (dir, base) = path.rsplit_once('/').context("需要绝对文件路径")?;
        let backup_dir = backup
            .strip_prefix(&format!("{dir}/.bastionterm-backup-"))
            .and_then(|tail| tail.strip_suffix(&format!("/{base}")))
            .context("备份不属于此文件")?;
        ensure!(
            !backup_dir.is_empty() && backup_dir.bytes().all(|b| b.is_ascii_alphanumeric()),
            "无效备份路径"
        );
        copy = text_file(hub, id, args, backup)?;
        copy.as_str()
    } else {
        args["text"].as_str().context("缺少文本内容")?
    };
    ensure!(
        text.len() <= MAX_TEXT && !text.contains('\0'),
        "在线编辑仅支持 1 MiB 以内的 UTF-8 文本"
    );
    let mut a = json!({"connection_id":args["connection_id"], "path":path,"sha256":expected});
    let transfer = hub.file_action(id, "file-edit", &a)?;
    a["id"] = transfer["id"].clone();
    let mut save = || -> Result<Value> {
        for chunk in text.as_bytes().chunks(CHUNK) {
            a["data"] = json!(STANDARD.encode(chunk));
            hub.file_action(id, "file-write", &a)?;
        }
        let mut result = hub.file_action(id, "file-finish", &a)?;
        result["sha256"] = json!(format!("{:x}", Sha256::digest(text.as_bytes())));
        if op == "file-restore" {
            result["text"] = json!(text);
        }
        Ok(result)
    };
    save().inspect_err(|_| {
        let _ = hub.file_action(id, "file-abort", &a);
    })
}

fn shell_arg(encoded: &str) -> String {
    encoded
        .as_bytes()
        .chunks(300)
        .map(|s| format!("'{}'", std::str::from_utf8(s).unwrap()))
        .collect::<Vec<_>>()
        .join("\\\n")
}

fn absolute(path: &str) -> Result<()> {
    ensure!(
        path.starts_with('/')
            && !path.ends_with('/')
            && !path.contains('\0')
            && !path.split('/').any(|c| c == "." || c == ".."),
        "需要绝对文件路径，不能包含 . 或 .. 分段"
    );
    Ok(())
}

// Validation happens before the PTY reservation is used. All variable arguments
// are still base64-encoded and go through the existing shell framing.
fn managed_args(op: &str, args: &Value, path: &str) -> Result<(&'static str, String)> {
    let atom = |k: &str| -> Result<&str> {
        match args.get(k) {
            Some(v) => v.as_str().context("需要文本参数"),
            None => Ok(""),
        }
    };
    let fingerprint = atom("fingerprint")?;
    ensure!(
        fingerprint.is_empty()
            || (fingerprint.len() == 64 && fingerprint.bytes().all(|b| b.is_ascii_hexdigit())),
        "预览校验值无效"
    );
    ensure!(
        !path.chars().any(char::is_control) && !path.contains("//"),
        "不支持含控制字符或重复斜线的路径"
    );
    if op == "file-permissions" {
        let mode = atom("mode")?;
        let owner = atom("owner")?;
        let group = atom("group")?;
        ensure!(
            mode.is_empty()
                || ((3..=4).contains(&mode.len())
                    && mode.bytes().all(|b| matches!(b, b'0'..=b'7'))),
            "权限请填三位或四位八进制数字，如 640"
        );
        for field in [owner, group] {
            ensure!(
                field.len() <= 128
                    && !field.starts_with(['-', '.'])
                    && field
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-$".contains(&b)),
                "属主和组请填账号名或数字编号"
            );
        }
        ensure!(
            args.get("recursive").is_none_or(Value::is_boolean),
            "递归选项无效"
        );
        ensure!(
            fingerprint.is_empty() || ![mode, owner, group].iter().all(|s| s.is_empty()),
            "请先填写要修改的内容"
        );
        let recursive = u8::from(args["recursive"] == true);
        Ok((
            "change",
            format!("{mode}|{owner}|{group}|{recursive}||{fingerprint}|"),
        ))
    } else {
        let dest = atom("destination")?;
        absolute(dest)?;
        ensure!(
            !dest.contains(['|']) && !dest.contains("//") && !dest.chars().any(char::is_control),
            "目标路径不能含控制字符、竖线或重复斜线"
        );
        let operation = match atom("operation")? {
            "pack" => "pack",
            "unpack" => "unpack",
            _ => bail!("请选择压缩或解压"),
        };
        let format = atom("format")?;
        ensure!(
            matches!(format, "tar" | "tgz" | "zip" | "gz"),
            "请选择 tar、tar.gz、zip 或 gzip"
        );
        Ok((operation, format!("|||0|{format}|{fingerprint}|{dest}")))
    }
}

fn managed_plan(
    encoded: &str,
    fingerprint: &Value,
    conflict: &Value,
    skipped: &Value,
) -> Result<Value> {
    let bytes = STANDARD.decode(encoded)?;
    let mut fields = std::str::from_utf8(&bytes)
        .context("预览列表包含非 UTF-8 路径")?
        .split_terminator('\0');
    let mode = fields.next().context("缺少权限信息")?;
    let owner = fields.next().context("缺少属主信息")?;
    let group = fields.next().context("缺少组信息")?;
    let entries: Vec<_> = fields.collect();
    ensure!(
        !entries.is_empty() && entries.len() <= 512,
        "预览项数量无效"
    );
    Ok(
        json!({"fingerprint":fingerprint,"conflict":conflict,"skipped":skipped,
        "mode":mode,"owner":owner,"group":group,"entries":entries,"count":entries.len()}),
    )
}

impl Files {
    pub fn request(
        &mut self,
        op: &str,
        a: &Value,
        token: &str,
        manual: bool,
    ) -> Result<(Vec<u8>, Receiver<Result<Value>>)> {
        ensure!(self.reply.is_none(), "上一文件请求仍在进行");
        let mut wire = Vec::new();
        if matches!(
            op,
            "file-list"
                | "file-search"
                | "file-preview"
                | "file-permissions"
                | "file-archive"
                | "file-upload"
                | "file-edit"
                | "file-download"
                | "file-copy"
                | "file-move"
                | "file-delete"
                | "file-mkdir"
                | "file-create"
        ) {
            ensure!(self.id.is_none(), "另一文件操作进行中");
            let path = a["path"].as_str().unwrap_or(".");
            ensure!(
                !path.is_empty() && !path.contains('\0') && path.len() <= 16384,
                "文件路径无效"
            );
            if !matches!(op, "file-list" | "file-search") {
                absolute(path)?;
            }
            let mut kind = op.trim_start_matches("file-");
            let mut extra = "";
            let managed;
            let flags = match op {
                "file-permissions" | "file-archive" => {
                    managed = managed_args(op, a, path)?;
                    extra = &managed.1;
                    managed.0.to_owned()
                }
                "file-list" | "file-search" => {
                    if op == "file-search" {
                        extra = a["query"].as_str().context("请输入文件名")?;
                        ensure!(!extra.is_empty(), "请输入文件名");
                    }
                    let offset = a["offset"].as_u64().unwrap_or(0);
                    ensure!(offset <= u32::MAX as u64, "分页偏移过大");
                    offset.to_string()
                }
                "file-preview" => {
                    extra = a["range"].as_str().context("缺少预览范围")?;
                    "range".to_owned()
                }
                "file-download" if a["verify"] == true => "verify".to_owned(),
                "file-move" | "file-copy" => {
                    extra = a["destination"].as_str().context("缺少目标路径")?;
                    absolute(extra)?;
                    "plain".to_owned()
                }
                "file-upload" => {
                    let policy = a["conflict"].as_str().unwrap_or("error");
                    ensure!(
                        matches!(policy, "error" | "ask" | "skip" | "rename" | "overwrite"),
                        "文件冲突处理方式无效"
                    );
                    policy.to_owned()
                }
                "file-edit" => {
                    kind = "upload";
                    extra = a["sha256"].as_str().context("缺少原文件校验值")?;
                    "edit".to_owned()
                }
                "file-delete" if a["recursive"] == true => "recursive".to_owned(),
                "file-mkdir" if a["parents"] == true => "parents".to_owned(),
                _ => "plain".to_owned(),
            };
            ensure!(
                !extra.contains('\0') && extra.len() <= 16384,
                "文件参数无效"
            );
            let id = Uuid::new_v4().simple().to_string();
            let encoded = STANDARD.encode(path);
            let second = if extra.is_empty() {
                "-".to_owned()
            } else {
                STANDARD.encode(extra)
            };
            if manual {
                self.handshake =
                    Some(format!("#{id} {kind} {encoded} {flags} {second}\n").into_bytes());
                wire.extend_from_slice(b"\x18\x06");
            } else {
                let command = format!(
                    "__bt_files {id} {kind} {} {flags} {} || builtin printf '\\036{token}F{{\"id\":\"{id}\",\"error\":\"远端文件功能未就绪，请检查 Bash 和 base64\",\"done\":true}}\\037'\n",
                    shell_arg(&encoded),
                    shell_arg(&second)
                );
                wire.extend_from_slice(command.as_bytes());
            }
            self.cache_listing = op == "file-list" && flags == "0";
            self.id = Some(id);
        } else {
            ensure!(
                self.id.as_deref().is_some() && self.id.as_deref() == a["id"].as_str(),
                "传输已结束或不属于此连接"
            );
            match op {
                "file-read" => wire.extend_from_slice(b"#read\n"),
                "file-finish" => {
                    if let Some(digest) = a["expected_sha256"].as_str() {
                        ensure!(
                            digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit()),
                            "无效校验值"
                        );
                        wire.extend_from_slice(format!("#finish {digest}\n").as_bytes());
                    } else {
                        wire.extend_from_slice(b"#finish\n");
                    }
                }
                "file-abort" => wire.extend_from_slice(b"#abort\n"),
                "file-write" => {
                    let data = STANDARD.decode(a["data"].as_str().context("缺少文件内容")?)?;
                    ensure!(data.len() <= CHUNK, "分块过大");
                    wire.extend_from_slice(
                        format!("#write {} {:x}\n", data.len(), Sha256::digest(&data)).as_bytes(),
                    );
                    for part in data.chunks(12 * 1024) {
                        self.outgoing
                            .push_back(format!("#{}\n", STANDARD.encode(part)).into_bytes());
                    }
                }
                _ => bail!("未知文件操作"),
            }
        }
        let (send, recv) = channel();
        self.reply = Some(send);
        Ok((wire, recv))
    }
    pub fn credit(&mut self, frame: &Value) -> Option<Vec<u8>> {
        if frame["credit"] == true && self.id.as_deref() == frame["id"].as_str() {
            self.outgoing.pop_front()
        } else {
            None
        }
    }
    pub fn frame(&mut self, mut frame: Value) {
        if let Some(encoded) = frame["result"]["plan64"].as_str() {
            let v = &frame["result"];
            match managed_plan(encoded, &v["fingerprint"], &v["conflict"], &v["skipped"]) {
                Ok(plan) => frame["result"] = plan,
                Err(e) => frame["error"] = json!(e.to_string()),
            }
        }
        if let Some(encoded) = frame["result"]["records"].as_str() {
            match directory_listing(encoded, frame["result"]["offset"].as_u64().unwrap_or(0)) {
                Ok(list) => frame["result"] = list,
                Err(e) => frame["error"] = json!(e.to_string()),
            }
        }
        if frame["id"] == "cwd" {
            if let Some(encoded) = frame["path64"].as_str() {
                if let Some(path) = STANDARD
                    .decode(encoded)
                    .ok()
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                {
                    frame["result"] = serde_json::json!({"path":path});
                }
            }
            self.cwd = Some(frame);
            return;
        }
        if self.id.is_none() || self.id.as_deref() != frame["id"].as_str() {
            return;
        }
        for (key, name) in [("path64", "path"), ("backup64", "backup")] {
            if let Some(raw) = frame["result"][key].as_str() {
                match STANDARD
                    .decode(raw)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                {
                    Some(path) => frame["result"][name] = json!(path),
                    None => frame["error"] = json!("远端返回路径无效"),
                }
            }
        }
        if self.cache_listing
            && let Some(path) = frame["result"]["path"].as_str()
        {
            if self.cwd.as_ref().and_then(|f| f["result"]["path"].as_str()) == Some(path) {
                self.cwd = Some(frame.clone());
            }
        }
        if frame["done"] == true {
            self.id = None;
            self.handshake = None;
            self.outgoing.clear();
        }
        if let Some(reply) = self.reply.take() {
            let result = match frame["error"].as_str() {
                Some(e) => Err(anyhow::anyhow!("{e}")),
                None => Ok(frame["result"].clone()),
            };
            let _ = reply.send(result);
        }
    }
    pub fn current(&self) -> Result<Value> {
        let f = self.cwd.as_ref().context("等待终端报告当前目录")?;
        if let Some(e) = f["error"].as_str() {
            bail!("{e}");
        }
        Ok(f["result"].clone())
    }
}

/// Executed by Readline so a partially edited command never receives a file command.
pub fn manual_binding(token: &str) -> String {
    let code = r#"__bt_pick() { if [[ -z "$READLINE_LINE" ]]; then __bt_files manual manual '' || builtin printf '\036TOKENF{"id":"manual","error":"远端文件功能未就绪，请检查 Bash 和 base64"}\037'; else builtin printf '\036TOKENF{"id":"manual","error":"请先完成当前输入"}\037'; fi; }; bind -x '"\C-x\C-f":__bt_pick'; __bt_manual=1; "#;
    code.replace("TOKEN", token)
}
