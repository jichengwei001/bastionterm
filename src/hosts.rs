//! Profile metadata and portable, credential-free host lists.
use super::*;
use std::collections::HashSet;

const COLUMNS: [&str; 7] = ["name", "host", "port", "user", "group", "notes", "favorite"];
const MAX_ROWS: usize = 5000;
const MAX_BYTES: usize = 3 * 1024 * 1024;

pub(super) fn metadata(v: &Value) -> Result<(String, String, bool)> {
    let field = |key: &str| -> Result<&str> {
        Ok(match v.get(key) {
            None => "",
            Some(value) => value.as_str().context("分组或备注格式无效")?.trim(),
        })
    };
    let raw = field("group")?;
    let mut names = Vec::new();
    if !raw.is_empty() {
        for name in raw.split('/').map(str::trim) {
            ensure!(
                names.len() < 12
                    && !name.is_empty()
                    && !matches!(name, "." | "..")
                    && !name.chars().any(char::is_control)
                    && name.chars().count() <= 60,
                "分组请用 / 分隔非空名称，最多 12 层，每层最多 60 个字符"
            );
            names.push(name);
        }
    }
    let notes = field("notes")?
        .replace("\r\n", " ")
        .replace(['\r', '\n'], " ");
    ensure!(
        notes.chars().count() <= 500 && !notes.chars().any(char::is_control),
        "备注最多 500 个字符，不能包含控制字符"
    );
    let favorite = match v.get("favorite") {
        Some(flag) => flag.as_bool().context("收藏标记无效")?,
        None => false,
    };
    Ok((names.join("/"), notes, favorite))
}

pub fn favorite(dir: &Path, args: &Value) -> Result<Value> {
    let id = args["id"].as_str().context("缺少配置 ID")?;
    let flag = args["favorite"].as_bool().context("收藏标记无效")?;
    locked(dir, |s| {
        let p = s
            .profiles
            .profiles
            .iter_mut()
            .find(|p| p.id == id)
            .context("连接配置已删除")?;
        p.favorite = flag;
        let chosen = p.clone();
        save(&dir.join("profiles.json"), &s.profiles)?;
        Ok(s.public(&chosen))
    })
}

pub fn mark_recent(dir: &Path, target: &Profile) -> Result<()> {
    if target.id.is_empty() {
        return Ok(());
    }
    locked(dir, |s| {
        // The user may have edited or deleted the target during SSH login.
        let current = s.profiles.profiles.iter_mut().find(|p| {
            p.id == target.id
                && p.host == target.host
                && p.port == target.port
                && p.user == target.user
        });
        if let Some(p) = current {
            p.last_used = chrono::Utc::now().timestamp_millis().max(1) as u64;
            save(&dir.join("profiles.json"), &s.profiles)?;
        }
        Ok(())
    })
}

// Spreadsheet applications evaluate leading formula characters even in quoted CSV.
// Escape our own sentinel as well, so an ordinary leading apostrophe round-trips.
fn formula_prefix(s: &str) -> bool {
    s.starts_with(['=', '+', '-', '@', '\'', '＝', '＋', '－', '＠'])
}
fn csv_cell(raw: &str) -> String {
    let prefix = if formula_prefix(raw) { "'" } else { "" };
    format!("\"{prefix}{}\"", raw.replace('"', "\"\""))
}

fn csv_records(text: &str) -> Result<Vec<Value>> {
    let mut chars = text.chars().peekable();
    let mut headers: Vec<String> = Vec::new();
    let mut rows = Vec::new();
    while chars.peek().is_some() {
        let mut cells = Vec::new();
        loop {
            ensure!(cells.len() < 64, "CSV 列数超过限制");
            let mut cell = String::new();
            if chars.next_if_eq(&'"').is_some() {
                loop {
                    match chars.next().context("CSV 引号未闭合")? {
                        '"' if chars.next_if_eq(&'"').is_some() => cell.push('"'),
                        '"' => break,
                        c => cell.push(c),
                    }
                }
            } else {
                while let Some(c) = chars.next_if(|c| !matches!(c, ',' | '\n' | '\r')) {
                    ensure!(c != '"', "CSV 双引号需要转义");
                    cell.push(c);
                }
            }
            cells.push(cell);
            match chars.next() {
                Some(',') => continue,
                Some('\r') => {
                    let _ = chars.next_if_eq(&'\n');
                    break;
                }
                Some('\n') | None => break,
                _ => anyhow::bail!("CSV 引号后应为逗号或换行"),
            }
        }
        if cells.len() == 1 && cells[0].trim().is_empty() {
            continue;
        }
        if headers.is_empty() {
            headers = cells
                .into_iter()
                .map(|h| h.trim().to_ascii_lowercase())
                .collect();
            ensure!(
                headers.iter().collect::<HashSet<_>>().len() == headers.len(),
                "CSV 列名重复"
            );
            ensure!(
                ["host", "user"]
                    .iter()
                    .all(|k| headers.iter().any(|h| h == k)),
                "CSV 需要 host、user 列，可选 name、port、group、notes 和 favorite"
            );
            continue;
        }
        ensure!(
            headers.len() == cells.len(),
            "CSV 第 {} 条记录的列数与表头不符",
            rows.len() + 1
        );
        ensure!(rows.len() < MAX_ROWS, "一次最多导入 5000 条");
        let mut record = json!({});
        for (key, value) in headers.iter().zip(cells) {
            if !COLUMNS.contains(&key.as_str()) {
                continue;
            }
            let text = value
                .strip_prefix('\'')
                .filter(|s| formula_prefix(s))
                .unwrap_or(&value);
            record[key] = match key.as_str() {
                "favorite" => match text.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "是" => json!(true),
                    "0" | "false" | "no" | "否" | "" => json!(false),
                    _ => anyhow::bail!(
                        "CSV 第 {} 条记录的 favorite 应为 true 或 false",
                        rows.len() + 1
                    ),
                },
                "port" if text.trim().is_empty() => json!(22),
                _ => json!(text),
            };
        }
        rows.push(record);
    }
    Ok(rows)
}

