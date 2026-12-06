//! What an agent wrote, in Markdown, drawn the way OMP shows it in a terminal: paragraphs,
//! headings, lists, quotes, tables, `inline code` and blocks of code, in the window's own
//! type and inks. The text is shown as it was written; reading it again each time the view is
//! drawn takes microseconds, so nothing is kept.

use iced::{
    Center, Element, Fill, Font, Length,
    font::{Style, Weight},
    widget::{
        Column, Row, container, rich_text, row, space,
        text::{LineHeight, Span, Wrapping},
    },
};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::look::{self, ON_VIEW, ON_VIEW_SOFT};

/// How far a list's items stand in from their bullets, and a quote from its bar.
const INDENT: f32 = look::S20;
/// Room between two paragraphs, lists, tables or blocks of code.
const BETWEEN: f32 = look::S12;
/// How many quotes and items of lists are drawn one inside the other; deeper ones go on in the
/// one around them. The window lays out a block inside another by calling itself, so with no
/// end to it a line of a few thousand `>` would use up its stack and end it.
const DEEPEST: usize = 16;
/// The most columns and cells a table is drawn with: one with more is shown as it was
/// written, in one block. Each cell is a block of words to lay out: a table of 263 000 took
/// 301 MB and 149 ms.
const MOST_COLUMNS: usize = 32;
const MOST_CELLS: usize = 2_000;
/// The most cells the tables of one text may hold, counted as `table_cells` does, for them to
/// be read as tables; past it, they are read as the lines of words they are written as. The
/// parser fills each row out to its head's width and keeps every cell: 7 KB with a head of
/// a thousand cells over short rows made 263 000, and 1 MiB of it took more than 1 GiB to
/// read, before anything was drawn.
const MOST_TABLE_CELLS: usize = 20_000;

/// Whether `url` is an `http://` or `https://` web address with a non-empty host and no
/// whitespace or control characters.
pub fn is_safe_web_url(url: &str) -> bool {
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Some(rest) = url
        .get(..8)
        .filter(|scheme| scheme.eq_ignore_ascii_case("https://"))
        .map(|_| &url[8..])
        .or_else(|| {
            url.get(..7)
                .filter(|scheme| scheme.eq_ignore_ascii_case("http://"))
                .map(|_| &url[7..])
        })
    else {
        return false;
    };
    // The host: what stands before the path, without a user before `@` and a port after it.
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };
    !host.is_empty()
}

/// `markdown` drawn in the view, in its full ink; `on_link` is what a click on a link sends.
pub fn view<'a, Message: 'a>(markdown: &str, on_link: fn(String) -> Message) -> Element<'a, Message> {
    let mut options = Options::ENABLE_STRIKETHROUGH;
    if table_cells(markdown) <= MOST_TABLE_CELLS {
        options |= Options::ENABLE_TABLES;
    }
    let mut drawing = Drawing::new(on_link);
    for (event, at) in Parser::new_ext(markdown, options).into_offset_iter() {
        drawing.take(event, &markdown[at]);
    }
    drawing.finish()
}

/// At least as many cells as the parser can make of the tables in `markdown`, or more than
/// `MOST_TABLE_CELLS`: from a table's delimiter row (`|---|:-:|`) to the next line that ends
/// it, each line counts as many cells as the widest such row since. Blocks of code are not
/// counted where the parser surely reads them as code.
fn table_cells(markdown: &str) -> usize {
    let mut cells = 0;
    let mut columns = 0;
    // The block of code being read: the character and length of the fence that opened it, at
    // the start of a line. Such a block is in no quote or list, and only a fence of its own
    // ends it.
    let mut code: Option<(u8, usize)> = None;
    // Whether blocks of code are told as the parser tells them: not in a text with a `\r`
    // alone, which ends lines in some places of the parser and not in others, nor past a line
    // that could start HTML (a fence in HTML is none) or a fence that is not at the start of a
    // line, which may be in a list, or not.
    let mut sure = !markdown
        .match_indices('\r')
        .any(|(at, _)| markdown.as_bytes().get(at + 1) != Some(&b'\n'));
    for piece in markdown.split('\n') {
        let piece = piece.strip_suffix('\r').unwrap_or(piece);
        if sure {
            if let Some((mark, length)) = code {
                if closes_code(piece, mark, length) {
                    code = None;
                    continue;
                }
                if !fence_of(piece).is_some_and(|(of, run)| of == mark && run >= length) {
                    continue;
                }
                // One that may close it by rules finer than these: from here on all is counted.
                sure = false;
            } else if let Some(fence) = opens_code(piece) {
                code = Some(fence);
                columns = 0;
                continue;
            } else if fence_of(piece).is_some() || piece.trim_start_matches([' ', '\t']).starts_with('<') {
                sure = false;
            }
        }
        // The parser ends a table at a line of spaces, tabs and `>` alone. A line of any other
        // blank character is a row it fills out.
        if piece.bytes().all(|byte| matches!(byte, b' ' | b'\t' | b'>')) {
            columns = 0;
            continue;
        }
        // A `\r` alone ends a row.
        for line in piece.split('\r') {
            // Inside quotes and items of lists alike.
            let bare = line.trim_start_matches(|char: char| char == '>' || char.is_whitespace());
            if let Some(delimiter) = delimiter_columns(bare) {
                columns = columns.max(delimiter);
                // The head above it.
                cells += columns;
            }
            cells += columns;
        }
        if cells > MOST_TABLE_CELLS {
            break;
        }
    }
    cells
}

