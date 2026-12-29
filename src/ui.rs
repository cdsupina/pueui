//! Rendering. Pure function of the App state — testable with TestBackend.

use std::sync::OnceLock;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap};

use crate::app::{App, Modal, snip};
use crate::limit::Panel;
use crate::pueue::{Kind, Outcome, fmt_secs};

/// Screen geometry captured while drawing, so mouse events can be routed to
/// whatever is under the cursor. Zero-sized rects (the default) match nothing.
#[derive(Default)]
pub struct Regions {
    pub header: Rect,
    /// Group-tab hit boxes on the header row: x range → group (None = All).
    pub tabs: Vec<(u16, u16, Option<String>)>,
    /// Data-row areas of the pinned-active and history tables, each with the
    /// table's scroll offset after render (offset + y-in-rect = list index).
    pub active_rows: (Rect, usize),
    pub rest_rows: (Rect, usize),
    pub log: Rect,
    /// The log pane's text rows only (below its title row) — the area where
    /// mouse text selection is meaningful.
    pub log_text: Rect,
}

/// The text rows of a log pane: everything below the Borders::TOP title row.
fn log_text_of(area: Rect) -> Rect {
    Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    )
}

/// Honor NO_COLOR (no-color.org) and TERM=dumb: emit no colors/attributes.
fn plain() -> bool {
    static PLAIN: OnceLock<bool> = OnceLock::new();
    *PLAIN.get_or_init(|| {
        std::env::var_os("NO_COLOR").is_some() || std::env::var("TERM").is_ok_and(|t| t == "dumb")
    })
}

fn fg(color: Color) -> Style {
    if plain() {
        Style::new()
    } else {
        Style::new().fg(color)
    }
}

fn dim() -> Style {
    if plain() {
        Style::new()
    } else {
        Style::new().add_modifier(Modifier::DIM)
    }
}

fn bold(style: Style) -> Style {
    if plain() {
        style
    } else {
        style.add_modifier(Modifier::BOLD)
    }
}

pub fn draw(f: &mut Frame, app: &App) -> Regions {
    let mut regions = Regions::default();
    let area = f.area();
    if area.width < 40 || area.height < 7 {
        let msg = Paragraph::new(format!(
            "pueui: terminal too small ({}x{}, need 40x7) — q quits",
            area.width, area.height
        ))
        .wrap(Wrap { trim: false });
        f.render_widget(msg, area);
        return regions;
    }

    if app.fullscreen_log {
        draw_log(f, app, area);
        regions.log = area;
        regions.log_text = log_text_of(area);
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
        draw_header(f, app, chunks[0], &mut regions);
        draw_table(f, app, chunks[1], &mut regions);
        draw_log(f, app, chunks[2]);
        regions.log = chunks[2];
        regions.log_text = log_text_of(chunks[2]);
        draw_footer(f, app, chunks[3]);
    }

    match &app.modal {
        Modal::None => {}
        Modal::Help => draw_help(f, area),
        Modal::Confirm { prompt, .. } => {
            draw_dialog(f, area, "confirm", prompt, Color::Red, Alignment::Center)
        }
        Modal::Add { input } => {
            let title = format!("add to '{}' · runs in {}", dialog_group(app), cwd_tail());
            draw_dialog(
                f,
                area,
                &title,
                &format!("$ {input}▏"),
                Color::Cyan,
                Alignment::Left,
            )
        }
        Modal::Filter { input } => draw_dialog(
            f,
            area,
            "filter commands (Enter apply · Esc cancel)",
            &format!("/{input}▏"),
            Color::Cyan,
            Alignment::Left,
        ),
        Modal::Limit(panel) => draw_limit(f, app, panel, area),
    }
    regions
}

fn dialog_group(app: &App) -> String {
    app.filter
        .clone()
        .or_else(|| app.selected_task().map(|t| t.group.clone()))
        .unwrap_or_else(|| "default".to_string())
}

fn cwd_tail() -> String {
    std::env::current_dir()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "?".into())
}

