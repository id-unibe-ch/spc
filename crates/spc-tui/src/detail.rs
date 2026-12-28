//! Detail pane text: the CLI's metadata table and the shared detail document, rendered
//! for the pane width with section and timeline-entry anchors for navigation.

use ansi_to_tui::IntoText;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};

use crate::tables::{metadata_table, related_table};
use spc_core::activity::ActivityView;
use spc_core::detail::Detail;
use spc_core::markdown::{self, Link, Tone};
use spc_core::presentation::{attachment_label, detail_document, image_label};

/// The rendered pane with line indices of sections and timeline entries.
pub struct RenderedDetail {
    pub text: Text<'static>,
    pub sections: Vec<usize>,
    pub entries: Vec<usize>,
    pub links: Vec<Link>,
}

pub fn render(content: &Detail, view: ActivityView, width: u16, graphics: bool) -> RenderedDetail {
    let width = width.max(20);
    let mut text = Text::default();
    let mut sections = vec![0];
    text.lines.push(Line::from(Span::styled(
        format!(
            "{} · {}",
            content.ticket.number, content.ticket.short_description
        ),
        Style::default().add_modifier(Modifier::BOLD),
    )));
    text.lines.push(Line::default());
    text.extend(ansi(&metadata_table(
        content.kind,
        &content.ticket,
        content.attention,
        Some(width),
    )));
    text.lines.push(Line::default());
    if !content.related.is_empty() {
        sections.push(text.lines.len());
        text.lines.push(Line::from(Span::styled(
            "Related",
            Style::default().add_modifier(Modifier::BOLD),
        )));
        text.extend(ansi(&related_table(&content.related, Some(width))));
        text.lines.push(Line::default());
    }

    let mut document = detail_document(
        content.kind,
        &content.ticket,
        &content.images,
        content.next_states.as_deref(),
        "*Press `t` to move the change on.*\n",
        &content.activity,
        view,
    );
    if !content.attachments.is_empty() {
        let mut attachments = String::from("## Attachments\n\n");
        for (index, attachment) in content.attachments.iter().enumerate() {
            attachments.push_str(&format!("* {}\n", attachment_label(index + 1, attachment)));
        }
        attachments.push_str("\n*Press `D` to open or download an attachment.*\n");
        document.markdown(attachments);
    }
    if !content.images.is_empty() {
        let mut images = String::from("## Images\n\n");
        for (index, image) in content.images.iter().enumerate() {
            images.push_str(&format!("* {}\n", image_label(index + 1, image)));
        }
        images.push('\n');
        images.push_str(if graphics {
            "*Press `i` to view the images, `o` to open one in the browser.*\n"
        } else {
            "*Press `o` to open an image in the browser.*\n"
        });
        document.markdown(images);
    }
    let rendered = document.render(usize::from(width));
    let offset = text.lines.len();
    sections.extend(rendered.sections.iter().map(|line| line + offset));
    let entries = rendered.entries.iter().map(|line| line + offset).collect();
    text.lines.extend(rendered.lines.into_iter().map(line));
    RenderedDetail {
        text,
        sections,
        entries,
        links: rendered.links,
    }
}

fn line(line: markdown::Line) -> Line<'static> {
    Line::from(
        line.spans
            .into_iter()
            .map(|span| Span::styled(span.text, style(span.style)))
            .collect::<Vec<_>>(),
    )
}

fn style(style: markdown::Style) -> Style {
    let mut result = Style::default();
    if let Some(color) = match style.tone {
        Tone::Plain => None,
        Tone::Heading | Tone::Code => Some(Color::Cyan),
        Tone::Comment => Some(Color::Green),
        Tone::WorkNote => Some(Color::Yellow),
        Tone::Email => Some(Color::Magenta),
        Tone::Muted => Some(Color::DarkGray),
        Tone::Link => Some(Color::Blue),
    } {
        result = result.fg(color);
    }
    for (enabled, modifier) in [
        (style.bold, Modifier::BOLD),
        (style.italic, Modifier::ITALIC),
        (style.underline, Modifier::UNDERLINED),
        (style.strike, Modifier::CROSSED_OUT),
    ] {
        if enabled {
            result = result.add_modifier(modifier);
        }
    }
    result
}

fn ansi(rendered: &str) -> Text<'static> {
    rendered
        .into_text()
        .unwrap_or_else(|_| Text::raw(rendered.to_owned()))
}
