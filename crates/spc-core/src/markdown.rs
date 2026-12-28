//! Markdown rendering for `show` and the TUI detail pane.
//!
//! A [`Document`] is built from structural blocks (sections, timeline entries, quoted entry
//! bodies) and rendered to width-wrapped styled lines. The same lines are emitted as ANSI text
//! (with OSC 8 hyperlinks) for the CLI and converted to ratatui text for the TUI. Links get a
//! document-wide number (`[n]`) so they can be listed and opened.

use std::collections::HashMap;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use url::Url;

const MIN_TEXT_WIDTH: usize = 8;
const TAB: &str = "    ";

/// Semantic color of a span; backends map it to concrete colors.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Tone {
    #[default]
    Plain,
    Heading,
    Comment,
    WorkNote,
    Email,
    Muted,
    Code,
    Link,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub tone: Tone,
    /// Index into [`Rendered::links`].
    pub link: Option<usize>,
}

impl Style {
    fn tone(tone: Tone) -> Self {
        Self {
            tone,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Span {
    pub text: String,
    pub style: Style,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Line {
    pub spans: Vec<Span>,
}

impl Line {
    pub fn plain(&self) -> String {
        self.spans.iter().map(|span| span.text.as_str()).collect()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Link {
    pub text: String,
    pub url: String,
}

/// Width-wrapped output with navigation anchors (line indices).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Rendered {
    pub lines: Vec<Line>,
    pub sections: Vec<usize>,
    pub entries: Vec<usize>,
    pub links: Vec<Link>,
}

/// Header of one timeline entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub time: String,
    pub author: String,
    pub label: String,
    pub tone: Tone,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Block {
    /// Markdown whose headings are section anchors.
    Markdown(String),
    Entry(Entry),
    /// Markdown shown behind a bar in the entry's tone.
    Body {
        markdown: String,
        tone: Tone,
    },
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Document {
    blocks: Vec<Block>,
}

impl Document {
    pub fn markdown(&mut self, markdown: impl Into<String>) {
        self.blocks.push(Block::Markdown(markdown.into()));
    }

    pub fn entry(&mut self, entry: Entry) {
        self.blocks.push(Block::Entry(entry));
    }

    pub fn body(&mut self, markdown: impl Into<String>, tone: Tone) {
        self.blocks.push(Block::Body {
            markdown: markdown.into(),
            tone,
        });
    }

    pub fn append(&mut self, other: Document) {
        self.blocks.extend(other.blocks);
    }

    /// Plain Markdown, used when output is not a terminal.
    pub fn to_markdown(&self) -> String {
        let mut markdown = String::new();
        for block in &self.blocks {
            match block {
                Block::Markdown(text) => markdown.push_str(text),
                Block::Entry(entry) => markdown.push_str(&format!(
                    "**{}** · {} · *{}*\n\n",
                    entry.time, entry.author, entry.label
                )),
                Block::Body { markdown: body, .. } => {
                    for line in body.lines() {
                        markdown.push_str(format!("> {line}").trim_end());
                        markdown.push('\n');
                    }
                    markdown.push('\n');
                }
            }
        }
        markdown
    }

    pub fn render(&self, width: usize) -> Rendered {
        let mut renderer = Renderer {
            width: width.max(MIN_TEXT_WIDTH + 4),
            out: Rendered::default(),
            urls: HashMap::new(),
        };
        let mut previous: Option<&Block> = None;
        for block in &self.blocks {
            let attached = matches!(
                (previous, block),
                (Some(Block::Entry(_)), Block::Body { .. })
            );
            if !attached {
                renderer.separate();
            }
            match block {
                Block::Markdown(text) => renderer.markdown(text, Vec::new(), true),
                Block::Entry(entry) => renderer.entry(entry),
                Block::Body { markdown, tone } => renderer.markdown(
                    markdown,
                    vec![Span {
                        text: "│ ".to_owned(),
                        style: Style::tone(*tone),
                    }],
                    false,
                ),
            }
            previous = Some(block);
        }
        while renderer
            .out
            .lines
            .last()
            .is_some_and(|line| line.plain().trim().is_empty())
        {
            renderer.out.lines.pop();
        }
        renderer.out
    }
}

/// Escapes plain text (e.g. mail replies) so it renders verbatim.
pub fn escape_plain(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for line in text.lines() {
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        // Leading indentation would start a code block; keep it visible as no-break spaces.
        for c in line[..indent].chars() {
            escaped.push_str(if c == '\t' {
                "\u{a0}\u{a0}\u{a0}\u{a0}"
            } else {
                "\u{a0}"
            });
        }
        let rest = &line[indent..];
        let block_marker = starts_block(rest);
        for (index, c) in rest.char_indices() {
            let at_start = index == 0;
            let escape = matches!(
                c,
                '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '|' | '~' | '!' | '&'
            ) || (at_start && block_marker && matches!(c, '#' | '-' | '+' | '='))
                || (block_marker && c == '.' && rest[..index].chars().all(|c| c.is_ascii_digit()))
                || (block_marker && c == ')' && rest[..index].chars().all(|c| c.is_ascii_digit()));
            if escape {
                escaped.push('\\');
            }
            escaped.push(c);
        }
        escaped.push('\n');
    }
    escaped.truncate(escaped.trim_end().len());
    escaped
}

fn starts_block(line: &str) -> bool {
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    line.starts_with(['#', '-', '+', '=']) || (digits > 0 && line[digits..].starts_with(['.', ')']))
}

/// Emits rendered lines as ANSI text; `hyperlinks` wraps link text in OSC 8 sequences.
pub fn to_ansi(rendered: &Rendered, hyperlinks: bool) -> String {
    let mut output = String::new();
    for line in &rendered.lines {
        for span in &line.spans {
            let codes = ansi_codes(span.style);
            let link = span
                .style
                .link
                .filter(|_| hyperlinks)
                .and_then(|index| rendered.links.get(index));
            if let Some(link) = link {
                output.push_str(&format!("\x1b]8;;{}\x1b\\", link.url));
            }
            if codes.is_empty() {
                output.push_str(&span.text);
            } else {
                output.push_str(&format!("\x1b[{codes}m{}\x1b[0m", span.text));
            }
            if link.is_some() {
                output.push_str("\x1b]8;;\x1b\\");
            }
        }
        output.push('\n');
    }
    output
}

/// The numbered link list (`Links`, then `[n] url` lines linking to the same targets).
pub fn links_section(links: &[Link]) -> Rendered {
    let mut lines = vec![Line {
        spans: vec![Span {
            text: "Links".to_owned(),
            style: Style {
                bold: true,
                ..Style::tone(Tone::Heading)
            },
        }],
    }];
    for (index, link) in links.iter().enumerate() {
        lines.push(Line {
            spans: vec![
                Span {
                    text: format!("[{}] ", index + 1),
                    style: Style::tone(Tone::Muted),
                },
                Span {
                    text: link.url.clone(),
                    style: Style {
                        underline: true,
                        link: Some(index),
                        ..Style::tone(Tone::Link)
                    },
                },
            ],
        });
    }
    Rendered {
        lines,
        sections: vec![0],
        entries: Vec::new(),
        links: links.to_vec(),
    }
}

fn ansi_codes(style: Style) -> String {
    let mut codes = Vec::new();
    if style.bold {
        codes.push("1");
    }
    if style.italic {
        codes.push("3");
    }
    if style.underline {
        codes.push("4");
    }
    if style.strike {
        codes.push("9");
    }
    codes.push(match style.tone {
        Tone::Plain => "",
        Tone::Heading => "36",
        Tone::Comment => "32",
        Tone::WorkNote => "33",
        Tone::Email => "35",
        Tone::Muted => "90",
        Tone::Code => "36",
        Tone::Link => "34",
    });
    codes.retain(|code| !code.is_empty());
    codes.join(";")
}

/// A block prefix (quote bar or list marker) with its continuation form.
struct Prefix {
    first: Vec<Span>,
    rest: Vec<Span>,
    used: bool,
}

struct Renderer {
    width: usize,
    out: Rendered,
    urls: HashMap<String, usize>,
}

impl Renderer {
    fn separate(&mut self) {
        if self
            .out
            .lines
            .last()
            .is_some_and(|line| !line.plain().trim().is_empty())
        {
            self.out.lines.push(Line::default());
        }
    }

    fn entry(&mut self, entry: &Entry) {
        self.out.entries.push(self.out.lines.len());
        let bold = Style {
            bold: true,
            ..Style::default()
        };
        let muted = Style::tone(Tone::Muted);
        let spans = vec![
            Span {
                text: entry.time.clone(),
                style: bold,
            },
            Span {
                text: " · ".to_owned(),
                style: muted,
            },
            Span {
                text: entry.author.clone(),
                style: Style::default(),
            },
            Span {
                text: " · ".to_owned(),
                style: muted,
            },
            Span {
                text: entry.label.clone(),
                style: Style {
                    bold: true,
                    ..Style::tone(entry.tone)
                },
            },
        ];
        let lines = wrap(&spans, &[], &[], self.width);
        self.out.lines.extend(lines);
    }

    fn register(&mut self, url: &str, text: &str) -> usize {
        if let Some(&index) = self.urls.get(url) {
            if self.out.links[index].text.is_empty() {
                self.out.links[index].text = text.to_owned();
            }
            return index;
        }
        let index = self.out.links.len();
        self.out.links.push(Link {
            text: text.to_owned(),
            url: url.to_owned(),
        });
        self.urls.insert(url.to_owned(), index);
        index
    }

    fn markdown(&mut self, markdown: &str, base: Vec<Span>, anchors: bool) {
        let mut state = MarkdownState {
            base,
            anchors,
            prefixes: Vec::new(),
            current: Vec::new(),
            pending_blank: false,
            wrote: false,
            bold: 0,
            italic: 0,
            strike: 0,
            heading: None,
            anchor_next: false,
            code_block: false,
            link: None,
            link_text: String::new(),
            image: None,
            lists: Vec::new(),
            table: None,
        };
        let options =
            Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
        for event in Parser::new_ext(markdown, options) {
            state.event(self, event);
        }
        state.flush(self);
    }
}

struct Table {
    rows: Vec<(bool, Vec<Vec<Span>>)>,
    row: Vec<Vec<Span>>,
    cell: Vec<Span>,
    head: bool,
}

struct MarkdownState {
    base: Vec<Span>,
    anchors: bool,
    prefixes: Vec<Prefix>,
    current: Vec<Span>,
    pending_blank: bool,
    wrote: bool,
    bold: usize,
    italic: usize,
    strike: usize,
    heading: Option<usize>,
    anchor_next: bool,
    code_block: bool,
    link: Option<usize>,
    link_text: String,
    image: Option<String>,
    /// Next number of each open list (`None` for bullets).
    lists: Vec<Option<u64>>,
    table: Option<Table>,
}

impl MarkdownState {
    fn style(&self) -> Style {
        let heading = self.heading.is_some();
        Style {
            bold: self.bold > 0 || heading,
            italic: self.italic > 0,
            underline: self.link.is_some() || self.heading == Some(1),
            strike: self.strike > 0,
            tone: if self.link.is_some() {
                Tone::Link
            } else if heading {
                Tone::Heading
            } else {
                Tone::Plain
            },
            link: self.link,
        }
    }

    fn event(&mut self, renderer: &mut Renderer, event: Event) {
        match event {
            Event::Start(tag) => self.start(renderer, tag),
            Event::End(tag) => self.end(renderer, tag),
            Event::Text(text) => {
                if let Some(alt) = &mut self.image {
                    alt.push_str(&text);
                } else if self.code_block {
                    let mut lines = text.split('\n').peekable();
                    while let Some(line) = lines.next() {
                        if line.is_empty() && lines.peek().is_none() {
                            break;
                        }
                        self.push(line, Style::tone(Tone::Code));
                        self.line_break(renderer, true);
                    }
                } else {
                    self.text(renderer, &text);
                }
            }
            Event::Code(code) => {
                let style = Style {
                    link: self.link,
                    ..Style::tone(Tone::Code)
                };
                self.push(&code, style);
            }
            Event::InlineHtml(html) | Event::Html(html) => {
                let tag = html.trim().to_ascii_lowercase();
                if matches!(tag.as_str(), "<br>" | "<br/>" | "<br />") {
                    self.line_break(renderer, true);
                } else {
                    for (index, line) in html.trim_end_matches('\n').split('\n').enumerate() {
                        if index > 0 {
                            self.line_break(renderer, true);
                        }
                        self.push(line, Style::tone(Tone::Muted));
                    }
                }
            }
            Event::SoftBreak | Event::HardBreak => self.line_break(renderer, true),
            Event::Rule => {
                self.block_start(renderer);
                let width = renderer.width.saturating_sub(self.prefix_width()).max(1);
                self.push(&"─".repeat(width), Style::tone(Tone::Muted));
                self.line_break(renderer, true);
                self.pending_blank = true;
            }
            Event::TaskListMarker(done) => {
                self.push(if done { "[x] " } else { "[ ] " }, Style::default());
            }
            Event::FootnoteReference(_) | Event::InlineMath(_) | Event::DisplayMath(_) => {}
        }
    }

    fn start(&mut self, renderer: &mut Renderer, tag: Tag) {
        match tag {
            Tag::Paragraph => self.block_start(renderer),
            Tag::Heading { level, .. } => {
                self.block_start(renderer);
                self.heading = Some(level as usize);
                self.anchor_next = self.anchors && self.prefixes.is_empty();
            }
            Tag::BlockQuote(_) => {
                self.block_start(renderer);
                let bar = vec![Span {
                    text: "│ ".to_owned(),
                    style: Style::tone(Tone::Muted),
                }];
                self.prefixes.push(Prefix {
                    first: bar.clone(),
                    rest: bar,
                    used: false,
                });
            }
            Tag::CodeBlock(_) => {
                self.block_start(renderer);
                self.code_block = true;
            }
            Tag::List(start) => {
                if self.lists.is_empty() {
                    self.block_start(renderer);
                } else {
                    self.line_break(renderer, false);
                }
                self.lists.push(start);
            }
            Tag::Item => {
                self.line_break(renderer, false);
                let depth = self.lists.len();
                let marker = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = format!("{number}. ");
                        *number += 1;
                        marker
                    }
                    _ if depth > 1 => "◦ ".to_owned(),
                    _ => "• ".to_owned(),
                };
                let width = marker.width();
                self.prefixes.push(Prefix {
                    first: vec![Span {
                        text: marker,
                        style: Style::tone(Tone::Muted),
                    }],
                    rest: vec![Span {
                        text: " ".repeat(width),
                        style: Style::default(),
                    }],
                    used: false,
                });
            }
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { dest_url, .. } => {
                self.link = safe_url(&dest_url).map(|url| renderer.register(&url, ""));
                self.link_text.clear();
            }
            Tag::Image { .. } => self.image = Some(String::new()),
            Tag::Table(_) => {
                self.block_start(renderer);
                self.table = Some(Table {
                    rows: Vec::new(),
                    row: Vec::new(),
                    cell: Vec::new(),
                    head: false,
                });
            }
            Tag::TableHead => {
                if let Some(table) = &mut self.table {
                    table.head = true;
                }
            }
            Tag::TableRow | Tag::TableCell => {}
            _ => {}
        }
    }

    fn end(&mut self, renderer: &mut Renderer, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.line_break(renderer, false);
                self.pending_blank = true;
            }
            TagEnd::Heading(_) => {
                self.line_break(renderer, false);
                self.heading = None;
                self.anchor_next = false;
                self.pending_blank = true;
            }
            TagEnd::BlockQuote(_) => {
                self.line_break(renderer, false);
                self.prefixes.pop();
                self.pending_blank = true;
            }
            TagEnd::CodeBlock => {
                self.code_block = false;
                self.pending_blank = true;
            }
            TagEnd::List(_) => {
                self.line_break(renderer, false);
                self.lists.pop();
                if self.lists.is_empty() {
                    self.pending_blank = true;
                }
            }
            TagEnd::Item => {
                self.line_break(renderer, false);
                self.prefixes.pop();
            }
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => {
                if let Some(index) = self.link.take() {
                    if renderer.out.links[index].text.is_empty() {
                        renderer.out.links[index].text = self.link_text.trim().to_owned();
                    }
                    self.push(&format!("[{}]", index + 1), Style::tone(Tone::Muted));
                }
            }
            TagEnd::Image => {
                if let Some(alt) = self.image.take() {
                    let alt = alt.trim();
                    let label = if alt.is_empty() {
                        "[image]".to_owned()
                    } else {
                        format!("[image: {alt}]")
                    };
                    self.push(&label, Style::tone(Tone::Muted));
                }
            }
            TagEnd::TableCell => {
                if let Some(table) = &mut self.table {
                    let cell = std::mem::take(&mut table.cell);
                    table.row.push(cell);
                }
            }
            TagEnd::TableHead | TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.row);
                    table.rows.push((table.head, row));
                    table.head = false;
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.table(renderer, table);
                }
                self.pending_blank = true;
            }
            _ => {}
        }
    }

    fn table(&mut self, renderer: &mut Renderer, table: Table) {
        let columns = table
            .rows
            .iter()
            .map(|(_, row)| row.len())
            .max()
            .unwrap_or(0);
        let mut widths = vec![0; columns];
        for (_, row) in &table.rows {
            for (index, cell) in row.iter().enumerate() {
                let width: usize = cell.iter().map(|span| span.text.width()).sum();
                widths[index] = widths[index].max(width);
            }
        }
        let separator = Span {
            text: " │ ".to_owned(),
            style: Style::tone(Tone::Muted),
        };
        for (head, row) in table.rows {
            for (index, mut cell) in row.into_iter().enumerate() {
                if index > 0 {
                    self.current.push(separator.clone());
                }
                let width: usize = cell.iter().map(|span| span.text.width()).sum();
                if head {
                    cell.iter_mut().for_each(|span| span.style.bold = true);
                }
                self.current.extend(cell);
                if index + 1 < columns {
                    self.current.push(Span {
                        text: " ".repeat(widths[index] - width),
                        style: Style::default(),
                    });
                }
            }
            self.line_break(renderer, true);
            if head {
                let rule = widths
                    .iter()
                    .map(|width| "─".repeat(*width))
                    .collect::<Vec<_>>()
                    .join("─┼─");
                self.push(&rule, Style::tone(Tone::Muted));
                self.line_break(renderer, true);
            }
        }
    }

    /// Plain text, with bare `http(s)://` URLs turned into links.
    fn text(&mut self, renderer: &mut Renderer, text: &str) {
        if self.link.is_some() {
            self.link_text.push_str(text);
            self.push(text, self.style());
            return;
        }
        let mut rest = text;
        while let Some((start, end)) = find_bare_url(rest) {
            self.push(&rest[..start], self.style());
            let url = &rest[start..end];
            match safe_url(url) {
                Some(safe) => {
                    let index = renderer.register(&safe, url);
                    let style = Style {
                        underline: true,
                        tone: Tone::Link,
                        link: Some(index),
                        ..self.style()
                    };
                    self.push(url, style);
                    self.push(&format!("[{}]", index + 1), Style::tone(Tone::Muted));
                }
                None => self.push(url, self.style()),
            }
            rest = &rest[end..];
        }
        self.push(rest, self.style());
    }

    fn push(&mut self, text: &str, style: Style) {
        let text = sanitize(text);
        if text.is_empty() {
            return;
        }
        let target = match &mut self.table {
            Some(table) => &mut table.cell,
            None => &mut self.current,
        };
        match target.last_mut() {
            Some(last) if last.style == style => last.text.push_str(&text),
            _ => target.push(Span { text, style }),
        }
    }

    fn prefix_width(&self) -> usize {
        self.base
            .iter()
            .map(|span| span.text.width())
            .sum::<usize>()
            + self
                .prefixes
                .iter()
                .map(|prefix| {
                    prefix
                        .rest
                        .iter()
                        .map(|span| span.text.width())
                        .sum::<usize>()
                })
                .sum::<usize>()
    }

    fn block_start(&mut self, renderer: &mut Renderer) {
        self.line_break(renderer, false);
        if self.pending_blank && self.wrote {
            let mut line = Line {
                spans: self.base.clone(),
            };
            for prefix in &self.prefixes {
                line.spans.extend(prefix.rest.iter().cloned());
            }
            trim_end(&mut line.spans);
            renderer.out.lines.push(line);
        }
        self.pending_blank = false;
    }

    /// Ends the current line; empty lines are only written when `force` is set.
    fn line_break(&mut self, renderer: &mut Renderer, force: bool) {
        if self.table.is_some() && !force {
            return;
        }
        if self.current.is_empty() && !force {
            return;
        }
        let mut first = self.base.clone();
        let mut rest = self.base.clone();
        for prefix in &mut self.prefixes {
            if prefix.used {
                first.extend(prefix.rest.iter().cloned());
            } else {
                first.extend(prefix.first.iter().cloned());
                prefix.used = true;
            }
            rest.extend(prefix.rest.iter().cloned());
        }
        if self.anchor_next {
            renderer.out.sections.push(renderer.out.lines.len());
            self.anchor_next = false;
        }
        let spans = std::mem::take(&mut self.current);
        let mut lines = wrap(&spans, &first, &rest, renderer.width);
        for line in &mut lines {
            trim_end(&mut line.spans);
        }
        renderer.out.lines.extend(lines);
        self.wrote = true;
    }

    fn flush(&mut self, renderer: &mut Renderer) {
        self.line_break(renderer, false);
    }
}

