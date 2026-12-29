//! Drawing of the three panes, the status bar, and popups.

use ansi_to_tui::IntoText;
use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, BorderType, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table, Wrap,
};
use ratatui_image::Image;

use super::app::{App, BUILTIN_SOURCE_COUNT, Focus, ImageViewer, Modal, kind_label};
use super::bridge::Note;
use super::columns::ColumnDialog;
use super::create::{CreateDialog, Row as CreateRow};
use super::detail;
use super::filter::{self, EMPTY_LABEL, FilterDialog, Row as FilterRow};
use super::picker::Picker;
use super::theme::Theme;
use spc_core::attention::Attention;
use spc_core::columns::ListColumn;
use spc_core::creation::CreateField;
use spc_core::images::ImageRef;
use spc_core::presentation::image_label;
use spc_core::query::{Column, Filter, FilterKind};
use spc_core::saved_lists::{ListEntry, SourceKind};
use spc_core::ticket::{TicketKind, group_heading};

pub fn image_title(index: usize, image: &ImageRef) -> String {
    image_label(index + 1, image)
}

const KEY_HELP: &[(&str, &str)] = &[
    ("", "Navigation and lists"),
    ("Tab / l, Shift-Tab / h", "next / previous pane"),
    ("j k ↑ ↓ PgUp PgDn Home End", "move or scroll"),
    ("Enter", "open the selected pane item"),
    ("r", "reload the list"),
    ("f", "filter (ticket type on mixed lists)"),
    ("s", "sort the list"),
    ("V", "choose and order the list columns"),
    ("/", "full-text search"),
    ("u", "next ticket needing attention"),
    (
        "  ● + ○ •",
        "  customer replied / new / commented after resolution / updated",
    ),
    ("n", "create an incident, case, or change"),
    ("", "Ticket details"),
    ("i", "view images"),
    ("o", "open an image in the browser"),
    ("L", "open a link of the ticket in the browser"),
    ("] / [", "next / previous timeline entry"),
    ("} / {", "next / previous section"),
    ("v", "toggle conversation / full timeline"),
    ("D", "open or download an attachment"),
    ("", "Writable tickets"),
    ("w", "add a work note"),
    ("M", "remind me (work note and calendar event)"),
    ("g", "change the assignment group"),
    ("a", "change the assignee"),
    ("A", "assign to me"),
    ("", "Incident, case, change, and change task"),
    ("W", "add or remove watchers"),
    ("", "Incident and case"),
    ("R", "reply to the customer"),
    ("c", "categorize (service, offering, group)"),
    ("C", "create a change"),
    ("", "Incident, case, and tasks"),
    ("x", "resolve"),
    ("", "Incident and change"),
    ("T", "create a task for the incident or change"),
    ("", "Case"),
    ("I", "create an incident from the case"),
    ("", "Change"),
    ("t", "move a change to its next state"),
    ("p", "edit a plan of a change"),
    ("d", "set the planned start and end of a change"),
    ("S / F", "set the actual start / end of a change"),
    ("", "General"),
    ("?", "this help"),
    ("q / Ctrl-C", "quit"),
];

fn pane(title: impl Into<Line<'static>>, focused: bool, theme: &Theme) -> Block<'static> {
    let block = Block::bordered().title(title);
    if focused {
        block
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(theme.focused_border))
    } else {
        block.border_style(Style::default().fg(theme.unfocused_border))
    }
}

pub fn draw(frame: &mut Frame, app: &mut App, theme: &Theme) {
    let [main, status] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(frame.area());
    let [kinds, list, detail] = Layout::horizontal([
        Constraint::Length(28),
        Constraint::Percentage(55),
        Constraint::Fill(1),
    ])
    .areas(main);

    draw_kinds(frame, app, kinds, theme);
    draw_list(frame, app, list, theme);
    draw_detail(frame, app, detail, theme);
    draw_status(frame, app, status, theme);
    draw_modal(frame, app, theme);
}

