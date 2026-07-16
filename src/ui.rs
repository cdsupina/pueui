//! Rendering. Pure function of the App state — testable with TestBackend.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap};

use crate::app::{App, Modal};
use crate::pueue::{Kind, Outcome, fmt_secs};

pub fn draw(f: &mut Frame, app: &App) {
    let area = f.area();
    if app.fullscreen_log {
        draw_log(f, app, area);
    } else {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(5),
                Constraint::Percentage(38),
                Constraint::Length(1),
            ])
            .split(area);
        draw_header(f, app, chunks[0]);
        draw_table(f, app, chunks[1]);
        draw_log(f, app, chunks[2]);
        draw_footer(f, app, chunks[3]);
    }

    match &app.modal {
        Modal::None => {}
        Modal::Help => draw_help(f, area),
        Modal::Confirm { prompt, .. } => draw_dialog(f, area, "confirm", prompt, Color::Red),
        Modal::Add { input } => draw_dialog(
            f,
            area,
            "add task (Enter to queue, Esc to cancel)",
            &format!("$ {input}▏"),
            Color::Cyan,
        ),
    }
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let mut spans = vec![Span::styled(" pueui ", Style::new().bold().fg(Color::Cyan))];
    for (i, name) in app.group_names().iter().enumerate() {
        let selected = i == app.filter;
        let (paused, parallel) = app
            .state
            .as_ref()
            .and_then(|s| s.groups.get(name))
            .map(|g| (g.status == "Paused", g.parallel_tasks))
            .unwrap_or((false, 0));
        let label = if i == 0 {
            " All ".to_string()
        } else if paused {
            format!(" {name}⏸{parallel} ")
        } else {
            format!(" {name}·{parallel} ")
        };
        let mut style = if paused {
            Style::new().fg(Color::Yellow)
        } else {
            Style::new().fg(Color::Green)
        };
        if i == 0 {
            style = Style::new().fg(Color::Gray);
        }
        if selected {
            style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
        }
        spans.push(Span::styled(label, style));
        spans.push(Span::raw(" "));
    }
    if let Some(err) = &app.fetch_error {
        spans.push(Span::styled(
            format!(" {err} "),
            Style::new().fg(Color::Red).bold(),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn status_cell(task: &crate::pueue::Task) -> Span<'static> {
    match task.kind() {
        Kind::Running => Span::styled("▶ run   ", Style::new().fg(Color::Green).bold()),
        Kind::Queued => Span::styled("· queued", Style::new().fg(Color::DarkGray)),
        Kind::Paused => Span::styled("⏸ paused", Style::new().fg(Color::Yellow)),
        Kind::Stashed => Span::styled("⚑ stash ", Style::new().fg(Color::Magenta)),
        Kind::Done => match task.outcome() {
            Some(Outcome::Success) => Span::styled("✔ ok    ", Style::new().fg(Color::Green).dim()),
            Some(Outcome::Failed(code)) => {
                Span::styled(format!("✘ fail:{code}"), Style::new().fg(Color::Red))
            }
            Some(Outcome::Killed) => Span::styled("✘ killed", Style::new().fg(Color::Red).dim()),
            Some(Outcome::Other(s)) => {
                Span::styled(format!("✘ {s}"), Style::new().fg(Color::Red).dim())
            }
            None => Span::raw("done"),
        },
        Kind::Other => Span::raw("?"),
    }
}

fn draw_table(f: &mut Frame, app: &App, area: Rect) {
    let tasks = app.visible_tasks();
    let rows: Vec<Row> = tasks
        .iter()
        .map(|t| {
            Row::new(vec![
                Cell::from(t.id.to_string()),
                Cell::from(status_cell(t)),
                Cell::from(t.elapsed_secs().map(fmt_secs).unwrap_or_default()),
                Cell::from(t.command.clone()),
                Cell::from(Span::styled(
                    t.dir_tail().to_string(),
                    Style::new().fg(Color::Blue),
                )),
                Cell::from(Span::styled(
                    t.start_clock().unwrap_or_default(),
                    Style::new().dim(),
                )),
            ])
        })
        .collect();

    let selected_row = app
        .selected
        .and_then(|id| tasks.iter().position(|t| t.id == id));
    let mut state = TableState::default();
    state.select(selected_row);

    let table = Table::new(
        rows,
        [
            Constraint::Length(4),
            Constraint::Length(8),
            Constraint::Length(7),
            Constraint::Min(24),
            Constraint::Length(26),
            Constraint::Length(8),
        ],
    )
    .header(
        Row::new(vec!["id", "status", "time", "command", "dir", "start"])
            .style(Style::new().fg(Color::Cyan).bold()),
    )
    .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
    .block(
        Block::default()
            .borders(Borders::TOP)
            .title(format!(" tasks ({}) ", tasks.len())),
    );

    f.render_stateful_widget(table, area, &mut state);
}

fn draw_log(f: &mut Frame, app: &App, area: Rect) {
    let title = match app.selected_task() {
        Some(t) => {
            let follow = if app.follow {
                " · follow"
            } else {
                " · scroll (End to follow)"
            };
            format!(" task {} log{follow} ", t.id)
        }
        None => " log ".to_string(),
    };

    let inner_height = area.height.saturating_sub(1) as usize;
    let inner_width = area.width.saturating_sub(1) as usize;
    // Wrap-free tail: keep the last lines that fit, honoring the scroll offset.
    let lines: Vec<&str> = app.log.lines().collect();
    let end = lines.len().saturating_sub(app.log_offset);
    let start = end.saturating_sub(inner_height);
    let text: Vec<Line> = lines[start..end]
        .iter()
        .map(|l| {
            let mut l = l.to_string();
            l.truncate(inner_width.max(8));
            Line::from(l)
        })
        .collect();

    let para = Paragraph::new(text).block(
        Block::default()
            .borders(Borders::TOP)
            .title(title)
            .title_style(Style::new().dim()),
    );
    f.render_widget(para, area);
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let line = match &app.toast {
        Some((msg, is_err, _)) => {
            let style = if *is_err {
                Style::new().fg(Color::Red).bold()
            } else {
                Style::new().fg(Color::Green)
            };
            Line::from(Span::styled(format!(" {msg}"), style))
        }
        None => Line::from(Span::styled(
            " q quit  ? help  j/k select  Tab group  x kill  d rm  r restart  J/K reorder  G grp-pause  +/- slots  a add  c clean",
            Style::new().dim(),
        )),
    };
    f.render_widget(Paragraph::new(line), area);
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

fn draw_dialog(f: &mut Frame, area: Rect, title: &str, body: &str, accent: Color) {
    let rect = centered(area, (body.len() as u16 + 6).clamp(30, area.width), 5);
    f.render_widget(Clear, rect);
    let para = Paragraph::new(body.to_string())
        .wrap(Wrap { trim: false })
        .alignment(Alignment::Center)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::new().fg(accent))
                .title(format!(" {title} ")),
        );
    f.render_widget(para, rect);
}

fn draw_help(f: &mut Frame, area: Rect) {
    let rect = centered(area, 74, 18);
    f.render_widget(Clear, rect);
    let para = Paragraph::new(crate::app::HELP_TEXT).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(Color::Cyan))
            .title(" help (any key to close) "),
    );
    f.render_widget(para, rect);
}
