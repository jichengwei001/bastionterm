use super::*;

type Hit = (BufferCell, BufferCell);

#[derive(Default)]
pub(super) struct Search {
    pub input: Option<Entity<TextInput>>,
    query: String,
    current: Option<Hit>,
    pub(super) position: usize,
    pub(super) count: usize,
}

// Map text back to terminal cells. A wide glyph spans two cells and a
// combining sequence can occupy several bytes in one cell.
fn find(
    screen: &vt100::Screen,
    query: &str,
    from: Option<Hit>,
    reverse: bool,
) -> (Option<Hit>, usize, usize) {
    if query.is_empty() {
        return (None, 0, 0);
    }
    let needle = query.to_lowercase();
    let (rows, cols) = screen.size();
    let height = screen.history_rows() + usize::from(rows);
    let mut line = String::new();
    let mut cells = Vec::new();
    let mut first = None;
    let mut last = None;
    let mut chosen = None;
    let mut count = 0;
    for row in 0..height {
        for col in 0..cols {
            let Some(cell) = screen.buffer_cell(row, col) else {
                continue;
            };
            // A double-width glyph can be pushed to the next row,
            // leaving one unprinted cell at the right edge.
            if !cell.has_contents()
                && col + 1 == cols
                && screen.buffer_row_wrapped(row)
                && screen
                    .buffer_cell(row + 1, 0)
                    .is_some_and(|next| next.is_wide())
            {
                continue;
            }
            if cell.is_wide_continuation() {
                continue;
            }
            let width = if cell.is_wide() { 2 } else { 1 };
            cells.push((line.len(), (row, col), (row, col + width)));
            if cell.has_contents() {
                line.push_str(&cell.contents().to_lowercase());
            } else {
                line.push(' ');
            }
        }
        if row + 1 < height && screen.buffer_row_wrapped(row) {
            continue;
        }
        for (index, _) in line.trim_end_matches(' ').match_indices(&needle) {
            let start = cells.partition_point(|c| c.0 <= index) - 1;
            let end = cells.partition_point(|c| c.0 < index + needle.len()) - 1;
            let hit = (cells[start].1, cells[end].2);
            count += 1;
            first.get_or_insert((hit, count));
            last = Some((hit, count));
            if let Some(anchor) = from {
                if (reverse && hit < anchor) || (!reverse && chosen.is_none() && hit > anchor) {
                    chosen = last;
                }
            }
        }
        line.clear();
        cells.clear();
    }
    let result = chosen.or(if reverse || from.is_none() {
        last
    } else {
        first
    });
    result.map_or((None, 0, 0), |(hit, i)| (Some(hit), i, count))
}

impl View {
    pub(super) fn open_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.search.input.is_none() {
            let field = cx.new(|cx| TextInput::new("search", String::new(), "查找终端输出", cx));
            cx.observe(&field, |view, input, cx| {
                let field = input.read(cx);
                if view.search.input.as_ref() == Some(&input)
                    && !field.composing()
                    && field.content.as_ref() != view.search.query
                {
                    view.search.query = field.content.to_string();
                    view.search.current = None;
                    view.search_step(false);
                    cx.notify();
                }
            })
            .detach();
            self.search.input = Some(field);
        }
        w.focus(&self.search.input.as_ref().unwrap().focus_handle(cx));
    }

    pub(super) fn search_step(&mut self, reverse: bool) {
        self.clear_selection();
        let screen = self.parser.screen();
        let (hit, position, count) = find(screen, &self.search.query, self.search.current, reverse);
        self.search.current = hit;
        self.search.position = position;
        self.search.count = count;
        if let Some((start, end)) = hit {
            let center = start.0.saturating_sub(usize::from(screen.size().0) / 2);
            self.parser
                .set_scrollback(screen.history_rows().saturating_sub(center));
            self.column_selection = false;
            self.selection = Some((start, end));
        }
    }

    pub(super) fn close_search(&mut self, w: &mut Window) {
        self.search = Search::default();
        self.clear_selection();
        self.focus_terminal();
        w.focus(&self.focus);
    }
}

#[cfg(test)]
mod tests {
    use super::find;

    #[test]
    fn unicode_history_wrap_and_cycle() {
        let mut parser = vt100::Parser::new(2, 8, 40);
        parser.process("12345中文ABC\r\nother\r\n中文abc".as_bytes());
        let screen = parser.screen();
        let (last, i, count) = find(screen, "中文ABC", None, false);
        assert_eq!((i, count), (2, 2));
        let (first, i, _) = find(screen, "中文abc", last, false);
        assert_eq!(i, 1);
        let (a, b) = first.unwrap();
        assert_eq!(screen.buffer_text(a, b), "中文ABC");
        assert_eq!(find(screen, "中文abc", first, true).0, last);
        assert_eq!(find(screen, "other中文", None, false).2, 0);
    }
}