fn draw_header(f: &mut Frame, app: &App, area: Rect, regions: &mut Regions) {
    regions.header = area;
    let mut spans = vec![Span::styled(" pueui ", bold(fg(Color::Cyan)))];
    let mut x = area.x + spans[0].width() as u16;
    let names = app.group_names();
    let all_selected = app.filter.is_none();
    let mut style = fg(Color::Gray);
    if all_selected {
        style = bold(style.add_modifier(Modifier::REVERSED));
    }
    spans.push(Span::styled(" All ", style));
    spans.push(Span::raw(" "));
    regions.tabs.push((x, x + 5, None));
    x += 6; // " All " + separator
    for name in &names {
        let selected = app.filter.as_deref() == Some(name);
        let (paused, parallel) = app
            .state
            .as_ref()
            .and_then(|s| s.groups.get(name))
            .map(|g| (g.status == "Paused", g.parallel_tasks))
            .unwrap_or((false, 0));
        let slots = if parallel == 0 {
            "∞".to_string()
        } else {
            parallel.to_string()
        };
        let label = if paused {
            format!(" {name}⏸{slots} ")
        } else {
            format!(" {name}·{slots} ")
        };
        let mut style = if paused {
            fg(Color::Yellow)
        } else {
            fg(Color::Green)
        };
        if selected {
            style = bold(style.add_modifier(Modifier::REVERSED));
        }
        let span = Span::styled(label, style);
        let w = span.width() as u16;
        regions.tabs.push((x, x + w, Some(name.clone())));
        x += w + 1;
        spans.push(span);
        spans.push(Span::raw(" "));
    }
    if let Some(limit) = &app.limit {
        spans.push(Span::styled(
            format!(" limit {} ", limit.label()),
            bold(fg(Color::Yellow)),
        ));
    }
    if let Some(secs) = app.stale_secs() {
        spans.push(Span::styled(
            format!(" data {secs}s stale "),
            bold(fg(Color::Red)),
        ));
    }
    if let Some(err) = &app.fetch_error {
        spans.push(Span::styled(
            format!(" {} ", snip(err, 60)),
            bold(fg(Color::Red)),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn status_cell(task: &crate::pueue::Task) -> Span<'static> {
    match task.kind() {
        Kind::Running => Span::styled("▶ run", bold(fg(Color::Green))),
        Kind::Queued => Span::styled("· queued", fg(Color::DarkGray)),
        Kind::Paused => Span::styled("⏸ paused", fg(Color::Yellow)),
        Kind::Stashed => Span::styled("⚑ stash", fg(Color::Magenta)),
        Kind::Locked => Span::styled("~ locked", fg(Color::Yellow)),
        Kind::Done => match task.outcome() {
            Some(Outcome::Success) => Span::styled(
                "✔ ok",
                fg(Color::Green).add_modifier(if plain() {
                    Modifier::empty()
                } else {
                    Modifier::DIM
                }),
            ),
            Some(Outcome::Failed(code)) => Span::styled(format!("✘ {code}"), fg(Color::Red)),
            Some(Outcome::Killed) => Span::styled("✘ killed", fg(Color::Red)),
            Some(Outcome::Other(s)) => Span::styled(format!("✘ {}", snip(&s, 8)), fg(Color::Red)),
            None => Span::raw("done"),
        },
        Kind::Other => Span::raw("?"),
    }
}

fn task_row(t: &crate::pueue::Task, show_group: bool) -> Row<'static> {
    // Queued/stashed rows show WAIT time, dimmed and parenthesized to
    // distinguish it from run time.
    let time = match t.kind() {
        Kind::Queued | Kind::Stashed => Cell::from(Span::styled(
            t.elapsed_secs()
                .map(|s| format!("({})", fmt_secs(s)))
                .unwrap_or_default(),
            dim(),
        )),
        _ => Cell::from(t.elapsed_secs().map(fmt_secs).unwrap_or_default()),
    };
    let mut cells = vec![
        Cell::from(t.id.to_string()),
        Cell::from(status_cell(t)),
        time,
        Cell::from(t.command.clone()),
    ];
    if show_group {
        cells.push(Cell::from(Span::styled(t.group.clone(), fg(Color::Cyan))));
    }
    cells.push(Cell::from(Span::styled(
        t.dir_tail().to_string(),
        fg(Color::Blue),
    )));
    cells.push(Cell::from(Span::styled(
        t.start_clock().unwrap_or_default(),
        dim(),
    )));
    Row::new(cells)
}

fn draw_table(f: &mut Frame, app: &App, area: Rect, regions: &mut Regions) {
    let tasks = app.visible_tasks();
    let show_group = app.filter.is_none();
    // visible_tasks pins running/paused tasks first; render those in an
    // emphasized bordered box so what's running is visible without scrolling.
    let pinned = tasks.iter().take_while(|t| t.kind().is_active()).count();
    let (active, rest) = tasks.split_at(pinned);

    let mut header = vec!["id", "status", "time", "command"];
    let mut widths = vec![
        Constraint::Length(4),
        Constraint::Length(10),
        Constraint::Length(8),
        Constraint::Min(28),
    ];
    if show_group {
        header.push("group");
        widths.push(Constraint::Length(9));
    }
    header.extend(["dir", "start"]);
    widths.extend([Constraint::Length(18), Constraint::Length(8)]);

    let select_in = |list: &[&crate::pueue::Task]| {
        app.selected
            .and_then(|id| list.iter().position(|t| t.id == id))
    };

    let mut rest_area = area;
    if !active.is_empty() {
        // Cap the box at half the pane so history stays usable; the table
        // scrolls to the selection if there are more active tasks than fit.
        let h = (active.len() as u16)
            .saturating_add(2)
            .min((area.height / 2).max(3));
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(h), Constraint::Min(0)])
            .split(area);
        rest_area = chunks[1];

        let any_running = active.iter().any(|t| t.kind() == Kind::Running);
        let (accent, icon) = if any_running {
            (Color::Green, "▶")
        } else {
            (Color::Yellow, "⏸")
        };
        let table = Table::new(
            active.iter().map(|t| task_row(t, show_group)),
            widths.clone(),
        )
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(bold(fg(accent)))
                .title(format!(" {icon} active ({}) ", active.len())),
        );
        let mut state = TableState::default();
        state.select(select_in(active));
        f.render_stateful_widget(table, chunks[0], &mut state);
        // Rows sit inside Borders::ALL: inset by 1 on every side.
        regions.active_rows = (
            Rect::new(
                chunks[0].x + 1,
                chunks[0].y + 1,
                chunks[0].width.saturating_sub(2),
                chunks[0].height.saturating_sub(2),
            ),
            state.offset(),
        );
    }

    let title = match &app.search {
        Some(s) => format!(
            " tasks ({}) · newest first · filter: /{} (Esc clears) ",
            rest.len(),
            snip(s, 24)
        ),
        None => format!(" tasks ({}) · newest first ", rest.len()),
    };

    let table = Table::new(rest.iter().map(|t| task_row(t, show_group)), widths)
        .header(Row::new(header).style(bold(fg(Color::Cyan))))
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
        .block(Block::default().borders(Borders::TOP).title(title));
    let mut state = TableState::default();
    state.select(select_in(rest));
    f.render_stateful_widget(table, rest_area, &mut state);
    // Rows start below the top border (1) and the header row (1).
    regions.rest_rows = (
        Rect::new(
            rest_area.x,
            rest_area.y + 2,
            rest_area.width,
            rest_area.height.saturating_sub(2),
        ),
        state.offset(),
    );
}