fn trim_end(spans: &mut Vec<Span>) {
    while let Some(last) = spans.last_mut() {
        let trimmed = last.text.trim_end_matches(' ').len();
        last.text.truncate(trimmed);
        if last.text.is_empty() {
            spans.pop();
        } else {
            break;
        }
    }
}

/// Removes control characters (terminal escape injection) and expands tabs.
fn sanitize(text: &str) -> String {
    text.chars()
        .flat_map(|c| match c {
            '\t' => TAB.chars().collect::<Vec<_>>(),
            '\r' | '\n' => vec![' '],
            c if c.is_control() => Vec::new(),
            c => vec![c],
        })
        .collect()
}

/// Accepts http(s) and mailto URLs only; returns the normalized URL.
fn safe_url(url: &str) -> Option<String> {
    let url = Url::parse(url.trim()).ok()?;
    matches!(url.scheme(), "http" | "https" | "mailto").then(|| url.to_string())
}

/// Byte range of the first bare `http(s)://` URL in `text`.
fn find_bare_url(text: &str) -> Option<(usize, usize)> {
    let lower = text.to_ascii_lowercase();
    let mut search = 0;
    loop {
        let start = [
            lower[search..].find("https://"),
            lower[search..].find("http://"),
        ]
        .into_iter()
        .flatten()
        .min()?
            + search;
        let boundary = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let scheme_end = start
            + if lower[start..].starts_with("https") {
                8
            } else {
                7
            };
        let mut end = text[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`'))
            .map_or(text.len(), |offset| start + offset);
        loop {
            let candidate = &text[start..end];
            let Some(last) = candidate.chars().next_back() else {
                break;
            };
            let unbalanced = match last {
                ')' => candidate.matches('(').count() < candidate.matches(')').count(),
                ']' => candidate.matches('[').count() < candidate.matches(']').count(),
                _ => false,
            };
            if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'') || unbalanced {
                end -= last.len_utf8();
            } else {
                break;
            }
        }
        if boundary && end > scheme_end {
            return Some((start, end));
        }
        search = scheme_end.min(text.len());
    }
}

/// Greedy word wrap of styled spans behind the given prefixes.
fn wrap(spans: &[Span], first: &[Span], rest: &[Span], width: usize) -> Vec<Line> {
    let available = |prefix: &[Span]| {
        let used: usize = prefix.iter().map(|span| span.text.width()).sum();
        width.saturating_sub(used).max(MIN_TEXT_WIDTH)
    };
    let push = |line: &mut Line, text: &str, style: Style| match line.spans.last_mut() {
        Some(last) if last.style == style => last.text.push_str(text),
        _ => line.spans.push(Span {
            text: text.to_owned(),
            style,
        }),
    };
    let mut lines = Vec::new();
    let mut line = Line {
        spans: first.to_vec(),
    };
    let mut limit = available(first);
    let mut used = 0;
    let mut wrapped = false;
    let next_line = |lines: &mut Vec<Line>, line: &mut Line, used: &mut usize| {
        lines.push(std::mem::replace(
            line,
            Line {
                spans: rest.to_vec(),
            },
        ));
        *used = 0;
    };

    let tokens = spans.iter().flat_map(|span| {
        split_words(&span.text)
            .into_iter()
            .map(move |word| (word, span.style))
    });
    for (word, style) in tokens {
        let word_width = word.width();
        if word.chars().all(|c| c.is_whitespace() && c != '\u{a0}') {
            if used + word_width <= limit {
                // Wrapped lines do not start with the separating blanks.
                if used > 0 || !wrapped {
                    push(&mut line, word, style);
                    used += word_width;
                }
            } else {
                next_line(&mut lines, &mut line, &mut used);
                limit = available(rest);
                wrapped = true;
            }
            continue;
        }
        if used > 0 && used + word_width > limit {
            next_line(&mut lines, &mut line, &mut used);
            limit = available(rest);
            wrapped = true;
        }
        if word_width <= limit {
            push(&mut line, word, style);
            used += word_width;
            continue;
        }
        let mut piece = String::new();
        for c in word.chars() {
            let char_width = c.width().unwrap_or(0);
            if used + char_width > limit && used > 0 {
                push(&mut line, &piece, style);
                piece.clear();
                next_line(&mut lines, &mut line, &mut used);
                limit = available(rest);
                wrapped = true;
            }
            piece.push(c);
            used += char_width;
        }
        push(&mut line, &piece, style);
    }
    lines.push(line);
    lines
}

/// Splits text into alternating runs of whitespace and non-whitespace.
fn split_words(text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut start = 0;
    let mut blank: Option<bool> = None;
    for (index, c) in text.char_indices() {
        // No-break spaces keep indentation attached to the following word.
        let is_blank = c.is_whitespace() && c != '\u{a0}';
        if blank.is_some_and(|blank| blank != is_blank) {
            words.push(&text[start..index]);
            start = index;
        }
        blank = Some(is_blank);
    }
    if start < text.len() {
        words.push(&text[start..]);
    }
    words
}

/// A document as sanitized HTML with the titles of its section anchors (`section-<n>`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Html {
    pub html: String,
    pub sections: Vec<String>,
    /// Number of timeline entries (anchors `entry-<n>`).
    pub entries: usize,
}

impl Document {
    /// Renders HTML for the GUI. Raw HTML in the Markdown is shown as text, only http(s) and
    /// mailto links are kept, images become their alt text, and bare URLs are linked.
    pub fn to_html(&self) -> Html {
        let mut out = Html::default();
        let mut previous: Option<&Block> = None;
        for block in &self.blocks {
            if matches!(previous, Some(Block::Entry(_))) && !matches!(block, Block::Body { .. }) {
                out.html.push_str("</div>\n");
            }
            match block {
                Block::Markdown(text) => push_markdown_html(&mut out, text, true),
                Block::Entry(entry) => {
                    out.html.push_str(&format!(
                        "<div class=\"entry tone-{}\" id=\"entry-{}\"><div class=\"entry-header\">\
                         <span class=\"time\">{}</span> · <span class=\"author\">{}</span> · \
                         <span class=\"label\">{}</span></div>\n",
                        tone_class(entry.tone),
                        out.entries,
                        escape_html(&entry.time),
                        escape_html(&entry.author),
                        escape_html(&entry.label),
                    ));
                    out.entries += 1;
                }
                Block::Body { markdown, tone } => {
                    let attached = matches!(previous, Some(Block::Entry(_)));
                    out.html.push_str(&format!(
                        "<blockquote class=\"body tone-{}\">\n",
                        tone_class(*tone)
                    ));
                    push_markdown_html(&mut out, markdown, false);
                    out.html.push_str("</blockquote>\n");
                    if attached {
                        out.html.push_str("</div>\n");
                    }
                }
            }
            previous = Some(block);
        }
        if matches!(previous, Some(Block::Entry(_))) {
            out.html.push_str("</div>\n");
        }
        out
    }
}

fn tone_class(tone: Tone) -> &'static str {
    match tone {
        Tone::Plain => "plain",
        Tone::Heading => "heading",
        Tone::Comment => "comment",
        Tone::WorkNote => "work-note",
        Tone::Email => "email",
        Tone::Muted => "muted",
        Tone::Code => "code",
        Tone::Link => "link",
    }
}

/// Escapes text for HTML element content and double-quoted attributes.
pub fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}

fn push_markdown_html(out: &mut Html, markdown: &str, anchors: bool) {
    use pulldown_cmark::{CowStr, LinkType};

    let options =
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    let mut events: Vec<Event> = Vec::new();
    // Whether each open link was kept, so its end tag is dropped as well.
    let mut links: Vec<bool> = Vec::new();
    let mut in_link = 0usize;
    let mut in_image = 0usize;
    let mut heading: Option<String> = None;
    for event in Parser::new_ext(markdown, options) {
        match event {
            Event::Html(text) | Event::InlineHtml(text) => {
                events.push(Event::Text(text));
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => match safe_url(&dest_url) {
                Some(url) => {
                    links.push(true);
                    in_link += 1;
                    events.push(Event::Start(Tag::Link {
                        link_type,
                        dest_url: CowStr::from(url),
                        title,
                        id,
                    }));
                }
                None => links.push(false),
            },
            Event::End(TagEnd::Link) => {
                if links.pop() == Some(true) {
                    in_link -= 1;
                    events.push(Event::End(TagEnd::Link));
                }
            }
            Event::Start(Tag::Image { .. }) => in_image += 1,
            Event::End(TagEnd::Image) => in_image = in_image.saturating_sub(1),
            Event::Start(Tag::Heading {
                level,
                classes,
                attrs,
                ..
            }) if anchors => {
                let id = format!("section-{}", out.sections.len());
                out.sections.push(String::new());
                heading = Some(String::new());
                events.push(Event::Start(Tag::Heading {
                    level,
                    id: Some(CowStr::from(id)),
                    classes,
                    attrs,
                }));
            }
            Event::End(TagEnd::Heading(level)) if anchors => {
                if let (Some(title), Some(last)) = (heading.take(), out.sections.last_mut()) {
                    *last = title.trim().to_owned();
                }
                events.push(Event::End(TagEnd::Heading(level)));
            }
            Event::Text(text) => {
                if let Some(title) = heading.as_mut() {
                    title.push_str(&text);
                }
                if in_link > 0 || in_image > 0 {
                    events.push(Event::Text(text));
                    continue;
                }
                let mut rest: &str = &text;
                while let Some((start, end)) = find_bare_url(rest) {
                    let Some(url) = safe_url(&rest[start..end]) else {
                        break;
                    };
                    if start > 0 {
                        events.push(Event::Text(CowStr::from(rest[..start].to_owned())));
                    }
                    events.push(Event::Start(Tag::Link {
                        link_type: LinkType::Autolink,
                        dest_url: CowStr::from(url),
                        title: CowStr::from(""),
                        id: CowStr::from(""),
                    }));
                    events.push(Event::Text(CowStr::from(rest[start..end].to_owned())));
                    events.push(Event::End(TagEnd::Link));
                    rest = &rest[end..];
                }
                if !rest.is_empty() {
                    events.push(Event::Text(CowStr::from(rest.to_owned())));
                }
            }
            Event::Code(text) => {
                if let Some(title) = heading.as_mut() {
                    title.push_str(&text);
                }
                events.push(Event::Code(text));
            }
            other => events.push(other),
        }
    }
    pulldown_cmark::html::push_html(&mut out.html, events.into_iter());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(rendered: &Rendered) -> Vec<String> {
        rendered.lines.iter().map(Line::plain).collect()
    }

    fn render(markdown: &str, width: usize) -> Rendered {
        let mut document = Document::default();
        document.markdown(markdown);
        document.render(width)
    }

    #[test]
    fn links_are_numbered_deduplicated_and_styled() {
        let rendered = render(
            "See [docs](https://example.invalid/a) and https://example.invalid/b. Again [here](https://example.invalid/a).",
            200,
        );

        assert_eq!(
            plain(&rendered),
            vec!["See docs[1] and https://example.invalid/b[2]. Again here[1]."]
        );
        assert_eq!(
            rendered.links,
            vec![
                Link {
                    text: "docs".into(),
                    url: "https://example.invalid/a".into()
                },
                Link {
                    text: "https://example.invalid/b".into(),
                    url: "https://example.invalid/b".into()
                },
            ]
        );
        let docs = &rendered.lines[0].spans[1];
        assert_eq!(docs.text, "docs");
        assert_eq!(docs.style.link, Some(0));
        assert!(docs.style.underline);
    }

    #[test]
    fn unsafe_links_are_plain_text() {
        let rendered = render("[x](javascript:alert(1)) and file:///etc/passwd", 80);

        assert!(rendered.links.is_empty());
        assert_eq!(plain(&rendered), vec!["x and file:///etc/passwd"]);
    }

    #[test]
    fn bare_urls_drop_trailing_punctuation_but_keep_balanced_parens() {
        assert_eq!(
            find_bare_url("(see https://x.invalid/a_(b).)"),
            Some((5, 28))
        );
        assert_eq!(find_bare_url("nohttps://x.invalid"), None);
        assert_eq!(find_bare_url("https://"), None);
    }

    #[test]
    fn ansi_output_uses_osc8_hyperlinks_only_when_enabled() {
        let rendered = render("[docs](https://example.invalid/a)", 80);

        let linked = to_ansi(&rendered, true);
        assert!(linked.contains("\x1b]8;;https://example.invalid/a\x1b\\"));
        assert!(linked.contains("\x1b]8;;\x1b\\"));
        assert!(!to_ansi(&rendered, false).contains("\x1b]8"));
    }

    #[test]
    fn control_characters_are_removed() {
        let rendered = render("evil \x1b]8;;x\x07 text", 80);

        assert_eq!(plain(&rendered), vec!["evil ]8;;x text"]);
    }

    #[test]
    fn wraps_lists_and_quotes_with_continuation_prefixes() {
        let rendered = render(
            "* one two three four\n  * nested item\n\n> quoted words here",
            16,
        );

        assert_eq!(
            plain(&rendered),
            vec![
                "• one two three",
                "  four",
                "  ◦ nested item",
                "",
                "│ quoted words",
                "│ here",
            ]
        );
    }

    #[test]
    fn formats_headings_emphasis_code_and_tables() {
        let rendered = render(
            "## Title\n\n**bold** *it* ~~gone~~ `code`\n\n| A | Bee |\n|---|---|\n| long | x |",
            80,
        );

        assert_eq!(
            plain(&rendered),
            vec![
                "Title",
                "",
                "bold it gone code",
                "",
                "A    │ Bee",
                "─────┼────",
                "long │ x",
            ]
        );
        assert_eq!(rendered.sections, vec![0]);
        let spans = &rendered.lines[2].spans;
        assert!(spans[0].style.bold);
        assert!(spans.iter().any(|span| span.style.italic));
        assert!(spans.iter().any(|span| span.style.strike));
        assert!(spans.iter().any(|span| span.style.tone == Tone::Code));
    }

    #[test]
    fn records_entry_anchors_and_attaches_bodies() {
        let mut document = Document::default();
        document.markdown("## Conversation\n");
        for author in ["A", "B"] {
            document.entry(Entry {
                time: "t".into(),
                author: author.into(),
                label: "Comment".into(),
                tone: Tone::Comment,
            });
            document.body("hello\nworld", Tone::Comment);
        }

        let rendered = document.render(80);

        assert_eq!(
            plain(&rendered),
            vec![
                "Conversation",
                "",
                "t · A · Comment",
                "│ hello",
                "│ world",
                "",
                "t · B · Comment",
                "│ hello",
                "│ world",
            ]
        );
        assert_eq!(rendered.sections, vec![0]);
        assert_eq!(rendered.entries, vec![2, 6]);
        assert_eq!(
            document.to_markdown(),
            "## Conversation\n**t** · A · *Comment*\n\n> hello\n> world\n\n**t** · B · *Comment*\n\n> hello\n> world\n\n"
        );
    }

    #[test]
    fn escaped_plain_text_renders_verbatim() {
        let text =
            "# not a heading\n1. not a list\n    indented *stars* _under_ <tag> [x](y)\n- dash";

        let rendered = render(&escape_plain(text), 200);

        assert_eq!(
            plain(&rendered),
            vec![
                "# not a heading",
                "1. not a list",
                "\u{a0}\u{a0}\u{a0}\u{a0}indented *stars* _under_ <tag> [x](y)",
                "- dash",
            ]
        );
        assert!(rendered.links.is_empty());
    }

    #[test]
    fn long_words_are_broken() {
        let rendered = render("abcdefghijklmnopqrstuvwxyz", 12);

        assert_eq!(plain(&rendered), vec!["abcdefghijkl", "mnopqrstuvwx", "yz"]);
    }

    #[test]
    fn html_escapes_raw_html_and_keeps_only_safe_links() {
        let mut document = Document::default();
        document.markdown(
            "## Intro\n\n<script>alert(1)</script>\n\n[ok](https://example.invalid/a) \
             [bad](javascript:alert(1)) ![img](https://example.invalid/i.png) see http://example.invalid/b.\n",
        );
        let html = document.to_html();
        assert!(!html.html.contains("<script>"), "{}", html.html);
        assert!(html.html.contains("&lt;script&gt;"), "{}", html.html);
        assert!(
            html.html
                .contains("<a href=\"https://example.invalid/a\">ok</a>"),
            "{}",
            html.html
        );
        assert!(!html.html.contains("javascript:"), "{}", html.html);
        assert!(html.html.contains("bad"));
        assert!(!html.html.contains("<img"), "{}", html.html);
        assert!(
            html.html
                .contains("<a href=\"http://example.invalid/b\">http://example.invalid/b</a>.")
        );
        assert!(
            html.html.contains("<h2 id=\"section-0\">Intro</h2>"),
            "{}",
            html.html
        );
        assert_eq!(html.sections, vec!["Intro".to_owned()]);
    }

    #[test]
    fn html_wraps_entries_with_their_bodies() {
        let mut document = Document::default();
        for author in ["<Ann>", "Bob"] {
            document.entry(Entry {
                time: "2026-01-01 10:00".into(),
                author: author.into(),
                label: "Comment".into(),
                tone: Tone::Comment,
            });
            document.body("Hello *there*", Tone::Comment);
        }
        document.entry(Entry {
            time: "2026-01-02 10:00".into(),
            author: "Cy".into(),
            label: "Field changes".into(),
            tone: Tone::Muted,
        });
        let html = document.to_html();
        assert_eq!(html.entries, 3);
        assert_eq!(html.html.matches("<div class=\"entry ").count(), 3);
        assert_eq!(html.html.matches("<div class=\"entry-header\">").count(), 3);
        // Every entry div and its header div are closed.
        assert_eq!(
            html.html.matches("<div").count(),
            html.html.matches("</div>").count()
        );
        assert!(html.html.contains("&lt;Ann&gt;"));
        assert!(html.html.contains("id=\"entry-2\""));
        assert!(html.html.contains("<em>there</em>"));
    }
}
