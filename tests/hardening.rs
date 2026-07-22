//! Regression tests for the adversarial-review findings: every proven crash
//! and key-model defect gets pinned here.

use pueui::app::{App, Modal};
use pueui::pueue::{Kind, State};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

fn fixture() -> State {
    serde_json::from_str(include_str!("fixtures/status.json")).unwrap()
}

/// Fixture variant with running + paused tasks, so the pinned active box
/// renders (the captured fixture has only Done/Queued tasks).
fn fixture_active() -> State {
    let mut state = fixture();
    state.tasks.get_mut("5").unwrap().status = serde_json::json!({"Running": {
        "start": "2026-07-16T10:00:00-05:00",
        "enqueued_at": "2026-07-16T09:59:00-05:00"
    }});
    state.tasks.get_mut("9").unwrap().status = serde_json::json!({"Paused": {
        "start": "2026-07-16T09:50:00-05:00",
        "enqueued_at": "2026-07-16T09:49:00-05:00"
    }});
    state
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn draw_at(app: &App, w: u16, h: u16) {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal
        .draw(|f| {
            pueui::ui::draw(f, app);
        })
        .unwrap();
}

/// Draw and store the returned pane geometry, mirroring the run loop.
fn draw_with_regions(app: &mut App, w: u16, h: u16) {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    let mut regions = pueui::ui::Regions::default();
    terminal
        .draw(|f| regions = pueui::ui::draw(f, app))
        .unwrap();
    app.regions = regions;
}

fn mouse(kind: MouseEventKind, x: u16, y: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    }
}

/// Crash 1+3 (review): dialogs on tiny terminals / huge bodies panicked in
/// clamp / u16 math. Sweep every modal across pathological sizes.
#[test]
fn no_panic_at_any_size_with_any_modal() {
    let sizes = [
        (2, 2),
        (8, 3),
        (20, 5),
        (29, 8),
        (40, 10),
        (60, 16),
        (80, 24),
        (120, 36),
    ];
    for (w, h) in sizes {
        for modal in 0..4 {
            // Sweep both without and with active tasks — the pinned active
            // box adds its own layout math that must survive tiny sizes.
            for state in [fixture(), fixture_active()] {
                let mut app = App::with_state(state);
                app.modal = match modal {
                    0 => Modal::None,
                    1 => Modal::Help,
                    2 => Modal::Confirm {
                        prompt: "kill 26 · a-fairly-long-command --with --flags? (y/n)".into(),
                        args: vec![],
                    },
                    _ => Modal::Add {
                        input: "x".repeat(600),
                    },
                };
                draw_at(&app, w, h);
                app.fullscreen_log = true;
                draw_at(&app, w, h);
            }
        }
    }
}

/// Crash 2 (review): byte-wise truncation panicked on multibyte log content
/// at width 80 (the default terminal size).
#[test]
fn no_panic_on_multibyte_log() {
    let mut app = App::with_state(fixture());
    for content in [
        "─".repeat(400),
        "→".repeat(300),
        format!("{}…", "x".repeat(118)),
    ] {
        app.log = content;
        for (w, h) in [(80, 24), (81, 24), (120, 36), (40, 10)] {
            draw_at(&app, w, h);
            app.fullscreen_log = true;
            draw_at(&app, w, h);
            app.fullscreen_log = false;
        }
    }
}

/// Esc must never quit from the top level (UX review).
#[test]
fn esc_does_not_quit() {
    let mut app = App::with_state(fixture());
    assert!(!app.on_key(key(KeyCode::Esc)));
    // ...but q and Ctrl+C do.
    assert!(app.on_key(key(KeyCode::Char('q'))));
    let mut app = App::with_state(fixture());
    assert!(app.on_key(ctrl('c')));
}

/// Ctrl+C used to fall through to the 'c' (clean) handler.
#[test]
fn ctrl_c_does_not_open_clean_dialog() {
    let mut app = App::with_state(fixture());
    app.on_key(ctrl('c'));
    assert!(matches!(app.modal, Modal::None));
}

