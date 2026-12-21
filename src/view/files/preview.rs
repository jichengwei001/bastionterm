// Read-only preview pages are requested through the existing PTY, just like
// the directory tree. No polling, auxiliary SSH session, or local temp file.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::Arc;

const PAGE: u64 = 64 * 1024;

#[derive(Default, Clone, Copy)]
struct Request {
    offset: u64,
    tail: bool,
    line: Option<usize>,
}

impl Request {
    fn args(&self, path: &str) -> Value {
        json!({"path":path, "mode":if self.tail{"tail"}else{"head"}, "line":self.line.unwrap_or(1),
            "offset":self.offset,"length":PAGE})
    }
}

struct Page {
    text: String,
    image: Option<Arc<RenderImage>>,
    size: u64,
    start_line: u64,
    offset: u64,
    next: Option<u64>,
    requested: Request,
}

fn decode_image(mime: &str, encoded: &str) -> Result<Arc<RenderImage>> {
    use ::image::{Frame, ImageFormat, ImageReader, Limits};
    ensure!(
        matches!(
            mime,
            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
        ),
        "不支持的图片格式"
    );
    ensure!(encoded.len() <= 4 * 1024 * 1024, "图片过大");
    let bytes = STANDARD.decode(encoded)?;
    let format = ImageFormat::from_mime_type(mime).context("未知图片格式")?;
    let reader = || ImageReader::with_format(std::io::Cursor::new(&bytes), format);
    // Reject decompression bombs before allocating the RGBA frame. GIF and
    // animated WebP show the first frame only.
    let (width, height) = reader().into_dimensions()?;
    ensure!(
        width > 0
            && height > 0
            && width <= 8192
            && height <= 8192
            && u64::from(width) * u64::from(height) <= 16_777_216,
        "图片尺寸过大，请下载查看"
    );
    let mut r = reader();
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    r.limits(limits);
    let frame = r.decode()?;
    let frame = if width > 2048 || height > 2048 {
        frame.thumbnail(2048, 2048)
    } else {
        frame
    };
    let mut rgba = frame.into_rgba8();
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new(vec![Frame::new(rgba)])))
}

impl Page {
    fn parse(value: Value, requested: Request) -> Result<Self> {
        let size = value["size"].as_u64().context("预览缺少文件大小")?;
        let offset = value["offset"].as_u64().context("预览缺少偏移")?;
        let start_line = value["start_line"].as_u64().unwrap_or_default();
        let next = value["next_offset"].as_u64();
        let (text, image) = match str_at(&value, "kind") {
            "image" => (
                String::new(),
                Some(decode_image(
                    str_at(&value, "mime"),
                    str_at(&value, "data"),
                )?),
            ),
            "text" => {
                let text = value["text"].as_str().context("预览缺少文本")?;
                ensure!(
                    text.len() as u64 <= PAGE && offset.saturating_add(text.len() as u64) <= size,
                    "文件长度已变化，请重新打开"
                );
                ensure!(
                    next.is_none_or(|n| n > offset && n <= size),
                    "无效的下一段偏移"
                );
                if let Some(line) = requested.line {
                    ensure!(
                        start_line == line as u64 && !text.is_empty(),
                        "无法定位到第 {line} 行"
                    );
                }
                (text.to_owned(), None)
            }
            _ => anyhow::bail!("不支持的预览格式"),
        };
        Ok(Self {
            text,
            image,
            size,
            start_line,
            offset,
            next,
            requested,
        })
    }
    fn summary(&self) -> String {
        let size = bytes(self.size);
        if self.image.is_some() {
            return format!("图片 · {size}");
        }
        if self.size == 0 {
            return "空文件".into();
        }
        if let Some(n) = self.requested.line {
            return format!("第 {n} 行起 · {} / {size}", bytes(self.text.len() as u64));
        }
        if self.offset == 0 && self.next.is_none() {
            return format!("UTF-8 · {size}");
        }
        let end = self.offset + self.text.len() as u64;
        format!("{}–{} 字节 · {size}", self.offset + 1, end)
    }
}