fn draw_log(f: &mut Frame, app: &App, area: Rect) {
    let title = match app.selected_task() {
        Some(t) => {
            let follow = if app.follow {
                "follow"
            } else if app.wants_full_log() {
                // The scrollback fetch is not instant; say so rather than
                // leaving the reader wondering if the top is really the top.
                "scroll · loading history…"
            } else {
                "scroll (End to follow)"
            };
            let exit = if app.fullscreen_log {
                " · Enter/Esc back"
            } else {
                ""
            };
            format!(" task {} log · {follow}{exit} ", t.id)
        }
        None => " log ".to_string(),
    };

    let inner_height = area.height.saturating_sub(1) as usize;
    // Tail the last lines that fit, honoring the scroll offset. Lines go to
    // the Paragraph untruncated — ratatui clips by display width, which is
    // unicode-safe (manual byte truncation panics on multibyte content).
    let lines: Vec<&str> = app.log.lines().collect();
    let window = app.log_window(lines.len(), inner_height);
    let start = window.start;
    let sel = app.selection.as_ref().map(|s| s.ordered());
    let text: Vec<Line> = lines[window]
        .iter()
        .enumerate()
        .map(|(row, l)| {
            let li = start + row;
            match sel {
                Some(((l0, c0), (l1, c1))) if l0 <= li && li <= l1 => {
                    let from = if li == l0 { c0 } else { 0 };
                    let to = (li == l1).then_some(c1 + 1);
                    highlight_line(l, from, to)
                }
                _ => Line::from(l.to_string()),
            }
        })
        .collect();

    let para = Paragraph::new(text).block(
        Block::default()
            .borders(Borders::TOP)
            .title(title)
            .title_style(dim()),
    );
    f.render_widget(para, area);
}