pub fn export_profiles(dir: &Path, args: &Value) -> Result<Value> {
    let rows = locked(dir, |s| {
        Ok(s.profiles
            .profiles
            .iter()
            .map(|p| {
                // Positive allowlist. New private fields must never leak into an export.
                json!({"name":p.name,"host":p.host,"port":p.port,"user":p.user,"group":p.group,
                "notes":p.notes,"favorite":p.favorite})
            })
            .collect::<Vec<_>>())
    })?;
    let content = match args["format"].as_str() {
        Some("json") => serde_json::to_string_pretty(&rows)?,
        Some("csv") => {
            let mut text = format!("\u{feff}{}\r\n", COLUMNS.join(","));
            for row in &rows {
                let cells = COLUMNS.map(|k| match row[k].as_str() {
                    Some(s) => csv_cell(s),
                    None => row[k].to_string(),
                });
                text.push_str(&cells.join(","));
                text.push_str("\r\n");
            }
            text
        }
        _ => anyhow::bail!("请选择 JSON 或 CSV"),
    };
    Ok(json!({"content":content,"count":rows.len()}))
}

pub fn import_profiles(dir: &Path, args: &Value) -> Result<Value> {
    let raw = args["content"].as_str().context("缺少主机列表")?;
    ensure!(raw.len() <= MAX_BYTES, "主机列表不能超过 3 MiB");
    let text = raw.trim_start_matches('\u{feff}');
    let rows = match args["format"].as_str() {
        Some("json") => {
            let value: Value = serde_json::from_str(text).context("无法解析 JSON 文件")?;
            let Value::Array(rows) = (match value {
                Value::Object(mut obj) => obj.remove("profiles").unwrap_or_default(),
                other => other,
            }) else {
                anyhow::bail!("JSON 需要主机数组或含 profiles 数组的对象")
            };
            rows
        }
        Some("csv") => csv_records(text)?,
        _ => anyhow::bail!("请选择 JSON 或 CSV"),
    };
    ensure!(
        !rows.is_empty() && rows.len() <= MAX_ROWS,
        "一次请导入 1 至 5000 条主机记录"
    );
    // Validate everything before taking the lock. Import never installs passwords,
    // arbitrary key paths, IDs, access rules, active sessions or fake recency.
    let mut profiles = Vec::with_capacity(rows.len());
    for (i, row) in rows.into_iter().enumerate() {
        let Value::Object(mut values) = row else {
            anyhow::bail!("第 {} 条主机记录格式无效", i + 1)
        };
        values.retain(|key, _| COLUMNS.contains(&key.as_str()));
        ensure!(
            values.get("name").is_none_or(Value::is_string),
            "第 {} 条主机名称格式无效",
            i + 1
        );
        let mut p = parse(&Value::Object(values))
            .map_err(|e| anyhow::anyhow!("第 {} 条主机记录有误 · {e}", i + 1))?;
        p.id = uuid::Uuid::new_v4().simple().to_string();
        profiles.push(p);
    }
    locked(dir, |s| {
        let identity = |p: &Profile| {
            (
                p.host.trim_end_matches('.').to_ascii_lowercase(),
                p.port,
                p.user.clone(),
                p.name.clone(),
            )
        };
        let mut known: HashSet<_> = s.profiles.profiles.iter().map(identity).collect();
        let total = profiles.len();
        let mut imported = 0;
        for p in profiles {
            if !known.insert(identity(&p)) {
                continue;
            }
            s.profiles.default_id.get_or_insert_with(|| p.id.clone());
            s.profiles.profiles.push(p);
            imported += 1;
        }
        if imported > 0 {
            save(&dir.join("profiles.json"), &s.profiles)?;
        }
        let mut result = s.listing();
        result["imported"] = json!(imported);
        result["skipped"] = json!(total - imported);
        Ok(result)
    })
}