pub(super) struct Preview {
    page: Page,
    rows: Vec<SharedString>,
    widest: Option<usize>,
    scroll: UniformListScrollHandle,
}
impl Preview {
    fn new(page: Page) -> Self {
        let rows: Vec<SharedString> = page
            .text
            .lines()
            .map(|s| s.replace('\t', "    ").into())
            .collect();
        let widest = rows
            .iter()
            .enumerate()
            .max_by_key(|(_, line)| line.len())
            .map(|(n, _)| n);
        let scroll = UniformListScrollHandle::default();
        if page.requested.tail && !rows.is_empty() {
            scroll.scroll_to_item_strict(rows.len() - 1, ScrollStrategy::Bottom);
        }
        Self {
            page,
            rows,
            widest,
            scroll,
        }
    }
    fn line(&self, i: usize, t: Theme) -> Div {
        let highlight = i == 0 && self.page.requested.line.is_some();
        let mut row = div()
            .flex()
            .h(px(20.))
            .line_height(px(20.))
            .text_size(px(13.))
            .whitespace_nowrap()
            .font_family(mono())
            .px(px(10.))
            .text_color(rgb(t.color("text")))
            .when(highlight, |r| r.bg(rgb(t.color("hover"))));
        if self.page.start_line > 0 {
            row = row.child(
                div()
                    .flex_none()
                    .pr(px(14.))
                    .text_color(rgb(t.color(if highlight { "green" } else { "muted" })))
                    .child(format!("{:>6}", self.page.start_line + i as u64)),
            );
        }
        row.child(self.rows[i].clone())
    }
}

impl View {
    pub(super) fn open_preview(
        &mut self,
        path: String,
        line: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.dialog = Dialog::File;
        self.fields.clear();
        self.dialog_origin = Some(self.files.focus.clone());
        self.dialog_scroll.set_offset(Point::default());
        self.files.modal = Modal {
            mode: "peek",
            path,
            origin: self.connection.clone(),
            ..Default::default()
        };
        self.read_preview(
            Request {
                line,
                ..Default::default()
            },
            cx,
        );
    }