/// Split a log line into plain/REVERSED/plain spans for the selection
/// covering chars [from, to) — `to = None` selects through end of line.
/// REVERSED is used even in plain mode, like the table row highlight: it's
/// interactive state, invisible without some attribute.
fn highlight_line(line: &str, from: usize, to: Option<usize>) -> Line<'static> {
    let a = crate::app::byte_at(line, from);
    let b = to.map_or(line.len(), |t| crate::app::byte_at(line, t));
    let reversed = Style::new().add_modifier(Modifier::REVERSED);
    if line.is_empty() {
        // A fully-selected empty line still needs a visible marker.
        return Line::from(Span::styled(" ", reversed));
    }
    let mut spans = Vec::new();
    if a > 0 {
        spans.push(Span::raw(line[..a].to_string()));
    }
    spans.push(Span::styled(line[a..b].to_string(), reversed));
    if b < line.len() {
        spans.push(Span::raw(line[b..].to_string()));
    }
    Line::from(spans)
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let line = match &app.toast {
        Some((msg, is_err, _)) => {
            let style = if *is_err {
                bold(fg(Color::Red))
            } else {
                fg(Color::Green)
            };
            Line::from(Span::styled(
                format!(" {}", snip(msg, area.width as usize)),
                style,
            ))
        }
        None => Line::from(Span::styled(
            " q quit  ? help  / filter  Tab group  x kill  d rm  r restart  </> reorder  p pause grp  l/L limit  a add",
            dim(),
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

fn draw_dialog(
    f: &mut Frame,
    area: Rect,
    title: &str,
    body: &str,
    accent: Color,
    align: Alignment,
) {
    // Width: content-sized, in [30, area.width] with saturating math — a
    // huge body or a tiny terminal must never panic the sizing.
    // The title counts too: it carries the instructions.
    let want = body
        .chars()
        .count()
        .max(title.chars().count())
        .saturating_add(6)
        .min(u16::MAX as usize) as u16;
    let w = want.clamp(30.min(area.width), area.width);
    // Height grows with wrapped content, within what fits.
    let inner_w = w.saturating_sub(2).max(1) as usize;
    let rows = body.chars().count().div_ceil(inner_w) as u16;
    let h = rows.saturating_add(2).clamp(3, area.height.min(8));
    let rect = centered(area, w, h);
    f.render_widget(Clear, rect);
    let para = Paragraph::new(body.to_string())
        .wrap(Wrap { trim: false })
        .alignment(align)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(fg(accent))
                .title(format!(" {} ", snip(title, inner_w.saturating_sub(2)))),
        );
    f.render_widget(para, rect);
}

/// The limit panel: a slider per resource, full width meaning no limit.
fn draw_limit(f: &mut Frame, app: &App, panel: &Panel, area: Rect) {
    const BAR: u64 = 24;
    let slider = |name: &str, selected: bool, value: Option<f64>, total: u64, text: String| {
        let filled = value.map_or(BAR, |v| {
            let cells = (v / total.max(1) as f64 * BAR as f64).round() as u64;
            cells.clamp(1, BAR)
        }) as usize;
        let style = if selected {
            bold(fg(Color::Cyan))
        } else {
            Style::new()
        };
        Line::from(vec![
            Span::styled(
                format!(" {} {name:<7} ", if selected { "▸" } else { " " }),
                style,
            ),
            Span::styled("█".repeat(filled), style),
            Span::styled("░".repeat(BAR as usize - filled), dim()),
            Span::styled(format!("  {text}"), style),
        ])
    };
    let cpu = panel.limits.cpu_percent.map(|p| p as f64 / 100.0);
    let mem = panel
        .limits
        .mem_bytes
        .map(|b| b as f64 / (1u64 << 30) as f64);
    let amount = |v: f64| format!("{}", (v * 10.0).round() / 10.0);
    let cpu_text = match cpu {
        Some(v) => format!("{} of {} threads", amount(v), panel.threads),
        None => "no limit".into(),
    };
    let mem_text = match mem {
        Some(v) => format!("{}G of {}G", amount(v), panel.gigs),
        None => "no limit".into(),
    };
    let (now, keys) = match &app.limit {
        Some(l) => (
            format!(" now: limited to {}", l.label()),
            " Enter apply  o turn off  Esc cancel",
        ),
        None => (" now: off, full speed".into(), " Enter turn on  Esc cancel"),
    };
    let text = vec![
        Line::from(now),
        Line::default(),
        slider("CPU", !panel.on_memory, cpu, panel.threads, cpu_text),
        slider("Memory", panel.on_memory, mem, panel.gigs, mem_text),
        Line::default(),
        Line::styled(" ↑↓ choose  ←→ change  r reset", dim()),
        Line::styled(keys, dim()),
    ];
    let rect = centered(area, 60, text.len() as u16 + 2);
    f.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(fg(Color::Cyan))
        .title(" limit the queue ");
    f.render_widget(Paragraph::new(text).block(block), rect);
}

fn draw_help(f: &mut Frame, area: Rect) {
    // Sized to the text, plus borders: a fixed height silently cut off the end.
    let height = crate::app::HELP_TEXT.lines().count() as u16 + 2;
    let rect = centered(area, 84, height);
    f.render_widget(Clear, rect);
    let para = Paragraph::new(crate::app::HELP_TEXT)
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(fg(Color::Cyan))
                .title(" help (any key to close) "),
        );
    f.render_widget(para, rect);
}