fn draw_kinds(frame: &mut Frame, app: &App, area: Rect, theme: &Theme) {
    let mut items = vec![ListItem::new("Built-in").style(Style::default().fg(theme.accent).bold())];
    for (index, source) in app.sources.iter().enumerate() {
        if index == BUILTIN_SOURCE_COUNT {
            items.push(ListItem::new("My lists").style(Style::default().fg(theme.accent).bold()));
        }
        let label = if source.saved.is_some() {
            source.label.clone()
        } else {
            match source.kind {
                SourceKind::Single(kind) => kind_label(kind),
                SourceKind::Queue => source.label.clone(),
                _ => unreachable!("built-in source has a kind"),
            }
        };
        let item = ListItem::new(label);
        items.push(if source.kind == SourceKind::Unsupported {
            item.style(Style::default().fg(theme.disabled))
        } else {
            item
        });
    }
    if app.sources.len() == BUILTIN_SOURCE_COUNT {
        items.push(ListItem::new("My lists").style(Style::default().fg(theme.accent).bold()));
    }
    let selected = app.kind
        + if app.kind < BUILTIN_SOURCE_COUNT {
            1
        } else {
            2
        };
    let mut state = ListState::default().with_selected(Some(selected));
    let list = List::new(items)
        .block(pane(" Sources ", app.focus == Focus::Kinds, theme))
        .highlight_style(theme.selected_style(true));
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_list(frame: &mut Frame, app: &mut App, area: Rect, theme: &Theme) {
    let focused = app.focus == Focus::List;
    let markers: Vec<Option<Attention>> = app.lists[app.kind]
        .rows
        .iter()
        .enumerate()
        .map(|(index, row)| app.row_attention(app.kind, index, row))
        .collect();
    let list = &mut app.lists[app.kind];
    let sort = list.query.sort;
    let arrow = if sort.descending { "▼" } else { "▲" };
    let source = &app.sources[app.kind];
    let order_label = if source.kind == SourceKind::Queue {
        "Oldest first".to_owned()
    } else if !list.sort_overridden
        && (source.kind == SourceKind::Generic
            || source
                .saved
                .as_ref()
                .is_some_and(|saved| saved.has_custom_sort()))
    {
        "Saved order".to_owned()
    } else {
        format!("{} {arrow}", sort.column.label())
    };
    let title = format!(" {} · {order_label} ", source.label);
    let state = if list.loading {
        "loading…".to_owned()
    } else if list.exhausted {
        format!("{} shown", list.rows.len())
    } else {
        format!("{}+ shown", list.rows.len())
    };
    let summary = if source.kind == SourceKind::Queue {
        "all eligible tickets".to_owned()
    } else {
        filter::summary(&list.query)
    };
    let summary = if source.saved.is_some() {
        format!("saved · {summary}")
    } else {
        summary
    };
    let block =
        pane(title, focused, theme).title_bottom(Line::from(format!(" {summary} · {state} ")));
    let inner = block.inner(area);
    app.list_height = usize::from(inner.height.saturating_sub(1));

    if let Some(error) = &list.error
        && list.rows.is_empty()
    {
        let paragraph = Paragraph::new(Span::styled(
            error.clone(),
            Style::default().fg(theme.error),
        ))
        .wrap(Wrap { trim: false });
        frame.render_widget(paragraph.block(block), area);
        return;
    }
    if list.rows.is_empty() && !list.loading {
        let message = format!("No tickets match {}.", source.label);
        frame.render_widget(Paragraph::new(message).block(block), area);
        return;
    }

    let columns = app.columns.visible(match source.kind {
        SourceKind::Single(kind) => Some(kind),
        SourceKind::Mixed | SourceKind::Queue | SourceKind::Generic | SourceKind::Unsupported => {
            None
        }
    });
    let header = Row::new(columns.iter().map(|column| {
        // The attention marker is one cell wide.
        match column {
            ListColumn::Attention => Cell::from(""),
            column => Cell::from(column.label()).bold(),
        }
    }));
    let rows = list
        .rows
        .iter()
        .zip(markers)
        .enumerate()
        .map(|(index, (row, attention))| {
            let previous = index
                .checked_sub(1)
                .map(|previous| list.rows[previous].groups());
            let heading = group_heading(row.groups(), previous);
            let marker = match attention {
                Some(attention @ Attention::Reply) => Span::styled(
                    attention.marker(),
                    Style::default().fg(theme.warning).bold(),
                ),
                Some(attention @ Attention::New) => {
                    Span::styled(attention.marker(), Style::default().fg(theme.accent))
                }
                Some(attention @ Attention::ResolvedReply) => {
                    Span::styled(attention.marker(), Style::default().fg(theme.warning))
                }
                Some(attention) => Span::raw(attention.marker()),
                None => Span::raw(""),
            };
            let heading_column = if columns.contains(&ListColumn::ShortDescription) {
                ListColumn::ShortDescription
            } else {
                columns
                    .iter()
                    .copied()
                    .find(|column| *column != ListColumn::Attention)
                    .unwrap_or(ListColumn::Attention)
            };
            let cells = columns.iter().map(|column| {
                let value = match column {
                    ListColumn::Attention => Line::from(marker.clone()),
                    column => Line::from(match row {
                        ListEntry::Ticket(row) => column.text(row.kind, &row.summary),
                        ListEntry::Generic(record) => match column.id() {
                            "number" => record.label().to_owned(),
                            "short-description" => record.description().to_owned(),
                            "type" => record.table.clone(),
                            id => record
                                .values
                                .get(&id.replace('-', "_"))
                                .cloned()
                                .unwrap_or_default(),
                        },
                    }),
                };
                if let Some(heading) = &heading {
                    let label = if *column == heading_column {
                        Line::from(heading.clone()).style(Style::default().fg(theme.accent).bold())
                    } else {
                        Line::default()
                    };
                    Cell::from(Text::from(vec![label, value]))
                } else {
                    Cell::from(value)
                }
            });
            Row::new(cells).height(if heading.is_some() { 2 } else { 1 })
        });
    let widths = columns.iter().map(|column| match column {
        ListColumn::Number | ListColumn::Priority => Constraint::Length(12),
        ListColumn::Type if source.kind == SourceKind::Single(TicketKind::Outage) => {
            Constraint::Length(12)
        }
        ListColumn::Type | ListColumn::State => Constraint::Length(11),
        ListColumn::Attention => Constraint::Length(1),
        ListColumn::Begin | ListColumn::End => Constraint::Length(19),
        ListColumn::ShortDescription => Constraint::Fill(3),
        _ => Constraint::Fill(2),
    });
    let highlight = if focused {
        theme.selected_style(true)
    } else {
        theme.selected_style(false)
    };
    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .column_spacing(1)
        .row_highlight_style(highlight);
    frame.render_stateful_widget(table, area, &mut list.table);
}

fn draw_detail(frame: &mut Frame, app: &mut App, area: Rect, theme: &Theme) {
    let focused = app.focus == Focus::Detail;
    let graphics = app.graphics();
    if let Some(view) = &app.generic_detail {
        let block = pane(format!(" {} ", view.label), focused, theme);
        app.detail_height = usize::from(block.inner(area).height);
        let content = if let Some(error) = &view.error {
            format!("Could not load record: {error}")
        } else if let Some(record) = &view.record {
            record
                .values
                .iter()
                .map(|(field, value)| format!("{}: {value}\n", field.replace('_', " ")))
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            "Loading…".to_owned()
        };
        frame.render_widget(
            Paragraph::new(content)
                .block(block)
                .wrap(Wrap { trim: false })
                .scroll((view.scroll as u16, 0)),
            area,
        );
        return;
    }
    let Some(view) = &mut app.detail else {
        let block = pane(" Detail ", focused, theme);
        frame.render_widget(Paragraph::new("No ticket selected.").block(block), area);
        return;
    };
    let suffix = if view.loading { " (loading…)" } else { "" };
    let block = pane(format!(" {}{suffix} ", view.number), focused, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    app.detail_height = usize::from(inner.height);

    if let Some(error) = &view.error {
        let text = format!("Could not load {}: {error}", view.number);
        frame.render_widget(
            Paragraph::new(Span::styled(text, Style::default().fg(theme.error)))
                .wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }
    let Some(content) = &view.content else {
        frame.render_widget(Paragraph::new("Loading…".dim()), inner);
        return;
    };
    let activity_view = app.activity_view;
    if view
        .cache
        .as_ref()
        .is_none_or(|(width, cached, _)| *width != inner.width || *cached != activity_view)
    {
        view.cache = Some((
            inner.width,
            activity_view,
            detail::render(content, activity_view, inner.width, graphics),
        ));
    }
    let (_, _, rendered) = view.cache.as_ref().expect("cache was filled");
    let text = &rendered.text;
    let max = text.lines.len().saturating_sub(usize::from(inner.height));
    view.scroll = view.scroll.min(max);
    let visible: Vec<Line> = text
        .lines
        .iter()
        .skip(view.scroll)
        .take(usize::from(inner.height))
        .cloned()
        .collect();
    frame.render_widget(Paragraph::new(visible), inner);
}

fn note_span(note: &Note, theme: &Theme) -> Span<'static> {
    match note {
        Note::Info(text) => Span::raw(text.clone()),
        Note::Warning(text) => {
            Span::styled(format!("⚠ {text}"), Style::default().fg(theme.warning))
        }
    }
}

fn draw_status(frame: &mut Frame, app: &App, area: Rect, theme: &Theme) {
    let hints = "? help · f filter · s sort · / search · r reload · q quit ";
    let [left, right] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(hints.chars().count() as u16),
    ])
    .areas(area);
    let status = if let Some(action) = &app.action {
        Line::from(Span::styled(
            format!(" ⏳ {action}…"),
            Style::default().fg(theme.accent),
        ))
    } else if let Some(note) = &app.status {
        Line::from(vec![Span::raw(" "), note_span(note, theme)])
    } else {
        Line::default()
    };
    frame.render_widget(Paragraph::new(status), left);
    frame.render_widget(Paragraph::new(hints.dim()), right);
}

