//! Detail pane text: the CLI's metadata table and Markdown sections, rendered
//! for the pane width and converted from ANSI to ratatui text.

use ansi_to_tui::IntoText;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use termimad::MadSkin;

use super::app::Detail;
use crate::commands::ticket::{
    activity_section, close_sections, description_section, image_label, metadata_table,
    next_states_section, related_table,
};

pub fn render(content: &Detail, width: u16, graphics: bool) -> Text<'static> {
    let width = width.max(20);
    let mut text = Text::default();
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
        text.lines.push(Line::from(Span::styled(
            "Related",
            Style::default().add_modifier(Modifier::BOLD),
        )));
        text.extend(ansi(&related_table(&content.related, Some(width))));
        text.lines.push(Line::default());
    }

    let mut markdown = description_section(content.kind, &content.ticket, &content.images);
    if content.kind.shows_close_sections() {
        markdown.push_str(&close_sections(content.kind, &content.ticket));
        if let Some(states) = &content.next_states {
            markdown.push_str(&next_states_section(states));
            markdown.push_str("\n*Press `t` to move the change on.*\n");
        }
    }
    markdown.push('\n');
    markdown.push_str(&activity_section(&content.activity));
    if !content.images.is_empty() {
        markdown.push_str("\n## Images\n\n");
        for (index, image) in content.images.iter().enumerate() {
            markdown.push_str(&format!("* {}\n", image_label(index + 1, image)));
        }
        markdown.push('\n');
        markdown.push_str(if graphics {
            "*Press `i` to view the images, `o` to open one in the browser.*\n"
        } else {
            "*Press `o` to open an image in the browser.*\n"
        });
    }
    let rendered = MadSkin::default()
        .text(&markdown, Some(usize::from(width)))
        .to_string();
    text.extend(ansi(&rendered));
    text
}

fn ansi(rendered: &str) -> Text<'static> {
    rendered
        .into_text()
        .unwrap_or_else(|_| Text::raw(rendered.to_owned()))
}