/// How many columns `line` sets out when it can be a table's delimiter row: dashes, colons,
/// bars and blanks only.
fn delimiter_columns(line: &str) -> Option<usize> {
    let row = line
        .chars()
        .all(|char| matches!(char, '|' | '-' | ':') || char.is_whitespace());
    let columns = line.split('|').filter(|cell| cell.contains('-')).count();
    (row && columns > 0).then_some(columns)
}

/// The character and length of the run of three or more backticks or tildes `line` starts
/// with after its spaces and tabs: what a fence is made of.
fn fence_of(line: &str) -> Option<(u8, usize)> {
    let bytes = line.trim_start_matches([' ', '\t']).as_bytes();
    let mark = *bytes.first().filter(|&&mark| mark == b'`' || mark == b'~')?;
    let run = bytes.iter().take_while(|&&byte| byte == mark).count();
    (run >= 3).then_some((mark, run))
}

/// The fence `line` opens a block of code with, when it starts the line: as the parser reads
/// it, a fence of backticks has none after it on its line.
fn opens_code(line: &str) -> Option<(u8, usize)> {
    let (mark, run) = fence_of(line).filter(|_| line.starts_with(['`', '~']))?;
    (mark == b'~' || !line[run..].contains('`')).then_some((mark, run))
}

/// Whether `line` closes a block of code opened by `length` of `mark`, as the parser reads
/// it: up to three spaces, as many of the mark or more, and spaces to its end.
fn closes_code(line: &str, mark: u8, length: usize) -> bool {
    let indent = line.bytes().take_while(|&byte| byte == b' ').count();
    let rest = &line.as_bytes()[indent..];
    let run = rest.iter().take_while(|&&byte| byte == mark).count();
    indent <= 3 && run >= length && rest[run..].iter().all(|&byte| byte == b' ')
}

/// The words of a line of Markdown without its marks: "## Done" is "Done", "**in**" is "in".
/// For a card, which has room for one line of plain words.
pub fn plain(line: &str) -> String {
    let words: String = Parser::new(line)
        .filter_map(|event| match event {
            Event::Text(text) | Event::Code(text) => Some(text.into_string()),
            Event::SoftBreak | Event::HardBreak => Some(" ".to_owned()),
            _ => None,
        })
        .collect();
    words.trim().to_owned()
}

/// One block that holds others: the whole text, an item of a list, or a quote.
struct Level<'a, Message> {
    blocks: Vec<Element<'a, Message>>,
    /// For an item of a list, the bullet or number before it.
    bullet: Option<String>,
}

/// A table being read: its rows, the first one its head, each a row of cells. Past
/// `MOST_COLUMNS` or `MOST_CELLS` none are kept.
struct Table<'a> {
    rows: Vec<Vec<Vec<Span<'a, String>>>>,
    row: Vec<Vec<Span<'a, String>>>,
    columns: usize,
    /// The cells read so far, those the parser filled out included.
    cells: usize,
}

impl Table<'_> {
    /// Whether it is small enough to be drawn as a grid.
    fn fits(&self) -> bool {
        self.columns <= MOST_COLUMNS && self.cells <= MOST_CELLS
    }
}