/// A centered popup area of at most `width` × `height` cells.
fn popup(area: Rect, width: u16, height: u16) -> Rect {
    let [area] = Layout::horizontal([Constraint::Length(width.min(area.width))])
        .flex(Flex::Center)
        .areas(area);
    let [area] = Layout::vertical([Constraint::Length(height.min(area.height))])
        .flex(Flex::Center)
        .areas(area);
    area
}

fn draw_modal(frame: &mut Frame, app: &mut App, theme: &Theme) {
    let area = frame.area();
    let Some(modal) = &mut app.modal else {
        return;
    };
    match modal {
        Modal::Help(scroll) => {
            let lines: Vec<Line> = KEY_HELP
                .iter()
                .map(|(keys, action)| {
                    if keys.is_empty() {
                        Line::from(Span::styled(
                            *action,
                            Style::default().fg(theme.accent).bold(),
                        ))
                    } else {
                        Line::from(vec![
                            Span::styled(format!("{keys:<28}"), Style::default().bold()),
                            Span::raw(*action),
                        ])
                    }
                })
                .collect();
            let rect = popup(area, 70, lines.len() as u16 + 2);
            *scroll = (*scroll).min(
                lines
                    .len()
                    .saturating_sub(rect.height.saturating_sub(2) as usize),
            );
            frame.render_widget(Clear, rect);
            frame.render_widget(
                Paragraph::new(lines).scroll((*scroll as u16, 0)).block(
                    Block::bordered()
                        .title(" Keys ")
                        .title_bottom(" ↑/↓ scroll · Esc close "),
                ),
                rect,
            );
        }
        Modal::Search(input) => {
            let rect = popup(area, 70, 4);
            frame.render_widget(Clear, rect);
            let lines = vec![
                Line::from(format!("{}█", input.text)),
                Line::from("Enter search · empty clears · Esc cancel".dim()),
            ];
            frame.render_widget(
                Paragraph::new(lines).block(Block::bordered().title(" Full-text search ")),
                rect,
            );
        }
        Modal::Input { title, input, .. } => {
            let rect = popup(area, 70, 4);
            frame.render_widget(Clear, rect);
            let lines = vec![
                Line::from(format!("{}█", input.text)),
                Line::from("Enter accept · Esc cancel".dim()),
            ];
            frame.render_widget(
                Paragraph::new(lines).block(Block::bordered().title(format!(" {title} "))),
                rect,
            );
        }
        Modal::Sort(picker)
        | Modal::CreateKind(picker)
        | Modal::OpenImage(picker)
        | Modal::OpenLink(picker, _)
        | Modal::Attachments(picker)
        | Modal::AttachmentAction { picker, .. }
        | Modal::Pick { picker, .. } => {
            draw_picker(frame, picker, area, theme);
        }
        Modal::Columns(dialog) => draw_columns(frame, dialog, area, theme),
        Modal::Filter(dialog) => draw_filter(frame, dialog, area, theme),
        Modal::Create(dialog) => draw_create(frame, dialog, area, theme),
        Modal::Confirm {
            preview,
            prompt,
            scroll,
            ..
        } => {
            let rect = popup(area, 100, area.height.saturating_sub(4));
            frame.render_widget(Clear, rect);
            let block = Block::bordered()
                .title(" Confirm ")
                .title_bottom(Line::from(format!(" {prompt} [y/N] ")).bold());
            let text = preview
                .as_str()
                .into_text()
                .unwrap_or_else(|_| Text::raw(preview.clone()));
            let paragraph = Paragraph::new(text)
                .wrap(Wrap { trim: false })
                .scroll((*scroll as u16, 0))
                .block(block);
            frame.render_widget(paragraph, rect);
        }
        Modal::Message {
            title,
            notes,
            scroll,
        } => {
            let lines: Vec<Line> = notes
                .iter()
                .map(|note| Line::from(note_span(note, theme)))
                .collect();
            let rect = popup(area, 90, lines.len() as u16 * 2 + 4);
            frame.render_widget(Clear, rect);
            let block = Block::bordered()
                .title(format!(" {title} "))
                .title_bottom(" Enter/Esc close ");
            frame.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .scroll((*scroll as u16, 0))
                    .block(block),
                rect,
            );
        }
        Modal::Images(viewer) => draw_viewer(frame, viewer, area, theme),
    }
}

