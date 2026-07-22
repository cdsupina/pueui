//! Integration tests: parse a real captured `pueue status --json` fixture
//! (envs stripped) and render the app into ratatui's TestBackend.

use pueui::app::App;
use pueui::pueue::{Kind, State};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn fixture() -> State {
    let json = include_str!("fixtures/status.json");
    serde_json::from_str(json).expect("fixture should parse")
}

/// The captured fixture has only Done/Queued tasks; promote one to Running
/// to exercise the pinned active section.
fn fixture_with_running(id: &str) -> State {
    let mut state = fixture();
    let task = state.tasks.get_mut(id).expect("task in fixture");
    task.status = serde_json::json!({"Running": {
        "start": "2026-07-16T10:00:00-05:00",
        "enqueued_at": "2026-07-16T09:59:00-05:00"
    }});
    state
}

#[test]
fn parses_real_status_json() {
    let state = fixture();
    assert!(state.groups.contains_key("cargo"), "cargo group present");
    assert!(!state.tasks.is_empty(), "tasks present");

    // Every task must classify into a known state with sensible accessors.
    for task in state.tasks.values() {
        assert_ne!(
            task.kind(),
            Kind::Other,
            "unknown status shape for task {}",
            task.id
        );
        if task.kind() == Kind::Done {
            assert!(
                task.outcome().is_some(),
                "done task {} has a result",
                task.id
            );
            assert!(
                task.elapsed_secs().is_some(),
                "done task {} has timing",
                task.id
            );
        }
        assert!(!task.dir_tail().is_empty());
    }
}

#[test]
fn renders_task_table() {
    let app = App::with_state(fixture());
    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| {
            pueui::ui::draw(f, &app);
        })
        .unwrap();

    let content = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert!(content.contains("pueui"), "header rendered");
    assert!(content.contains("cargo"), "group tab rendered");
    assert!(content.contains("command"), "table header rendered");
    // At least one real task command from the fixture shows up.
    assert!(content.contains("cargo"), "task rows rendered");
}

/// Running/paused tasks are pinned first; everything below is newest → oldest.
#[test]
fn active_pinned_on_top_then_newest_first() {
    let app = App::with_state(fixture_with_running("5"));
    let tasks = app.visible_tasks();
    let pinned = tasks.iter().take_while(|t| t.kind().is_active()).count();
    assert!(pinned >= 1, "running task pinned at the top");
    assert!(tasks[..pinned].iter().all(|t| t.kind().is_active()));
    assert!(tasks[pinned..].iter().all(|t| !t.kind().is_active()));
    for pair in tasks[pinned..].windows(2) {
        assert!(
            pair[0].id > pair[1].id,
            "history is newest first: {} before {}",
            pair[0].id,
            pair[1].id
        );
    }
}

/// The active section renders as its own emphasized box above the history.
#[test]
fn renders_active_box() {
    let app = App::with_state(fixture_with_running("5"));
    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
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
    assert!(content.contains("active (1)"), "active box title rendered");
    assert!(content.contains("newest first"), "history title rendered");
}

#[test]
fn selection_prefers_running_task() {
    let app = App::with_state(fixture_with_running("5"));
    let task = app.selected_task().expect("something selected");
    assert_eq!(task.kind(), Kind::Running);

    // Without anything running, the newest task (top of the list) is selected.
    let app = App::with_state(fixture());
    let newest = app.visible_tasks().first().map(|t| t.id);
    assert_eq!(app.selected_task().map(|t| t.id), newest);
}