struct Drawing<'a, Message> {
    on_link: fn(String) -> Message,
    levels: Vec<Level<'a, Message>>,
    /// The words of the paragraph, heading or table cell being read.
    spans: Vec<Span<'a, String>>,
    strong: usize,
    emphasis: usize,
    struck: usize,
    link: Option<String>,
    heading: Option<HeadingLevel>,
    /// The text of the block of code being read.
    code: Option<String>,
    /// For each list that is open, the number of its next item; `None` for bullets.
    lists: Vec<Option<u64>>,
    table: Option<Table<'a>>,
    /// The quotes and items open past `DEEPEST`.
    deeper: usize,
}

impl<'a, Message: 'a> Drawing<'a, Message> {
    fn new(on_link: fn(String) -> Message) -> Self {
        Self {
            on_link,
            levels: vec![Level {
                blocks: Vec::new(),
                bullet: None,
            }],
            spans: Vec::new(),
            strong: 0,
            emphasis: 0,
            struck: 0,
            link: None,
            heading: None,
            code: None,
            lists: Vec::new(),
            table: None,
            deeper: 0,
        }
    }

    /// Takes in the next `event`, which stands for `written` in the Markdown.
    fn take(&mut self, event: Event<'_>, written: &str) {
        // A table too big to draw is shown as it was written when it ends: nothing in it is
        // read on the way.
        let passing = self.table.as_ref().is_some_and(|table| !table.fits());
        if passing && !matches!(event, Event::End(TagEnd::Table)) {
            return;
        }
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag, written),
            Event::Text(text) => match &mut self.code {
                Some(code) => code.push_str(&text),
                None => self.words(text.into_string()),
            },
            Event::Code(code) => {
                let span = Span::new(code.into_string())
                    .font(look::MONO)
                    .color(ON_VIEW)
                    .background(look::GHOST)
                    .border(iced::border::rounded(look::ROUND_BUTTON))
                    // Its padding takes no room of its own: kept to a pixel, so that the space
                    // between it and the next word stays.
                    .padding([0.0, 1.0]);
                self.spans.push(span);
            }
            Event::SoftBreak => self.words(" ".to_owned()),
            Event::HardBreak => self.words("\n".to_owned()),
            Event::Html(html) | Event::InlineHtml(html) => self.words(html.into_string()),
            Event::Rule => {
                self.flush();
                self.push(rule());
            }
            Event::FootnoteReference(name) => self.words(format!("[{name}]")),
            Event::TaskListMarker(done) => self.words(if done { "☑ " } else { "☐ " }.to_owned()),
            Event::InlineMath(math) | Event::DisplayMath(math) => self.words(math.into_string()),
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Heading { level, .. } => {
                self.flush();
                self.heading = Some(level);
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.open(None);
            }
            Tag::CodeBlock(_) => {
                self.flush();
                self.code = Some(String::new());
            }
            Tag::List(first) => {
                self.flush();
                self.lists.push(first);
            }
            Tag::Item => {
                self.flush();
                let bullet = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        *number += 1;
                        format!("{}.", *number - 1)
                    }
                    _ => "•".to_owned(),
                };
                self.open(Some(bullet));
            }
            Tag::Table(columns) => {
                self.flush();
                self.table = Some(Table {
                    rows: Vec::new(),
                    row: Vec::new(),
                    columns: columns.len(),
                    cells: 0,
                });
            }
            Tag::Emphasis => self.emphasis += 1,
            Tag::Strong => self.strong += 1,
            Tag::Strikethrough => self.struck += 1,
            Tag::Link { dest_url, .. } => {
                self.link = is_safe_web_url(&dest_url).then(|| dest_url.into_string());
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd, written: &str) {
        match tag {
            TagEnd::Paragraph => self.flush(),
            TagEnd::Heading(level) => {
                let spans = std::mem::take(&mut self.spans);
                self.heading = None;
                let (size, line) = match level {
                    HeadingLevel::H1 | HeadingLevel::H2 => (look::BODY, 24.0),
                    _ => (look::SMALL, look::SMALL_LINE),
                };
                if !spans.is_empty() {
                    self.push(rich_block(spans, size, line, self.on_link));
                }
            }
            TagEnd::BlockQuote(_) => {
                let Some(level) = self.close() else { return };
                let quote = level.blocks;
                let bar = container(space().width(look::S4 / 2.0).height(Fill))
                    .style(|_: &iced::Theme| container::Style::default().background(ON_VIEW_SOFT));
                let quoted = row![bar, Column::with_children(quote).spacing(BETWEEN).width(Fill)]
                    .spacing(look::S12)
                    .height(Length::Shrink);
                self.push(quoted.into());
            }
            TagEnd::CodeBlock => {
                let code = self.code.take().unwrap_or_default();
                self.push(look::code(code.trim_end_matches('\n').to_owned()));
            }
            TagEnd::List(_) => {
                self.lists.pop();
            }
            TagEnd::Item => {
                let Some(level) = self.close() else { return };
                let bullet = container(fact(level.bullet.unwrap_or_default())).width(INDENT);
                let item = row![
                    bullet,
                    Column::with_children(level.blocks).spacing(look::S4).width(Fill)
                ];
                self.push(item.into());
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.spans);
                if let Some(table) = &mut self.table {
                    table.cells += 1;
                    match table.fits() {
                        true => table.row.push(cell),
                        false => table.rows = Vec::new(),
                    }
                }
            }
            TagEnd::TableHead | TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.row);
                    table.rows.push(row);
                }
            }
            TagEnd::Table => match self.table.take() {
                Some(table) if table.fits() => self.push(grid(table, self.on_link)),
                Some(_) => self.push(look::code(written.trim_end().to_owned())),
                None => {}
            },
            TagEnd::Emphasis => self.emphasis = self.emphasis.saturating_sub(1),
            TagEnd::Strong => self.strong = self.strong.saturating_sub(1),
            TagEnd::Strikethrough => self.struck = self.struck.saturating_sub(1),
            TagEnd::Link => self.link = None,
            _ => {}
        }
    }

    /// Words in the style they are in: heavier when strong, slanted when stressed, yellow
    /// and underlined when they lead somewhere.
    fn words(&mut self, words: String) {
        let font = match self.heading {
            Some(HeadingLevel::H1 | HeadingLevel::H2) => look::HEAD,
            Some(_) => look::STRONG,
            None => Font {
                weight: if self.strong > 0 {
                    Weight::ExtraBold
                } else {
                    Weight::Semibold
                },
                style: if self.emphasis > 0 {
                    Style::Italic
                } else {
                    Style::Normal
                },
                ..look::TEXT
            },
        };
        let mut span = Span::new(words)
            .font(font)
            .color(ON_VIEW)
            .strikethrough(self.struck > 0);
        if let Some(link) = &self.link {
            span = span.color(look::YELLOW).underline(true).link(link.clone());
        }
        self.spans.push(span);
    }

    /// Ends the paragraph being read, if there is one.
    fn flush(&mut self) {
        if self.spans.is_empty() || self.table.is_some() {
            return;
        }
        let spans = std::mem::take(&mut self.spans);
        let words = paragraph(spans, self.on_link);
        self.push(words);
    }

    fn push(&mut self, block: Element<'a, Message>) {
        if let Some(level) = self.levels.last_mut() {
            level.blocks.push(block);
        }
    }

    /// Starts a quote, or an item of a list with its `bullet`, inside the one open; past
    /// `DEEPEST`, its blocks go on in that one.
    fn open(&mut self, bullet: Option<String>) {
        if self.levels.len() > DEEPEST {
            self.deeper += 1;
        } else {
            self.levels.push(Level {
                blocks: Vec::new(),
                bullet,
            });
        }
    }

    /// Ends a quote or an item of a list: what it holds, or `None` when it went on in the one
    /// around it.
    fn close(&mut self) -> Option<Level<'a, Message>> {
        self.flush();
        if self.deeper > 0 {
            self.deeper -= 1;
            return None;
        }
        self.levels.pop()
    }

    fn finish(mut self) -> Element<'a, Message> {
        self.flush();
        // Levels left open by text cut short are closed as they stand.
        let mut blocks = Vec::new();
        for level in self.levels.drain(..) {
            blocks.extend(level.blocks);
        }
        Column::with_children(blocks).spacing(BETWEEN).width(Fill).into()
    }
}