fn draw_viewer(frame: &mut Frame, viewer: &mut ImageViewer, area: Rect, theme: &Theme) {
    let rect = popup(
        area,
        area.width.saturating_sub(4),
        area.height.saturating_sub(2),
    );
    frame.render_widget(Clear, rect);
    let position = format!(" {}/{} ", viewer.index + 1, viewer.count);
    let block = Block::bordered()
        .title(format!(" {} ", viewer.name))
        .title(Line::from(position).right_aligned())
        .title_bottom(" ←/→ previous/next · o open in browser · Esc close ");
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    viewer.area = Some(inner);
    if let Some(error) = &viewer.error {
        frame.render_widget(
            Paragraph::new(Span::styled(
                error.clone(),
                Style::default().fg(theme.error),
            ))
            .wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }
    match &viewer.protocol {
        Some((rendered, protocol)) if *rendered == inner => {
            frame.render_widget(Image::new(protocol), inner);
        }
        _ => frame.render_widget(Paragraph::new("Loading image…".dim()), inner),
    }
}

fn draw_columns(frame: &mut Frame, dialog: &ColumnDialog, area: Rect, theme: &Theme) {
    let rect = popup(area, 60, dialog.rows.len() as u16 + 2);
    frame.render_widget(Clear, rect);
    let items: Vec<ListItem> = dialog
        .rows
        .iter()
        .map(|(column, shown)| {
            let mark = if *shown { "[x]" } else { "[ ]" };
            ListItem::new(format!("{mark} {}", column.label()))
        })
        .collect();
    let mut state = ListState::default().with_selected(Some(dialog.cursor));
    let list = List::new(items)
        .block(
            Block::bordered()
                .title(" Columns ")
                .title_bottom(" Space toggle · J/K move · r reset · Enter save "),
        )
        .highlight_style(theme.selected_style(true));
    frame.render_stateful_widget(list, rect, &mut state);
}

fn draw_picker(frame: &mut Frame, picker: &Picker, area: Rect, theme: &Theme) {
    let rows = picker.rows();
    let height = (rows.len() as u16 + 5).clamp(8, area.height.saturating_sub(4).max(8));
    let rect = popup(area, 80, height);
    frame.render_widget(Clear, rect);
    let hint = if picker.is_multi() {
        " Space/Tab toggle · Enter done · Esc cancel "
    } else {
        " Enter select · Esc cancel "
    };
    let block = Block::bordered()
        .title(format!(" {} ", picker.title))
        .title_bottom(hint);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let [query, list] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(inner);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("› ", Style::default().fg(theme.accent)),
            Span::raw(format!("{}█", picker.query.text)),
        ])),
        query,
    );
    if picker.loading {
        frame.render_widget(Paragraph::new("Loading…".dim()), list);
        return;
    }
    let mut items: Vec<ListItem> = rows
        .iter()
        .map(|(item, checked)| {
            if picker.is_multi() {
                let mark = if *checked { "[x] " } else { "[ ] " };
                ListItem::new(format!("{mark}{}", item.label))
            } else {
                ListItem::new(item.label.clone())
            }
        })
        .collect();
    if items.is_empty() {
        items.push(ListItem::new("No matches.".dim()));
    }
    let [list, hint] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(u16::from(picker.hint.is_some())),
    ])
    .areas(list);
    let mut state = ListState::default().with_selected((!rows.is_empty()).then_some(picker.cursor));
    frame.render_stateful_widget(
        List::new(items).highlight_style(theme.selected_style(true)),
        list,
        &mut state,
    );
    if let Some(text) = &picker.hint {
        frame.render_widget(Paragraph::new(text.clone().dim()), hint);
    }
}

