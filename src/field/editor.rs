// Multi-line editing shares the native input method, clipboard, selection and
// undo machinery with the other fields. Shape only the visible rows.
use super::*;
use gpui::prelude::*;

const ROW: f32 = 20.;
const GUTTER: f32 = 60.;

#[derive(Default)]
pub(super) struct Editor {
    top: usize,
    lines: Vec<(usize, ShapedLine)>,
    last_cursor: Option<usize>,
    wheel: f32,
}

fn runs(line: &str, base: TextRun) -> Vec<TextRun> {
    let light = base.color.l < 0.5;
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(first) = rest.chars().next() {
        let mut n = first.len_utf8();
        let mut color = base.color;
        if first == '#' || rest.starts_with("//") || rest.starts_with("-- ") {
            n = rest.len();
            color = base.color.opacity(0.63);
        } else if matches!(first, '\'' | '"' | '`') {
            let mut escaped = false;
            for c in rest[n..].chars() {
                n += c.len_utf8();
                if c == first && !escaped {
                    break;
                }
                escaped = c == '\\' && !escaped;
            }
            color = rgb(if light { 0x137149 } else { 0xa4d889 }).into();
        } else if first.is_alphanumeric() || matches!(first, '_' | '$') {
            n = rest
                .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '.' | '-')))
                .unwrap_or(rest.len());
            let word = &rest[..n];
            if word.starts_with('$')
                || first.is_ascii_digit()
                || matches!(word, "true" | "false" | "null" | "on" | "off")
            {
                color = rgb(if light { 0x9a4c14 } else { 0xf0b975 }).into();
            } else if rest[n..].trim_start().starts_with([':', '='])
                || matches!(
                    word,
                    "if" | "then"
                        | "fi"
                        | "for"
                        | "in"
                        | "while"
                        | "do"
                        | "done"
                        | "else"
                        | "def"
                        | "class"
                        | "function"
                        | "return"
                        | "import"
                        | "export"
                        | "server"
                        | "location"
                        | "listen"
                        | "include"
                        | "let"
                        | "const"
                        | "FROM"
                        | "RUN"
                        | "ENV"
                )
            {
                color = rgb(if light { 0x3b57ad } else { 0x83bcfa }).into();
            }
        }
        if let Some(last) = out.last_mut().filter(|r: &&mut TextRun| r.color == color) {
            last.len += n;
        } else {
            out.push(TextRun {
                len: n,
                color,
                ..base.clone()
            });
        }
        rest = &rest[n..];
    }
    out
}