/// A paragraph: its words wrapped to the room there is.
fn paragraph<'a, Message: 'a>(spans: Vec<Span<'a, String>>, on_link: fn(String) -> Message) -> Element<'a, Message> {
    rich_block(spans, look::SMALL, look::SMALL_LINE, on_link)
}

/// A heading or paragraph block of styled spans with clickable safe links.
fn rich_block<'a, Message: 'a>(
    spans: Vec<Span<'a, String>>,
    size: f32,
    line: f32,
    on_link: fn(String) -> Message,
) -> Element<'a, Message> {
    rich_text(spans)
        .size(size)
        .line_height(LineHeight::Absolute(line.into()))
        .color(ON_VIEW)
        .wrapping(Wrapping::WordOrGlyph)
        .on_link_click(on_link)
        .width(Fill)
        .into()
}

fn fact<'a, Message: 'a>(words: String) -> Element<'a, Message> {
    look::fact(words, ON_VIEW_SOFT).into()
}

/// A table: its head in the heavier weight over a line, then its rows, each column as wide as
/// the others.
fn grid<'a, Message: 'a>(table: Table<'a>, on_link: fn(String) -> Message) -> Element<'a, Message> {
    let mut rows = table.rows.into_iter();
    let line = |cells: Vec<Vec<Span<'a, String>>>, head: bool| -> Element<'a, Message> {
        Row::with_children(cells.into_iter().map(|cell| {
            let cell = match head {
                true => cell.into_iter().map(|span| span.font(look::STRONG)).collect(),
                false => cell,
            };
            container(paragraph(cell, on_link)).width(Length::FillPortion(1)).into()
        }))
        .spacing(look::S12)
        .into()
    };
    let mut grid = Column::new().spacing(look::S4).width(Fill);
    if let Some(head) = rows.next() {
        grid = grid.push(line(head, true)).push(rule());
    }
    for cells in rows {
        grid = grid.push(line(cells, false));
    }
    grid.into()
}

/// A line across: the faint line of the panel's grid.
fn rule<'a, Message: 'a>() -> Element<'a, Message> {
    container(space().height(1).width(Fill))
        .style(|_: &iced::Theme| container::Style::default().background(look::GRID))
        .align_y(Center)
        .into()
}