fn draw_filter(frame: &mut Frame, dialog: &FilterDialog, area: Rect, theme: &Theme) {
    let rows = dialog.rows();
    let rect = popup(area, 90, rows.len() as u16 + 4);
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .title(" Filter ")
        .title_bottom(" Enter edit/toggle · Tab operator · Del clear · a apply · Esc cancel ");
    let lines: Vec<Line> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let selected = index == dialog.cursor;
            let line = match row {
                FilterRow::Active => {
                    let mark = if dialog.active_only() { "x" } else { " " };
                    Line::from(format!("[{mark}] Active tickets only"))
                }
                FilterRow::Apply => Line::from("[ Apply ]".bold()),
                FilterRow::TicketType => Line::from(format!(
                    "Ticket type         {}",
                    dialog.ticket_type().map_or("All", |kind| kind.plural())
                )),
                FilterRow::Attention => Line::from(format!(
                    "Attention           {}",
                    dialog.attention().map_or("Any", Attention::label)
                )),
                FilterRow::Column(Column::State) if !dialog.state_enabled() => {
                    Line::from("    State             (select a ticket type first)".dim())
                }
                FilterRow::Column(column) => filter_line(dialog, *column, selected),
            };
            if selected {
                line.patch_style(theme.selected_style(true))
            } else {
                line
            }
        })
        .collect();
    let mut all = lines;
    all.insert(0, Line::default());
    frame.render_widget(Paragraph::new(all).block(block), rect);
    if let Some((_, picker)) = &dialog.multi {
        draw_picker(frame, picker, area, theme);
    }
}