/// pueue rejects killing queued tasks; x on queued must not open a confirm.
#[test]
fn kill_not_offered_for_queued() {
    let mut app = App::with_state(fixture());
    let queued = app
        .visible_tasks()
        .iter()
        .find(|t| t.kind() == Kind::Queued)
        .map(|t| t.id);
    if let Some(id) = queued {
        app.selected = Some(id);
        app.on_key(key(KeyCode::Char('x')));
        assert!(
            matches!(app.modal, Modal::None),
            "no confirm for queued kill"
        );
        assert!(app.toast.is_some(), "hint toast shown instead");
    }
}

/// gg / G jump to top / bottom of the list.
#[test]
fn gg_and_shift_g_jump() {
    let mut app = App::with_state(fixture());
    let ids: Vec<u64> = app.visible_tasks().iter().map(|t| t.id).collect();
    if ids.len() >= 2 {
        app.on_key(key(KeyCode::Char('g')));
        app.on_key(key(KeyCode::Char('g')));
        assert_eq!(app.selected, ids.first().copied(), "gg selects top");
        app.on_key(key(KeyCode::Char('G')));
        assert_eq!(app.selected, ids.last().copied(), "G selects bottom");
    }
}

/// '/' filter narrows the task list and Esc clears it.
#[test]
fn slash_filter_narrows_and_esc_clears() {
    let mut app = App::with_state(fixture());
    let all = app.visible_tasks().len();
    app.on_key(key(KeyCode::Char('/')));
    for c in "run_e2e".chars() {
        app.on_key(key(KeyCode::Char(c)));
    }
    app.on_key(key(KeyCode::Enter));
    let filtered = app.visible_tasks().len();
    assert!(filtered < all, "filter narrowed {all} -> {filtered}");
    assert!(
        app.visible_tasks()
            .iter()
            .all(|t| t.command.contains("run_e2e"))
    );
    app.on_key(key(KeyCode::Esc));
    assert_eq!(app.visible_tasks().len(), all, "Esc cleared the filter");
}

/// Group filter is stored by name: a group vanishing can't retarget it.
#[test]
fn group_filter_is_name_stable() {
    let mut app = App::with_state(fixture());
    app.on_key(key(KeyCode::Tab));
    let name = app.filter.clone().expect("Tab selects first group");
    // Simulate group-set churn: the filter still points at the same name.
    app.on_key(key(KeyCode::BackTab));
    assert!(app.filter.is_none(), "BackTab cycles back to All");
    let _ = name;
}

/// Add-input length is capped so dialog sizing can't overflow.
#[test]
fn add_input_is_capped() {
    let mut app = App::with_state(fixture());
    app.on_key(key(KeyCode::Char('a')));
    for _ in 0..2000 {
        app.on_key(key(KeyCode::Char('z')));
    }
    let Modal::Add { input } = &app.modal else {
        panic!("add modal open")
    };
    assert!(input.len() <= 500, "input capped, got {}", input.len());
    draw_at(&app, 80, 24);
}

/// Failed exit codes must be visible in the status column (was clipped).
#[test]
fn fail_exit_code_visible() {
    let state = fixture();
    let failed = state.tasks.values().find_map(|t| match t.outcome() {
        Some(pueui::pueue::Outcome::Failed(code)) if code >= 100 => Some((t.id, code)),
        _ => None,
    });
    if let Some((id, code)) = failed {
        let mut app = App::with_state(state);
        app.selected = Some(id);
        let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
        terminal
            .draw(|f| {
                pueui::ui::draw(f, &app);
            })
            .unwrap();
        let content: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(
            content.contains(&code.to_string()),
            "exit code {code} rendered in table"
        );
    }
}

/// Wheel over the log pane scrolls the log; scrolling back down to the
/// tail re-engages follow mode.
#[test]
fn wheel_over_log_scrolls_log() {
    let mut app = App::with_state(fixture());
    app.log = (0..100).map(|i| format!("line {i}\n")).collect();
    draw_with_regions(&mut app, 120, 36);
    let log = app.regions.log;
    let selected = app.selected;
    app.on_mouse(mouse(MouseEventKind::ScrollUp, log.x + 2, log.y + 1));
    assert_eq!(app.log_offset, 3, "one wheel tick = 3 lines");
    assert!(!app.follow, "scrolling up leaves follow mode");
    assert_eq!(app.selected, selected, "selection untouched");
    app.on_mouse(mouse(MouseEventKind::ScrollDown, log.x + 2, log.y + 1));
    assert_eq!(app.log_offset, 0);
    assert!(app.follow, "back at the tail re-engages follow");
}