#[cfg(test)]
mod tests {
    use iced_test::core::widget::Tree;

    use super::*;

    /// What `view` draws, as the tree of its widgets: each one holds the widgets inside it.
    fn drawn(markdown: &str) -> Tree {
        Tree::new(view::<()>(markdown, |_| ()))
    }

    /// How many widgets deep `tree` goes, counted without calling itself.
    fn depth(tree: &Tree) -> usize {
        let mut deepest = 0;
        let mut open = vec![(tree, 1)];
        while let Some((tree, depth)) = open.pop() {
            deepest = deepest.max(depth);
            open.extend(tree.children.iter().map(|child| (child, depth + 1)));
        }
        deepest
    }

    #[test]
    fn a_paragraph_is_one_block_of_words() {
        let tree = drawn("Done: **the picker** works,\nand `cargo test` passes.");
        assert_eq!(tree.children.len(), 1);
        assert!(tree.children[0].children.is_empty());
        assert_eq!(drawn("One.\n\nTwo.\n\nThree.").children.len(), 3);
        assert_eq!(
            plain("## Done: **the picker** and `cargo test`"),
            "Done: the picker and cargo test"
        );
    }

    #[test]
    fn an_item_of_a_list_is_its_bullet_beside_its_blocks() {
        let tree = drawn("- one\n- two\n  - inside\n- three");
        assert_eq!(tree.children.len(), 3);
        // The bullet, and a column of what the item holds: its words, then the list in it.
        let two = &tree.children[1];
        assert_eq!(two.children.len(), 2);
        assert_eq!(two.children[1].children.len(), 2);
    }

    #[test]
    fn a_quote_is_its_blocks_beside_a_bar() {
        let tree = drawn("> said once\n>\n> said twice\n\nafter it");
        assert_eq!(tree.children.len(), 2);
        let quote = &tree.children[0];
        assert_eq!(quote.children.len(), 2);
        assert_eq!(quote.children[1].children.len(), 2);
    }