fn draw_create(frame: &mut Frame, dialog: &CreateDialog, area: Rect, theme: &Theme) {
    let rows = dialog.rows();
    let mut lines = vec![Line::default()];
    for (index, row) in rows.iter().enumerate() {
        let line = match row {
            CreateRow::TicketType => Line::from(format!(
                "  {:<22}{}  (←/→ change)",
                "Ticket type",
                kind_label(dialog.kind)
            )),
            CreateRow::Submit => Line::from("  [ Create… ]".bold()),
            CreateRow::Field(field) => create_line(dialog, *field, index == dialog.cursor),
        };
        lines.push(if index == dialog.cursor {
            line.patch_style(theme.selected_style(true))
        } else {
            line
        });
    }
    if dialog.form.is_none() && dialog.error.is_none() {
        lines.push(Line::from(
            format!("  Loading the new {} form…", dialog.kind.noun()).dim(),
        ));
    }
    if let Some(error) = &dialog.error {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            format!("  {error}"),
            Style::default().fg(theme.error),
        )));
    }
    lines.push(Line::default());
    lines.push(Line::from(
        "  * mandatory · the record is previewed before it is created".dim(),
    ));
    let rect = popup(area, 100, lines.len() as u16 + 2);
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .title(format!(" New {} ", dialog.kind.noun()))
        .title_bottom(" Enter edit/choose · Del clear · ↑/↓ move · Esc cancel ");
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        rect,
    );
    if let Some(open) = &dialog.picker {
        draw_picker(frame, &open.picker, area, theme);
    }
}

fn create_line(dialog: &CreateDialog, field: CreateField, selected: bool) -> Line<'static> {
    let mark = if dialog.required(field) { "*" } else { " " };
    let label = format!("{mark} {:<22}", dialog.label(field));
    let value = match (&dialog.editing, field) {
        (Some(input), CreateField::ShortDescription) if selected => {
            return Line::from(format!("{label}{}█", input.text));
        }
        (Some(input), field) if selected && field.is_time() => {
            return Line::from(format!("{label}{}█", input.text));
        }
        (_, CreateField::Description) => {
            let text = &dialog.draft.description;
            match text.lines().next() {
                Some(first) if text.lines().nth(1).is_some() => {
                    format!("{first} … ({} lines)", text.lines().count())
                }
                Some(first) => first.to_owned(),
                None => String::new(),
            }
        }
        _ => dialog.draft.display(field),
    };
    if value.is_empty() {
        let hint = match field {
            CreateField::Description => "- (Enter opens $EDITOR)",
            field if field.is_time() => "- (Enter: YYYY-MM-DD HH:MM local time)",
            field if field.is_searched() => "- (Enter, then type to search)",
            _ => "-",
        };
        Line::from(vec![Span::raw(label), Span::raw(hint).dim()])
    } else {
        Line::from(format!("{label}{value}"))
    }
}

