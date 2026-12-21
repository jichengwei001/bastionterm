use super::*;

#[derive(Default)]
pub(super) struct Observations {
    pub connected: Option<f64>,
    pub last: Option<f64>,
    pub ended: Option<f64>,
    pub reason: Option<String>,
    // Job id and number of matched bytes only. Never log typed text.
    pub(super) completion: Option<(String, usize)>,
}

impl Hub {
    pub fn history(&self) -> Value {
        let mut all = Vec::new();
        for session in self.sessions.lock().unwrap().values() {
            let g = session.lock().unwrap();
            for j in &g.jobs {
                all.push(json!({"session_id":g.entry.session_id,"connection_id":g.connection_id,"name":g.entry.name,
                    "agent_name":j.agent_name,"command":j.original.chars().take(2000).collect::<String>(),
                    "id":j.id,"started_at":j.started,"status":j.status,"exit_code":j.code,"cwd":j.cwd}));
            }
        }
        all.sort_by(|a, b| {
            b["started_at"]
                .as_f64()
                .partial_cmp(&a["started_at"].as_f64())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        json!({"jobs":all})
    }
}
impl Session {
    pub fn command(&self, a: &Value) -> Result<Value> {
        let j = self
            .jobs
            .iter()
            .find(|j| a["id"] == j.id)
            .context("命令已过期或来自其他标签")?;
        Ok(json!({"command":j.original,"cwd":j.cwd}))
    }
    pub(super) fn observe_typing(&mut self, bytes: &[u8]) {
        let previous = self.obs.completion.take();
        if !self.manual
            || self.phase != "manual"
            || self.sudo_prompt.is_some()
            || self.active().is_some()
            || self.prompt_debt != 0
            || self
                .screen
                .as_ref()
                .is_none_or(|p| p.screen().alternate_screen())
            || self.files.id.is_some()
        {
            return;
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            return;
        };
        if text.is_empty() || text.chars().any(char::is_control) {
            return;
        }
        let prefix = match previous {
            Some((id, n)) => self
                .jobs
                .iter()
                .find(|j| j.id == id)
                .and_then(|j| j.original.get(..n)),
            None if self.manual_idle => Some(""),
            _ => None,
        };
        let Some(prefix) = prefix else {
            return;
        };
        self.obs.completion = self
            .jobs
            .iter()
            .rev()
            .find(|j| {
                j.status == "completed"
                    && j.original.len() <= 4096
                    && !j.original.chars().any(char::is_control)
                    && j.original
                        .strip_prefix(prefix)
                        .is_some_and(|s| s.starts_with(text))
            })
            .map(|j| (j.id.clone(), prefix.len() + text.len()));
    }
    pub(super) fn suggestion(&self) -> Option<Value> {
        if !self.manual
            || self.phase != "manual"
            || self.active().is_some()
            || self.sudo_prompt.is_some()
            || self.prompt_debt != 0
            || self
                .screen
                .as_ref()
                .is_none_or(|p| p.screen().alternate_screen())
            || self.files.id.is_some()
        {
            return None;
        }
        let (id, n) = self.obs.completion.as_ref()?;
        let cmd = &self.jobs.iter().find(|j| j.id == *id)?.original;
        let suffix = cmd.get(*n..)?;
        (!suffix.is_empty() && cmd.get(..*n)?.chars().count() >= 2)
            .then(|| json!({"suffix":suffix,"key":format!("{id}-{n}")}))
    }
    pub fn accept_suggestion(&mut self, a: &Value) -> Result<Value> {
        let current = self.suggestion().context("提示已失效，请继续输入")?;
        ensure!(a["key"] == current["key"], "输入已变化，未填入提示");
        self.input(current["suffix"].as_str().unwrap().as_bytes().to_vec())?;
        Ok(json!({"accepted":true}))
    }
}