    #[test]
    fn a_block_of_code_is_one_block_with_no_markdown_read_in_it() {
        let tree = drawn("Run:\n\n```sh\ncargo test\n\n# **not** a heading\n- not a list\n```\nDone.");
        assert_eq!(tree.children.len(), 3);
    }

    #[test]
    fn quotes_and_lists_with_no_end_are_drawn_only_so_deep() {
        // On a thread with a small stack: the window's own is 8 MiB.
        let depths = std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(|| [">".repeat(100_000) + " deep", "- ".repeat(100_000) + "deep"].map(|text| depth(&drawn(&text))))
            .unwrap()
            .join()
            .unwrap();
        // The whole text; a row and a column for each quote or item; then the words.
        assert_eq!(depths, [2 * DEEPEST + 2; 2]);
    }

    /// How many widgets `tree` holds, counted without calling itself.
    fn widgets(tree: &Tree) -> usize {
        let mut count = 0;
        let mut open = vec![tree];
        while let Some(tree) = open.pop() {
            count += 1;
            open.extend(&tree.children);
        }
        count
    }

    #[test]
    fn a_table_is_drawn_as_a_grid_of_its_cells() {
        let tree = drawn("| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |");
        assert_eq!(tree.children.len(), 1);
        // Its head, the line under it, and two rows of two cells.
        let grid = &tree.children[0];
        assert_eq!(grid.children.len(), 4);
        assert_eq!(grid.children[3].children.len(), 2);
    }

    /// How many cells the parser makes of the tables in `markdown`.
    fn cells_made(markdown: &str) -> usize {
        Parser::new_ext(markdown, Options::ENABLE_TABLES)
            .filter(|event| matches!(event, Event::End(TagEnd::TableCell)))
            .count()
    }

    /// The count `view` reads tables by is never below what the parser makes of them. Only a
    /// line of spaces, tabs and `>` ends a table: a row of other blank characters is a row it
    /// fills out (835 KB of lone U+00A0 under heads of a hundred cells was counted at 20 000
    /// and took 1.28 GB to read). And a fence starts a block of code only where the parser
    /// reads it as one.
    #[test]
    fn the_cells_counted_are_never_fewer_than_the_parser_makes() {
        let table = |row: &str| {
            let head = format!("{}|\n{}|\n", "|a".repeat(1000), "|-".repeat(1000));
            head + &format!("{row}\n").repeat(30)
        };
        let mut texts: Vec<String> = ["\u{a0}", "\u{3000}", "\u{85}", "\x0b>", "\x0c>", "b"]
            .into_iter()
            .map(table)
            .collect();
        texts.push(table("b").lines().map(|line| format!("> {line}\n")).collect());
        texts.push(table("b").replace('\n', "\r"));
        // Fences that are no code where the table is: in HTML, closed with their list item or
        // quote, closed by a line that only looks like a fence of its own, or no fence at all.
        for before in [
            "<div>\n```\n\n",
            "- a\n  ```\n",
            "> ```\n",
            "  ```\n```\n",
            "```x`\n",
            "~~~~\n```\n~~~~\n",
            "```\n````\n",
        ] {
            texts.push(format!("{before}{}", table("b")));
        }
        for text in &texts {
            let counted = table_cells(text);
            let made = cells_made(text);
            assert!(
                counted > MOST_TABLE_CELLS || counted >= made,
                "{counted} < {made}: {:?}",
                &text[..12]
            );
        }
        let lone = format!(
            "{}|\n{}|\n{}\n",
            "|a".repeat(100),
            "|-".repeat(100),
            "\u{a0}\n".repeat(2650)
        );
        assert!(table_cells(&lone.repeat(100)) > MOST_TABLE_CELLS);
    }

    /// A long block of code that shows a table's delimiter row is code: the table beside it is
    /// still drawn as one.
    #[test]
    fn a_table_beside_a_long_block_of_code_is_still_drawn() {
        for fence in ["```", "~~~"] {
            let code = format!("{fence}\n|---|---|---|---|\n{}{fence}\n", "x\n".repeat(5000));
            let tree = drawn(&format!("| a | b |\n|---|---|\n| 1 | 2 |\n\n{code}"));
            // The grid: its head, the line under it and its row; then the code.
            assert_eq!(tree.children.len(), 2);
            assert_eq!(tree.children[0].children.len(), 3);
        }
    }