fn filter_line(dialog: &FilterDialog, column: Column, selected: bool) -> Line<'static> {
    let label = format!("{:<18}", column.label());
    match column.filter_kind() {
        Some(FilterKind::Text) => {
            let operator = format!("{:<12}", dialog.operator(column).label());
            let value = match (&dialog.editing, dialog.filter(column)) {
                (Some(input), _) if selected => format!("{}█", input.text),
                (_, Some(Filter::Text(filter))) if !filter.value.is_empty() => {
                    format!("\"{}\"", filter.value)
                }
                _ => "any".to_owned(),
            };
            Line::from(format!("    {label}{operator}{value}"))
        }
        _ => {
            let value = dialog
                .filter(column)
                .map_or_else(|| "any".to_owned(), |filter| filter.describe(EMPTY_LABEL));
            Line::from(format!("    {label}{:<12}{value}", "is one of"))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;
    use tokio::sync::mpsc;

    use super::*;
    use crate::app::{KINDS, Message};
    use spc_core::attention::Attention;
    use spc_core::client::{CurrentUser, ServiceNowClient};
    use spc_core::credentials::LoginProfile;
    use spc_core::query::ListQuery;
    use spc_core::queue::QueueEntry;
    use spc_core::saved_lists::SavedList;
    use spc_core::ticket::{ListedTicket, TicketKind, TicketSummary};

    fn screen(terminal: &Terminal<TestBackend>) -> String {
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        buffer
            .content
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn help_scrolls_to_ticket_specific_shortcuts() {
        let profile = LoginProfile::new(
            "https://portal.invalid".into(),
            "token".into(),
            "activity".into(),
        );
        let client = Arc::new(ServiceNowClient::new(&profile).unwrap());
        let user: CurrentUser = serde_json::from_str("{}").unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut app = App::new(client, tx, &user, None);
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        app.modal = Some(Modal::Help(usize::MAX));
        terminal
            .draw(|frame| draw(frame, &mut app, &Theme::default()))
            .unwrap();
        let text = screen(&terminal);
        assert!(text.contains("Change"));
        assert!(text.contains("move a change to its next state"));
        assert!(text.contains("quit"));
    }

    #[test]
    fn grouped_rows_render_once_per_group_without_changing_selection() {
        let profile = LoginProfile::new(
            "https://portal.invalid".into(),
            "token".into(),
            "activity".into(),
        );
        let client = Arc::new(ServiceNowClient::new(&profile).unwrap());
        let user: CurrentUser = serde_json::from_str("{}").unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut app = App::new(client, tx, &user, None);
        app.columns.tickets = vec![ListColumn::Number, ListColumn::ShortDescription];
        for (number, state) in [("INC1", "New"), ("INC2", "New"), ("INC3", "Closed")] {
            let mut row = ListedTicket::from_summary(
                TicketKind::Incident,
                TicketSummary {
                    number: number.into(),
                    short_description: "Example".into(),
                    ..TicketSummary::default()
                },
            );
            row.groups.push(spc_core::ticket::GroupValue {
                field: "state".into(),
                value: state.into(),
                display: state.into(),
            });
            app.lists[0].rows.push(row.into());
        }
        app.lists[0].table.select(Some(1));
        let mut terminal = Terminal::new(TestBackend::new(160, 30)).unwrap();
        terminal
            .draw(|frame| draw(frame, &mut app, &Theme::default()))
            .unwrap();
        let text = screen(&terminal);
        assert_eq!(text.matches("state: New").count(), 1);
        assert_eq!(text.matches("state: Closed").count(), 1);
        assert_eq!(app.lists[0].table.selected(), Some(1));
    }

    #[test]
    fn draws_three_panes_and_the_filter_dialog() {
        let profile = LoginProfile::new(
            "https://portal.invalid".into(),
            "token".into(),
            "activity".into(),
        );
        let client = Arc::new(ServiceNowClient::new(&profile).unwrap());
        let user: CurrentUser = serde_json::from_str("{}").unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut app = App::new(client, tx, &user, None);
        let theme = Theme {
            focused_border: Color::Rgb(243, 169, 50),
            ..Theme::default()
        };
        app.focus = Focus::Kinds;
        let row: TicketSummary = serde_json::from_str(
            r#"{"number":"INC0001","short_description":"Printer jam","state":"New","priority":"3","assignment_group":{"display_value":"Desk"}}"#,
        )
        .unwrap();
        app.lists[0]
            .rows
            .push(ListedTicket::from_summary(TicketKind::Incident, row).into());
        app.lists[0].table.select(Some(0));

        let mut terminal = Terminal::new(TestBackend::new(160, 30)).unwrap();
        terminal
            .draw(|frame| draw(frame, &mut app, &theme))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(0, 0)].fg, theme.focused_border);
        let text = screen(&terminal);
        for expected in [
            "Incidents",
            "UniBe cases",
            "INC0001",
            "Printer jam",
            "Desk",
            "No ticket selected.",
            "active · 1+ shown",
            "? help",
        ] {
            assert!(text.contains(expected), "{expected} missing in\n{text}");
        }

        let defaults = app.columns.clone();
        app.columns.tickets = vec![ListColumn::Number, ListColumn::ShortDescription];
        terminal
            .draw(|frame| draw(frame, &mut app, &theme))
            .unwrap();
        let text = screen(&terminal);
        assert!(text.contains("Printer jam"));
        assert!(!text.contains("Desk"), "{text}");
        assert!(!text.contains("Priority"), "{text}");
        app.columns = defaults;

        app.handle(crate::Message::MyListsLoaded(Ok(vec![
            SavedList {
                sys_id: String::new(),
                title: "Assigned".into(),
                table: "task".into(),
                condition: String::new(),
                fixed_query: String::new(),
            },
            SavedList {
                sys_id: String::new(),
                title: "Requests".into(),
                table: "sc_req_item".into(),
                condition: String::new(),
                fixed_query: String::new(),
            },
        ])));
        terminal
            .draw(|frame| draw(frame, &mut app, &theme))
            .unwrap();
        let text = screen(&terminal);
        assert!(text.contains("Built-in"));
        assert!(text.contains("My lists"));
        assert!(text.contains("Assigned"));
        assert!(text.contains("Requests"));
        app.kind = BUILTIN_SOURCE_COUNT;
        app.lists[BUILTIN_SOURCE_COUNT].rows.push(
            ListedTicket::from_summary(
                TicketKind::UniBeCase,
                serde_json::from_str(r#"{"number":"UniBe0001","short_description":"Case row"}"#)
                    .unwrap(),
            )
            .into(),
        );
        app.lists[BUILTIN_SOURCE_COUNT].table.select(Some(0));
        terminal
            .draw(|frame| draw(frame, &mut app, &theme))
            .unwrap();
        let text = screen(&terminal);
        assert!(text.contains("Type"));
        assert!(text.contains("UniBe case"));
        assert!(text.contains("UniBe0001"));

        let queue_index = KINDS.len();
        let mut summary: TicketSummary = serde_json::from_value(serde_json::json!({
            "number": "INC0000002",
            "short_description": "Queue incident",
        }))
        .unwrap();
        summary.tracking.sys_id = "11111111111111111111111111111111".into();
        app.kind = queue_index;
        app.handle(Message::QueueLoaded {
            index: queue_index,
            generation: 0,
            result: Ok(vec![QueueEntry {
                ticket: ListedTicket::from_summary(TicketKind::Incident, summary),
                attention: Attention::Updated,
            }]),
        });
        terminal
            .draw(|frame| draw(frame, &mut app, &theme))
            .unwrap();
        let text = screen(&terminal);
        assert!(text.contains("Oldest first"));
        assert!(text.contains("all eligible tickets"));
        assert!(text.contains("Type"));
        assert!(text.contains("Incident"));
        assert!(text.contains("•"));

        app.modal = Some(Modal::Filter(Box::new(FilterDialog::new(
            &ListQuery::active(),
            false,
        ))));
        terminal
            .draw(|frame| draw(frame, &mut app, &theme))
            .unwrap();
        let text = screen(&terminal);
        for expected in [
            "[x] Active tickets only",
            "Short description",
            "Assigned to",
            "[ Apply ]",
        ] {
            assert!(text.contains(expected), "{expected} missing in\n{text}");
        }

        app.modal = Some(Modal::Filter(Box::new(FilterDialog::new(
            &ListQuery::default(),
            true,
        ))));
        terminal
            .draw(|frame| draw(frame, &mut app, &theme))
            .unwrap();
        let text = screen(&terminal);
        assert!(text.contains("Ticket type         All"));
        assert!(text.contains("select a ticket type first"));

        let mut dialog = CreateDialog::new(TicketKind::Incident);
        dialog.form_loaded(
            spc_core::creation::parse_create_form(
                spc_core::creation::tests::INCIDENT_FORM.as_bytes(),
                TicketKind::Incident,
            )
            .unwrap(),
        );
        app.modal = Some(Modal::Create(Box::new(dialog)));
        terminal
            .draw(|frame| draw(frame, &mut app, &theme))
            .unwrap();
        let text = screen(&terminal);
        for expected in [
            "New incident",
            "Ticket type           Incidents",
            "* Channel",
            "* Competence Center",
            "  Affected user",
            "(Enter opens $EDITOR)",
            "[ Create… ]",
        ] {
            assert!(text.contains(expected), "{expected} missing in\n{text}");
        }
    }
}