    fn read_preview(&mut self, request: Request, cx: &mut Context<Self>) {
        let generation = self.terminal_generation;
        let conn = self.connection.clone();
        let client = self.endpoint.clone();
        let path = self.files.modal.path.clone();
        let mut args = request.args(&path);
        args["session_id"] = json!(self.selected);
        args["connection_id"] = conn.clone();
        self.note.clear();
        self.files.busy = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { Page::parse(client.action("file-preview", &args)?, request) })
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.terminal_generation != generation
                    || v.connection != conn
                    || v.state["state"] == "disconnected"
                {
                    return;
                }
                v.files.busy = false;
                if v.dialog == Dialog::File
                    && v.files.modal.mode == "peek"
                    && v.files.modal.path == path
                {
                    match result {
                        Ok(page) => v.files.modal.quick = Some(Preview::new(page)),
                        Err(e) => v.note = e.to_string(),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn preview_button(&mut self, id: &str, cx: &mut Context<Self>) -> Result<()> {
        let m = &self.files.modal;
        ensure!(
            m.mode == "peek" && m.origin == self.connection,
            "原连接已切换"
        );
        let page = m.quick.as_ref().map(|q| &q.page);
        if id == "fs-peek-copy" {
            cx.write_to_clipboard(ClipboardItem::new_string(
                page.context("未读取文本")?.text.clone(),
            ));
            self.note = "已复制本段文本".into();
            return Ok(());
        }
        ensure!(self.files_ready(), "等待当前操作完成后再读取");
        let mut request = Request::default();
        match id {
            "fs-peek-next" => request.offset = page.and_then(|p| p.next).context("已到末尾")?,
            "fs-peek-prev" => {
                request.offset = page.context("未读取文本")?.offset.saturating_sub(PAGE)
            }
            "fs-peek-tail" => request.tail = true,
            _ => {}
        }
        self.read_preview(request, cx);
        Ok(())
    }

    pub(super) fn release_preview(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(q) = self.files.modal.quick.take()
            && let Some(image) = q.page.image
        {
            cx.drop_image(image, Some(w));
        }
    }

    pub(super) fn quick_card(
        &self,
        mut card: Stateful<Div>,
        w: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let t = self.theme;
        let ready = self.files_ready() && self.files.modal.origin == self.connection;
        let button =
            |id, label, enabled| self.btn(id, label, "", enabled, cx).h(px(28.)).px(px(8.));
        card = card.w(px(900.));
        let Some(q) = self.files.modal.quick.as_ref() else {
            return if self.files.busy {
                card.child(self.label("正在读取预览…", "muted", 13.))
            } else {
                card.child(button("fs-peek-first", "读取首段", ready))
            };
        };
        let p = &q.page;
        let mut bar = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(6.))
            .flex_none();
        let summary = if self.files.busy {
            "读取中…".into()
        } else {
            p.summary()
        };
        bar = bar.child(self.label(summary, "secondary", 12.).flex_1());
        let height = (f32::from(w.viewport_size().height) * 0.9 - 224.).clamp(120., 690.);
        let body = div()
            .h(px(height))
            .w_full()
            .flex_none()
            .bg(rgb(t.color("input-bg")))
            .border_1()
            .border_color(rgb(t.color("border")))
            .rounded(px(5.))
            .overflow_hidden();
        if let Some(image) = &p.image {
            return card
                .child(
                    body.child(
                        img(image.clone())
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    ),
                )
                .child(bar);
        }
        let rows = uniform_list(
            "peek-rows",
            q.rows.len(),
            cx.processor(move |v, range: Range<usize>, _, _| {
                let Some(q) = v.files.modal.quick.as_ref() else {
                    return vec![];
                };
                range
                    .filter(|i| *i < q.rows.len())
                    .map(|i| q.line(i, t))
                    .collect::<Vec<_>>()
            }),
        )
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_width_from_item(q.widest)
        .track_scroll(q.scroll.clone())
        .size_full();
        bar = bar
            .child(button("fs-peek-first", "首段", ready))
            .child(button("fs-peek-prev", "上一段", ready && p.offset > 0))
            .child(button("fs-peek-next", "下一段", ready && p.next.is_some()))
            .child(button("fs-peek-tail", "日志末尾", ready))
            .child(button(
                "fs-peek-copy",
                "复制本段",
                !self.files.busy && !p.text.is_empty(),
            ));
        card.child(body.child(rows)).child(bar)
    }
}

#[cfg(test)]
mod tests {
    use super::{PAGE, Page, Request, decode_image, json};
    use base64::{Engine, engine::general_purpose::STANDARD};

    #[test]
    fn preview_limits_and_line_numbers() {
        let by_line = Request {
            line: Some(23),
            ..Default::default()
        };
        assert_eq!(by_line.args("/a")["line"], 23);
        let line = json!({"kind":"text","size":1024,"offset":0,"start_line":23,"text":"中文\n"});
        assert!(
            Page::parse(line.clone(), by_line)
                .unwrap()
                .summary()
                .contains("23")
        );
        assert!(
            Page::parse(
                line,
                Request {
                    line: Some(24),
                    ..Default::default()
                }
            )
            .is_err()
        );
        let tail = Request {
            tail: true,
            ..Default::default()
        }
        .args("/a");
        assert_eq!(tail["mode"], "tail");
        assert_eq!(tail["length"], PAGE);
        assert!(
            Page::parse(
                json!({"kind":"text","text":"a".repeat(PAGE as usize+1),"size":PAGE+1,"offset":0}),
                Request::default()
            )
            .is_err()
        );
    }
    #[test]
    fn validates_image_and_converts_pixels_to_bgra() {
        let mut bytes = std::io::Cursor::new(Vec::new());
        ::image::RgbaImage::from_pixel(1, 1, ::image::Rgba([11, 22, 33, 255]))
            .write_to(&mut bytes, ::image::ImageFormat::Png)
            .unwrap();
        let encoded = STANDARD.encode(bytes.into_inner());
        let image = decode_image("image/png", &encoded).unwrap();
        assert_eq!(image.as_bytes(0).unwrap(), &[33, 22, 11, 255]);
        assert!(decode_image("image/svg+xml", &encoded).is_err());
        assert!(decode_image("image/png", "????").is_err());
    }
}