    /// A head of a thousand cells over short rows: the parser fills each row out to the head's
    /// width, so 7 KB made 263 000 cells, 301 MB and 149 ms to lay out, and 1 MiB took more
    /// than 1 GiB to read. A text whose tables could hold that many is read as the lines it is
    /// written as; a table too big to draw is shown as it was written.
    #[test]
    fn a_table_too_big_to_draw_is_shown_as_it_was_written() {
        let wide = format!(
            "{}|\n{}|\n{}",
            "|a".repeat(1000),
            "|-".repeat(1000),
            "|b\n".repeat(1000)
        );
        let long = format!("| a | b |\n|---|---|\n{}", "| 1 | 2 |\n".repeat(5000));
        let broad = format!(
            "{}|\n{}|\n{}",
            "| a ".repeat(40),
            "|---".repeat(40),
            "| b |\n".repeat(3)
        );
        // Lines the parser ends at a `\r` alone, and a table in a quote, are counted all the same.
        let quoted: String = wide.lines().map(|line| format!("> {line}\n")).collect();
        assert!(table_cells(&quoted) > MOST_TABLE_CELLS);
        let returns = format!("{}\r", wide.replace('\n', "\r"));
        for (markdown, read_as_lines) in [(wide, true), (returns, true), (long, false), (broad, false)] {
            let tree = drawn(&format!("Before.\n\n{markdown}\nAfter."));
            assert!(widgets(&tree) < 20, "{} widgets", widgets(&tree));
            assert_eq!(tree.children.len(), 3);
            // A paragraph is one block of words; what was written, a block with words inside.
            assert_eq!(tree.children[1].children.is_empty(), read_as_lines);
        }
    }

    #[test]
    fn only_safe_web_urls_are_accepted() {
        for safe in [
            "http://example.com",
            "https://example.com/path?a=1#frag",
            "HTTP://localhost:8080/status",
            "Https://sub.domain.test",
            "http://10.43.83.239:3000/dashboard?tab=1",
            "https://user@example.com/",
            "Https://[::1]:8443/path",
        ] {
            assert!(is_safe_web_url(safe), "{safe} should be safe");
        }
        for rejected in [
            "",
            "file:///etc/passwd",
            "ssh://host",
            "javascript:alert(1)",
            "-flag",
            "--option",
            "http://",
            "https://",
            "http:///path",
            "https://?query",
            "https://#frag",
            // No host: only a port, only a user, or neither.
            "http://:8080",
            "https://user@/path",
            "http://@",
            "http://[]:80/",
            "http:// example.com",
            "https://example.com/with space",
            "https://example.com/\nline",
            "https://example.com/\x00nul",
        ] {
            assert!(!is_safe_web_url(rejected), "{rejected:?} should be rejected");
        }
    }

    #[test]
    fn heading_links_and_unsafe_links_preserve_expected_span_state() {
        let mut drawing = Drawing::new(|url| url);
        let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
        // Stop right before TagEnd::Heading to inspect the heading spans built by Drawing.
        for event in Parser::new_ext("# [Docs](https://example.com/docs)", options) {
            if matches!(event, Event::End(TagEnd::Heading(_))) {
                assert_eq!(drawing.spans.len(), 1);
                let span = &drawing.spans[0];
                assert_eq!(span.text.as_ref(), "Docs");
                assert_eq!(span.link.as_deref(), Some("https://example.com/docs"));
                assert_eq!(span.color, Some(look::YELLOW));
                assert!(span.underline);
            }
            drawing.take(event, "");
        }
        assert_eq!(drawing.levels[0].blocks.len(), 1);
        assert_eq!(drawn("# [Docs](https://example.com/docs)").children.len(), 1);

        // Unsafe URLs must render as plain text (no yellow, no underline, no link target).
        let mut unsafe_drawing = Drawing::new(|url| url);
        for event in Parser::new_ext("[Secret](file:///etc/passwd) [-x](-flag)", options) {
            if matches!(event, Event::End(TagEnd::Paragraph)) {
                assert_eq!(unsafe_drawing.spans.len(), 3);
                for span in &unsafe_drawing.spans {
                    assert_eq!(span.link, None);
                    assert_eq!(span.color, Some(ON_VIEW));
                    assert!(!span.underline);
                }
            }
            unsafe_drawing.take(event, "");
        }
    }
}
