//! Hints for the foreground program, never synthetic answers. A free-form
//! terminal cannot tell us whether an arbitrary application expects a secret.
#[derive(Default, Clone)]
pub(super) struct Prompt {
    line: Vec<u8>,
    pub(super) waiting: Option<&'static str>,
    pub(super) private: bool,
}

impl Prompt {
    // The program can echo any fraction of a secret, with arbitrary control
    // sequences. Once sensitive input starts, keep subsequent bytes out of
    // BOTH transcripts until the end marker. Keep only synthetic reminders.
    pub(super) fn input(&mut self, data: &[u8]) -> bool {
        if data.is_empty() {
            return false;
        }
        self.line.clear();
        let protect = self.waiting.take() == Some("verification") && !self.private;
        self.private |= protect;
        protect
    }

    pub(super) fn observe(&mut self, bytes: &[u8], finished: bool) -> Option<&'static str> {
        if finished {
            self.line.clear();
            self.waiting = None;
            return None;
        }
        let previous = self.waiting;
        let tail = match bytes.iter().rposition(|b| matches!(b, b'\r' | b'\n')) {
            Some(n) => {
                self.line.clear();
                &bytes[n + 1..]
            }
            None => bytes,
        };
        const LIMIT: usize = 384;
        self.line
            .extend_from_slice(&tail[tail.len().saturating_sub(LIMIT)..]);
        self.line.drain(..self.line.len().saturating_sub(LIMIT));
        self.waiting = detect(&self.line);
        if self.waiting != previous {
            self.waiting
        } else {
            None
        }
    }
}

fn detect(line: &[u8]) -> Option<&'static str> {
    // Strip SGR/CSI sequences without interpreting their contents as text.
    let source = String::from_utf8_lossy(line);
    let mut iter = source.chars().peekable();
    let mut text = String::new();
    while let Some(c) = iter.next() {
        if c == '\x1b' && iter.next_if_eq(&'[').is_some() {
            iter.find(|c| ('@'..='~').contains(c));
        } else if !c.is_control() {
            text.push(c.to_ascii_lowercase());
        }
    }
    let prompt = text.trim_end();
    let suffix = prompt.trim_end_matches(['?', '？', ':', '：']).trim_end();
    if [
        "[y/n]",
        "(y/n)",
        "[yes/no]",
        "(yes/no)",
        "(yes/no/[fingerprint])",
        "[是/否]",
    ]
    .iter()
    .any(|p| suffix.ends_with(p))
    {
        return Some("confirmation");
    }
    if suffix != prompt
        && ([
            "password",
            "passphrase",
            "one-time password",
            "one time password",
            "otp",
            "otp code",
            "verification code",
            "authenticator code",
            "security code",
            "passcode",
            "验证码",
            "校验码",
            "动态口令",
            "动态密码",
            "密码",
        ]
        .iter()
        .any(|p| suffix.ends_with(p))
            || suffix.starts_with("password for ")
            || suffix.starts_with("enter passphrase for key "))
    {
        return Some("verification");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fragmented_terminal_prompts_only_at_open_line_end() {
        let mut p = Prompt::default();
        for b in "提示 \x1b[31m验证码：\x1b[0m ".bytes() {
            p.observe(&[b], false);
        }
        assert_eq!(p.waiting, Some("verification"));
        assert!(p.input(b"1"));
        assert!(!p.input(b"2"));
        assert!(p.private);
        p.observe(b"Continue (yes/no)? ", false);
        assert_eq!(p.waiting, Some("confirmation"));
        p.observe(b"\r\n", false);
        assert_eq!(p.waiting, None);
        for line in [
            "password accepted",
            "OTP verified",
            "[y/n] done",
            "verification code: expired",
        ] {
            assert_eq!(detect(line.as_bytes()), None);
        }
    }
}