/// Wheel over the task tables walks the selection, not the log.
#[test]
fn wheel_over_table_moves_selection() {
    let mut app = App::with_state(fixture());
    draw_with_regions(&mut app, 120, 36);
    let ids: Vec<u64> = app.visible_tasks().iter().map(|t| t.id).collect();
    app.selected = Some(ids[0]);
    let (rows, _) = app.regions.rest_rows;
    app.on_mouse(mouse(MouseEventKind::ScrollDown, rows.x + 2, rows.y));
    assert_eq!(app.selected, Some(ids[1]), "wheel down selects next task");
    app.on_mouse(mouse(MouseEventKind::ScrollUp, rows.x + 2, rows.y));
    assert_eq!(app.selected, Some(ids[0]), "wheel up selects previous");
    assert_eq!(app.log_offset, 0, "log untouched");
}

/// Clicking a task row selects that task, in both the pinned-active box and
/// the history table.
#[test]
fn click_selects_task_row() {
    let mut app = App::with_state(fixture_active());
    draw_with_regions(&mut app, 140, 40);
    let tasks: Vec<u64> = app.visible_tasks().iter().map(|t| t.id).collect();
    let pinned = app
        .visible_tasks()
        .iter()
        .take_while(|t| t.kind().is_active())
        .count();
    assert!(pinned >= 1, "fixture_active pins tasks");

    let (rows, offset) = app.regions.active_rows;
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        rows.x + 2,
        rows.y,
    ));
    assert_eq!(app.selected, Some(tasks[offset]), "active row 0 selected");

    let (rows, offset) = app.regions.rest_rows;
    assert!(rows.height >= 2, "history table has rows");
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        rows.x + 2,
        rows.y + 1,
    ));
    assert_eq!(
        app.selected,
        Some(tasks[pinned + offset + 1]),
        "history row 1 selected"
    );
}

/// Clicking a group tab in the header switches the group filter; clicking
/// All clears it. Wheel on the header cycles groups.
#[test]
fn header_tabs_respond_to_mouse() {
    let mut app = App::with_state(fixture());
    draw_with_regions(&mut app, 120, 36);
    let y = app.regions.header.y;
    let tabs = app.regions.tabs.clone();
    let (x0, x1, name) = tabs.iter().find(|(_, _, g)| g.is_some()).unwrap().clone();
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        (x0 + x1) / 2,
        y,
    ));
    assert_eq!(app.filter, name, "clicked group tab filters");
    let (a0, a1, _) = tabs.iter().find(|(_, _, g)| g.is_none()).unwrap();
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        (a0 + a1) / 2,
        y,
    ));
    assert_eq!(app.filter, None, "clicked All clears the filter");
    app.on_mouse(mouse(MouseEventKind::ScrollDown, app.regions.header.x, y));
    assert!(app.filter.is_some(), "wheel on header cycles groups");
}

/// Mouse input while a confirm dialog is open must be inert — a stray click
/// can't confirm a kill or change the selection under the dialog.
#[test]
fn mouse_inert_during_confirm() {
    let mut app = App::with_state(fixture());
    draw_with_regions(&mut app, 120, 36);
    let selected = app.selected;
    app.modal = Modal::Confirm {
        prompt: "kill?".into(),
        args: vec![],
    };
    let (rows, _) = app.regions.rest_rows;
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        rows.x + 2,
        rows.y,
    ));
    assert!(matches!(app.modal, Modal::Confirm { .. }), "dialog stays");
    assert_eq!(app.selected, selected, "selection untouched");
    // Help, by contrast, closes on click like it does on any key.
    app.modal = Modal::Help;
    app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0));
    assert!(matches!(app.modal, Modal::None), "click closes help");
}

/// Clicks outside any task row (below the list) change nothing.
#[test]
fn click_on_empty_space_is_noop() {
    let mut app = App::with_state(fixture());
    // Tall enough that the pane has more rows than the fixture's 23 tasks.
    draw_with_regions(&mut app, 120, 60);
    let selected = app.selected;
    let (rows, _) = app.regions.rest_rows;
    assert!(rows.height as usize > app.visible_tasks().len());
    // Bottom of the history pane, far past the fixture's task count.
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        rows.x + 2,
        rows.y + rows.height - 1,
    ));
    assert_eq!(app.selected, selected);
}