impl TextInput {
    pub fn find_text(&mut self, needle: &str, cx: &mut Context<Self>) -> bool {
        if needle.is_empty() {
            return false;
        }
        let from = self.selected_range.end;
        let Some(at) = self.content[from..]
            .find(needle)
            .map(|n| n + from)
            .or_else(|| self.content.find(needle))
        else {
            return false;
        };
        self.move_to(at, cx);
        self.select_to(at + needle.len(), cx);
        if let Some(e) = self.editor.as_mut() {
            e.last_cursor = None;
        }
        true
    }
    pub fn replace_all(&mut self, from: &str, to: &str, cx: &mut Context<Self>) -> usize {
        if from.is_empty() {
            return 0;
        }
        let n = self.content.matches(from).count();
        if n > 0 && self.content.len() - from.len() * n + to.len() * n <= 1024 * 1024 {
            let text = self.content.replace(from, to);
            self.replace(0..self.content.len(), &text, Edit::Separate, cx);
            n
        } else {
            0
        }
    }
    pub(super) fn line_edge(&self, end: bool) -> usize {
        let text = self.content.as_ref();
        let at = self.cursor_offset();
        if self.editor.is_none() {
            return if end { text.len() } else { 0 };
        }
        if end {
            text[at..].find('\n').map_or(text.len(), |i| at + i)
        } else {
            text[..at].rfind('\n').map_or(0, |i| i + 1)
        }
    }
    pub(super) fn edit_hit(&self, point: Point<Pixels>) -> Option<usize> {
        let ed = self.editor.as_ref()?;
        let b = self.last_bounds?;
        let row = (f32::from(point.y - b.top()) / ROW) as usize;
        let (start, line) = ed.lines.get(row).or_else(|| ed.lines.last())?;
        let mut at = (*start
            + line.closest_index_for_x(point.x - b.left() - px(GUTTER) + self.pan))
        .min(self.content.len());
        while !self.content.is_char_boundary(at) {
            at -= 1;
        }
        Some(at)
    }
    pub(super) fn edit_caret(&self, at: usize) -> Option<Bounds<Pixels>> {
        let ed = self.editor.as_ref()?;
        let b = self.last_bounds?;
        let (i, (start, line)) = ed
            .lines
            .iter()
            .enumerate()
            .rev()
            .find(|(_, (s, _))| *s <= at)?;
        Some(Bounds::new(
            point(
                b.left() + px(GUTTER) - self.pan + line.x_for_index(at - start),
                b.top() + px(i as f32 * ROW),
            ),
            size(px(1.), px(ROW)),
        ))
    }
    pub(super) fn editor_key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if self.composing() {
            return;
        }
        match e.keystroke.key.as_str() {
            "tab" | "enter" => self.replace(
                self.selected_range.clone(),
                if e.keystroke.key == "tab" { "\t" } else { "\n" },
                Edit::Separate,
                cx,
            ),
            key @ ("up" | "down" | "pageup" | "pagedown") => {
                let n = if key.starts_with("page") {
                    self.editor
                        .as_ref()
                        .unwrap()
                        .lines
                        .len()
                        .saturating_sub(1)
                        .max(1)
                } else {
                    1
                };
                let text = self.content.as_ref();
                let col = text[self.line_edge(false)..self.cursor_offset()]
                    .chars()
                    .count();
                let mut start = self.line_edge(false);
                for _ in 0..n {
                    if key.ends_with("up") {
                        if start == 0 {
                            break;
                        }
                        start = text[..start - 1].rfind('\n').map_or(0, |i| i + 1);
                    } else if let Some(i) = text[start..].find('\n') {
                        start += i + 1;
                    } else {
                        break;
                    }
                }
                let line = text[start..].split('\n').next().unwrap();
                let pos = start + line.char_indices().nth(col).map_or(line.len(), |(i, _)| i);
                if e.keystroke.modifiers.shift {
                    self.select_to(pos, cx);
                } else {
                    self.move_to(pos, cx);
                }
            }
            _ => return,
        }
        w.prevent_default();
        cx.stop_propagation();
    }
    pub(super) fn editor_view(&self, cx: &Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        div()
            .size_full()
            .overflow_hidden()
            .font_family(crate::view::mono())
            .on_scroll_wheel(cx.listener(|input, e: &ScrollWheelEvent, _, cx| {
                let delta = e.delta.pixel_delta(px(ROW));
                let ed = input.editor.as_mut().unwrap();
                ed.wheel -= f32::from(delta.y);
                let rows = (ed.wheel / ROW).trunc();
                ed.wheel -= rows * ROW;
                ed.top = ed.top.saturating_add_signed(rows as isize);
                input.pan = (input.pan - delta.x).max(px(0.));
                cx.stop_propagation();
                cx.notify();
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, w, cx| {
                        let focus = entity.read(cx).focus_handle.clone();
                        w.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, entity.clone()),
                            cx,
                        );
                        entity.update(cx, |input, cx| {
                            let cursor = input.cursor_offset();
                            let text = input.content.as_ref();
                            let selected = &input.selected_range;
                            let ed = input.editor.as_mut().unwrap();
                            let visible = ((f32::from(bounds.size.height) / ROW) as usize).max(1);
                            let starts: Vec<_> = std::iter::once(0)
                                .chain(text.match_indices('\n').map(|(i, _)| i + 1))
                                .collect();
                            let row = starts.partition_point(|i| *i <= cursor) - 1;
                            let following = ed.last_cursor != Some(cursor);
                            if following {
                                ed.top = ed.top.min(row).max((row + 1).saturating_sub(visible));
                            }
                            ed.top = ed.top.min(starts.len().saturating_sub(visible));
                            ed.last_cursor = Some(cursor);
                            let style = w.text_style();
                            let run = TextRun {
                                font: style.font(),
                                color: style.color,
                                len: 0,
                                background_color: None,
                                underline: None,
                                strikethrough: None,
                            };
                            ed.lines.clear();
                            for (index, &start) in
                                starts.iter().enumerate().skip(ed.top).take(visible + 1)
                            {
                                let end = starts.get(index + 1).map_or(text.len(), |v| v - 1);
                                let line = &text[start..end];
                                let spans = runs(line, run.clone());
                                let shaped = w.text_system().shape_line(
                                    line.replace('\t', " ").into(),
                                    px(13.),
                                    &spans,
                                    None,
                                );
                                if index == row && following {
                                    let x = shaped.x_for_index(cursor - start);
                                    input.pan = input
                                        .pan
                                        .min(x)
                                        .max(x - bounds.size.width + px(GUTTER + 8.))
                                        .max(px(0.));
                                }
                                ed.lines.push((start, shaped));
                            }
                            for (i, (start, line)) in ed.lines.iter().enumerate() {
                                let y = bounds.top() + px(i as f32 * ROW);
                                let x = bounds.left() + px(GUTTER) - input.pan;
                                let end = starts.get(ed.top + i + 1).map_or(text.len(), |v| v - 1);
                                if selected.start <= end && selected.end > *start {
                                    let a =
                                        x + line.x_for_index(selected.start.max(*start) - *start);
                                    let b = x + line.x_for_index(selected.end.min(end) - *start);
                                    w.paint_quad(fill(
                                        Bounds::new(
                                            point(a, y),
                                            size((b - a).max(px(2.)), px(ROW)),
                                        ),
                                        rgba(0x529ae850),
                                    ));
                                }
                                let _ = line.paint(point(x, y), px(ROW), w, cx);
                                if row == ed.top + i && focus.is_focused(w) {
                                    w.paint_quad(fill(
                                        Bounds::new(
                                            point(x + line.x_for_index(cursor - *start), y),
                                            size(px(1.5), px(ROW)),
                                        ),
                                        style.color,
                                    ));
                                }
                                let number = format!("{:>5}", ed.top + i + 1);
                                let gutter = w.text_system().shape_line(
                                    number.clone().into(),
                                    px(11.),
                                    &[TextRun {
                                        len: number.len(),
                                        color: run.color.opacity(0.55),
                                        ..run.clone()
                                    }],
                                    None,
                                );
                                w.paint_quad(fill(
                                    Bounds::new(
                                        point(bounds.left(), y),
                                        size(px(GUTTER - 4.), px(ROW)),
                                    ),
                                    if run.color.l > 0.5 {
                                        rgb(0x191e21)
                                    } else {
                                        rgb(0xf1f4f7)
                                    },
                                ));
                                let _ =
                                    gutter.paint(point(bounds.left() + px(7.), y), px(ROW), w, cx);
                            }
                            input.last_bounds = Some(bounds);
                        });
                    },
                )
                .size_full(),
            )
    }
}
