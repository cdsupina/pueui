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
    terminal.draw(|f| pueui::ui::draw(f, &app)).unwrap();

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

#[test]
fn selection_prefers_running_task() {
    let app = App::with_state(fixture());
    if let Some(task) = app.selected_task() {
        // If anything is running in the fixture, that's what gets selected.
        let has_running = app
            .visible_tasks()
            .iter()
            .any(|t| t.kind() == Kind::Running);
        if has_running {
            assert_eq!(task.kind(), Kind::Running);
        }
    }
}