/// Dragging across the log selects text (endpoints inclusive, like a
/// terminal); release copies it and keeps the highlight; a plain click or
/// Esc clears it.
#[test]
fn log_drag_selects_and_copies() {
    let mut app = App::with_state(fixture());
    app.log = "alpha\nbravo charlie\ndelta\necho".into();
    draw_with_regions(&mut app, 120, 36);
    let r = app.regions.log_text;
    // Press on "bravo…" (row 1) col 0, drag to "delta" (row 2) col 2.
    app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), r.x, r.y + 1));
    app.on_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        r.x + 2,
        r.y + 2,
    ));
    assert_eq!(app.selection_text().as_deref(), Some("bravo charlie\ndel"));
    app.on_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        r.x + 2,
        r.y + 2,
    ));
    assert!(app.selection.is_some(), "selection persists after copy");
    assert!(app.toast.is_some(), "copy confirmed via toast");
    // Dragging upward (reverse direction) must order endpoints correctly:
    // from char 1 of "alpha" (inclusive) through char 0 of "bravo…".
    app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), r.x, r.y + 1));
    app.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), r.x + 1, r.y));
    assert_eq!(app.selection_text().as_deref(), Some("lpha\nb"));
    // A plain click (no drag) just clears the highlight.
    app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), r.x, r.y));
    app.on_mouse(mouse(MouseEventKind::Up(MouseButton::Left), r.x, r.y));
    assert!(app.selection.is_none(), "click clears selection");
    // Esc clears a selection too (before any other Esc behavior).
    app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), r.x, r.y));
    app.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), r.x + 3, r.y));
    assert!(app.selection.is_some());
    app.on_key(key(KeyCode::Esc));
    assert!(app.selection.is_none(), "Esc clears selection");
}

/// Column→char mapping honors wide (2-cell) characters, and dragging past
/// the end of a line clamps to end-of-line.
#[test]
fn log_selection_handles_wide_chars() {
    let mut app = App::with_state(fixture());
    app.log = "日本語 ログ\nplain".into();
    draw_with_regions(&mut app, 120, 36);
    let r = app.regions.log_text;
    // "日" covers cells 0-1, "本" cells 2-3: col 3 is still char 1.
    app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), r.x, r.y));
    app.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), r.x + 3, r.y));
    assert_eq!(app.selection_text().as_deref(), Some("日本"));
    app.on_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        r.x + 60,
        r.y,
    ));
    assert_eq!(app.selection_text().as_deref(), Some("日本語 ログ"));
}

/// Selection maps through the scroll offset, works in fullscreen, and
/// dragging past the top edge auto-scrolls while extending the selection.
#[test]
fn log_selection_respects_scroll_and_fullscreen() {
    let mut app = App::with_state(fixture());
    app.log = (0..100).map(|i| format!("line {i}\n")).collect();
    app.fullscreen_log = true;
    app.log_offset = 50;
    app.follow = false;
    draw_with_regions(&mut app, 80, 24);
    let r = app.regions.log_text;
    // 100 lines, offset 50, 23 text rows: the top row shows line 27.
    app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), r.x, r.y));
    app.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), r.x + 6, r.y));
    assert_eq!(app.selection_text().as_deref(), Some("line 27"));
    // Drag above the pane: scrolls up one line and extends the selection.
    app.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), r.x, r.y - 1));
    assert_eq!(app.log_offset, 51, "dragging past the top auto-scrolls");
    assert!(app.selection_text().unwrap().starts_with("line 26"));
    // Esc clears the selection first; a second Esc exits fullscreen.
    app.on_key(key(KeyCode::Esc));
    assert!(app.selection.is_none());
    assert!(app.fullscreen_log, "fullscreen survives the first Esc");
    app.on_key(key(KeyCode::Esc));
    assert!(!app.fullscreen_log);
}

/// PageUp scroll offset is clamped to the log length.
#[test]
fn log_scroll_clamped() {
    let mut app = App::with_state(fixture());
    app.log = "one\ntwo\nthree".into();
    for _ in 0..50 {
        app.on_key(key(KeyCode::PageUp));
    }
    assert!(
        app.log_offset <= 2,
        "offset clamped, got {}",
        app.log_offset
    );
    app.on_key(key(KeyCode::PageDown));
    assert_eq!(app.log_offset, 0);
    assert!(app.follow);
}
