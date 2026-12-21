//! Reading already received output never consumes a turn on the PTY.
use super::*;

fn index(args: &Value, key: &str, default: usize, min: usize, max: usize) -> Result<usize> {
    if args.get(key).is_none() {
        return Ok(default);
    }
    let n = args[key]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .context("请使用非负整数")?;
    ensure!((min..=max).contains(&n), "{key} 范围 {min}–{max}");
    Ok(n)
}
impl Session {
    pub fn output_page(&self, id: &str, args: &Value) -> Result<Value> {
        if let Some(result) = self.pending_result(id) {
            return Ok(result);
        }
        let job = self
            .jobs
            .iter()
            .find(|j| j.id == id)
            .context("该任务不属于此会话或已过期")?;
        let limit = index(args, "limit", 100, 1, 500)?;
        let tail = index(args, "tail", 0, 1, 500)?;
        let line = index(args, "line", 0, 0, usize::MAX)?;
        ensure!(tail == 0 || line == 0, "请只指定 line 或 tail");
        let context = index(args, "context", 0, 0, 10)?;
        let query = args["query"].as_str().unwrap_or_default();
        ensure!(query.len() <= 2048, "搜索内容过长");
        let (out, end, truncated) = job.output.read(0);
        let total = out.lines().count();
        let start = if tail > 0 {
            total.saturating_sub(tail)
        } else {
            line
        };
        let cap = if tail > 0 && args.get("limit").is_none() {
            tail
        } else {
            limit
        };
        let mut rows = Vec::new();
        let mut next = None;
        // Merge nearby context windows in source order. No need to create an
        // index for all 2M lines or send the whole transcript to the client.
        let mut data = out.lines().enumerate();
        let mut bytes_left = 256 * 1024;
        let mut clipped = false;
        'search: for (n, text) in out.lines().enumerate().skip(start.saturating_sub(context)) {
            if !text.contains(query) {
                continue;
            }
            let left = if query.is_empty() {
                n
            } else {
                n.saturating_sub(context)
            }
            .max(start);
            let right = if query.is_empty() { n } else { n + context };
            if data.clone().next().is_some_and(|(i, _)| i > right) {
                continue;
            }
            for (i, s) in data.by_ref() {
                if i < left {
                    continue;
                }
                if rows.len() == cap || (!rows.is_empty() && s.len() > bytes_left) {
                    next = Some(i);
                    break 'search;
                }
                let cut = s.floor_char_boundary(bytes_left.min(s.len()));
                let shortened = cut < s.len();
                clipped |= shortened;
                bytes_left -= cut;
                rows.push(json!({"line":i,"text":&s[..cut],"clipped":shortened,"matched":!query.is_empty() && s.contains(query)}));
                if i >= right {
                    break;
                }
            }
        }
        Ok(
            json!({"id":id,"status":job.status,"session_id":self.entry.session_id,
            "total_lines":total,"lines":rows,"next_line":next,"truncated":truncated,
            "clipped":clipped,"offset":end,"exit_code":job.code,"cwd":job.cwd,
            "base_offset":end.saturating_sub(out.chars().count())}),
        )
    }
}
