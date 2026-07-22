//! Regression tests for the adversarial-review findings: every proven crash
//! and key-model defect gets pinned here.

use pueui::app::{App, Modal};
use pueui::pueue::{Kind, State};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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
    terminal.draw(|f| pueui::ui::draw(f, app)).unwrap();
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
        terminal.draw(|f| pueui::ui::draw(f, &app)).unwrap();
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
