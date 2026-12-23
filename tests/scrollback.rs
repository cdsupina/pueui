//! Full log scrollback: the rolling tail is a cheap follow-path fetch, and
//! scrolling back through it pulls in the complete log without the reader
//! ever hitting the tail boundary.

use pueui::app::App;
use pueui::pueue::{State, TRUNCATED_MARKER, cap_tail, fetch_log};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

fn fixture() -> State {
    serde_json::from_str(include_str!("fixtures/status.json")).unwrap()
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// Draw and store the returned pane geometry, mirroring the run loop.
fn draw_with_regions(app: &mut App, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    let mut regions = pueui::ui::Regions::default();
    terminal
        .draw(|f| regions = pueui::ui::draw(f, app))
        .unwrap();
    app.regions = regions;
    terminal.backend().to_string()
}

fn lines(n: usize) -> String {
    (0..n).map(|i| format!("line {i}\n")).collect()
}

/// Page up through the tail and the complete log is requested before the
/// wall — the whole point of the feature.
#[test]
fn scrolling_toward_the_top_requests_the_full_log() {
    let mut app = App::with_state(fixture());
    app.log = lines(400);
    assert!(!app.wants_full_log(), "nothing requested while at the tail");

    for _ in 0..35 {
        app.on_key(key(KeyCode::PageUp));
    }
    assert!(
        app.wants_full_log(),
        "approaching the top must pull in history, offset {}",
        app.log_offset
    );
}

/// Holding PgUp at the top must not queue a stream of multi-megabyte fetches.
#[test]
fn the_full_log_request_is_idempotent() {
    let mut app = App::with_state(fixture());
    let id = app.selected.unwrap();
    app.log = lines(400);
    for _ in 0..200 {
        app.on_key(key(KeyCode::PageUp));
    }
    assert!(app.wants_full_log());

    // The answer clears the request, and holding the key does not re-ask
    // now that the complete log is already loaded.
    app.apply_log(id, lines(5000), true);
    assert!(!app.wants_full_log(), "the request was answered");
    assert!(app.log_full);
    for _ in 0..200 {
        app.on_key(key(KeyCode::PageUp));
    }
    assert!(!app.wants_full_log(), "a loaded log is not re-fetched");
}

/// The complete log replaces the tail and scrollback reaches the beginning.
#[test]
fn the_full_log_opens_up_the_whole_history() {
    let mut app = App::with_state(fixture());
    let id = app.selected.unwrap();
    app.apply_log(id, lines(400), false);
    assert!(!app.log_full);

    app.apply_log(id, lines(5000), true);
    assert!(app.log_full);
    for _ in 0..600 {
        app.on_key(key(KeyCode::PageUp));
    }
    assert_eq!(app.log_offset, 4999, "scrollback reaches the first line");
}

/// A routine one-second tail refresh must not collapse the history out from
/// under someone reading it.
#[test]
fn a_tail_refresh_does_not_collapse_loaded_scrollback() {
    let mut app = App::with_state(fixture());
    let id = app.selected.unwrap();
    app.apply_log(id, lines(5000), true);
    app.follow = false;
    app.log_offset = 900;

    app.apply_log(id, lines(400), false);
    assert_eq!(app.log.lines().count(), 5000, "history survives the tail");
    assert_eq!(app.log_offset, 900, "and the reading position holds");
    assert!(app.log_full);
}

/// Back at the tail, cheap refreshes resume — the full log is not pinned
/// in memory forever.
#[test]
fn returning_to_the_tail_resumes_cheap_refreshes() {
    let mut app = App::with_state(fixture());
    let id = app.selected.unwrap();
    app.apply_log(id, lines(5000), true);
    app.follow = false;
    app.log_offset = 900;

    app.on_key(key(KeyCode::End));
    assert!(app.follow);
    assert_eq!(app.log_offset, 0);

    app.apply_log(id, lines(400), false);
    assert_eq!(app.log.lines().count(), 400, "tail accepted again");
    assert!(!app.log_full);
}

/// Selecting another task drops the previous task's scrollback state, or its
/// log would be frozen behind a stale `log_full`.
#[test]
fn switching_task_resets_scrollback_state() {
    let mut app = App::with_state(fixture());
    let first = app.selected.unwrap();
    app.apply_log(first, lines(5000), true);
    app.follow = false;
    app.log_offset = 900;
    assert!(app.log_full);

    app.on_key(key(KeyCode::Char('j')));
    let second = app.selected.unwrap();
    assert_ne!(first, second, "selection actually moved");
    assert!(!app.log_full, "scrollback state is per task");
    assert!(!app.wants_full_log());

    app.apply_log(second, lines(400), false);
    assert_eq!(app.log.lines().count(), 400, "the new task's log lands");
}

/// A log for a task that is no longer selected is ignored outright.
#[test]
fn a_log_for_another_task_is_ignored() {
    let mut app = App::with_state(fixture());
    let id = app.selected.unwrap();
    app.apply_log(id, lines(10), false);
    app.apply_log(id + 999, lines(5000), true);
    assert_eq!(app.log.lines().count(), 10, "stale fetch dropped");
    assert!(!app.log_full);
}

#[test]
fn cap_tail_keeps_the_end_and_marks_the_cut() {
    let log = lines(100);
    let out = cap_tail(&log, usize::MAX, 50);
    assert!(out.starts_with(TRUNCATED_MARKER), "the gap is visible");
    assert!(out.ends_with("line 99\n"), "the newest output is kept");
    assert!(!out.contains("line 0\n"), "the oldest output is dropped");
    assert!(
        !out.lines().nth(1).unwrap().is_empty(),
        "no partial line straddles the cut"
    );
}

/// The line cap is what bounds the fetch at the source; a log that trips it
/// keeps its newest lines and says so.
#[test]
fn cap_tail_enforces_the_line_cap() {
    let log = lines(1000);
    let out = cap_tail(&log, 100, usize::MAX);
    assert!(out.starts_with(TRUNCATED_MARKER));
    assert_eq!(out.lines().count(), 101, "100 kept lines plus the marker");
    assert!(out.ends_with("line 999\n"));
    assert_eq!(out.lines().nth(1).unwrap(), "line 900");
}

/// Both bounds can bite at once; the marker still appears exactly once.
#[test]
fn cap_tail_applies_both_bounds_together() {
    let log = lines(1000);
    let out = cap_tail(&log, 100, 200);
    assert_eq!(out.matches(TRUNCATED_MARKER).count(), 1);
    assert!(out.ends_with("line 999\n"));
    assert!(out.len() <= 200 + TRUNCATED_MARKER.len() + 1);
}

#[test]
fn cap_tail_passes_short_logs_through_untouched() {
    let log = "short\nlog\n";
    assert_eq!(cap_tail(log, usize::MAX, 4096), log);
}

/// Byte-wise truncation panicked on multibyte content once already
/// (hardening.rs crash 2); the cut must land on a char boundary at any size,
/// including a log with no line breaks to cut on.
#[test]
fn cap_tail_survives_multibyte_at_every_boundary() {
    for log in ["日本語のログ\n".repeat(40), "日本語のログ".repeat(40)] {
        for max in 1..=log.len() {
            let out = cap_tail(&log, usize::MAX, max);
            // Whatever survives must be a genuine suffix of the original: a
            // cut landing mid-character would corrupt it (or panic outright).
            let kept = match out.strip_prefix(TRUNCATED_MARKER) {
                Some(rest) => rest.strip_prefix('\n').unwrap_or(rest),
                None => out.as_str(),
            };
            assert!(log.ends_with(kept), "not a clean suffix at max {max}");
            assert!(kept.len() <= max, "kept {} bytes for max {max}", kept.len());
        }
    }
}

/// Live check against a running daemon, opt-in:
/// `PUEUI_LIVE_TASK=<id of a task with >400 log lines> cargo test -- --ignored`
///
/// Pins the flag combination rather than the code path: `pueue log --json`
/// on its own returns only a handful of trailing lines, and `--lines` caps it
/// the same way, so a too-small `--lines` would silently truncate scrollback.
#[test]
#[ignore = "needs a running pueued and PUEUI_LIVE_TASK"]
fn live_full_fetch_reaches_past_the_tail() {
    let Ok(id) = std::env::var("PUEUI_LIVE_TASK") else {
        panic!("set PUEUI_LIVE_TASK to a task id whose log exceeds 400 lines");
    };
    let id: u64 = id.parse().expect("PUEUI_LIVE_TASK must be a task id");
    let (tail, full) = (fetch_log(id, false), fetch_log(id, true));
    let (tail_n, full_n) = (tail.lines().count(), full.lines().count());
    assert!(tail_n > 0, "task {id} has no log to compare");
    assert!(
        full_n > tail_n,
        "full fetch returned {full_n} lines, no more than the {tail_n}-line tail"
    );
    assert!(
        full.ends_with(&tail) || full.contains(tail.lines().next().unwrap()),
        "the full log must contain the tail it supersedes"
    );
}

/// Home reaches the first line of what is loaded and asks for the rest.
#[test]
fn home_reaches_the_first_line_and_requests_history() {
    let mut app = App::with_state(fixture());
    app.log = lines(400);
    app.on_key(key(KeyCode::Home));
    assert_eq!(app.log_offset, 399, "at the first loaded line");
    assert!(!app.follow);
    assert!(app.wants_full_log(), "and the rest is on its way");
}

/// The point of Home: the scrollback window landing grows the log underneath
/// the viewport, and Home means the start of the log, not of the old tail.
/// Without the pin this leaves you 49_600 lines short, which reads as
/// scrolling that never ends.
#[test]
fn home_stays_pinned_when_the_window_lands() {
    let mut app = App::with_state(fixture());
    let id = app.selected.unwrap();
    app.apply_log(id, lines(400), false);
    app.on_key(key(KeyCode::Home));
    assert_eq!(app.log_offset, 399);

    app.apply_log(id, lines(50_000), true);
    assert_eq!(app.log_offset, 49_999, "still at the true first line");
}

/// Any manual scroll releases the pin, so later refreshes do not yank the
/// viewport back to the top.
#[test]
fn scrolling_away_releases_the_top_pin() {
    let mut app = App::with_state(fixture());
    let id = app.selected.unwrap();
    app.apply_log(id, lines(400), false);
    app.on_key(key(KeyCode::Home));
    app.on_key(key(KeyCode::PageDown));
    let parked = app.log_offset;
    assert!(parked < 399, "moved off the top");

    app.apply_log(id, lines(50_000), true);
    assert_eq!(app.log_offset, parked, "viewport stays where it was left");
}

/// End releases the pin too, and goes back to following the tail.
#[test]
fn end_releases_the_top_pin() {
    let mut app = App::with_state(fixture());
    let id = app.selected.unwrap();
    app.apply_log(id, lines(400), false);
    app.on_key(key(KeyCode::Home));
    app.on_key(key(KeyCode::End));
    assert!(app.follow);

    app.apply_log(id, lines(50_000), true);
    assert_eq!(
        app.log_offset, 0,
        "following the tail, not pinned to the top"
    );
}

/// PgUp/PgDn move by a screenful of the log pane, not a flat ten lines —
/// 50k lines of scrollback is not navigable ten lines at a time.
#[test]
fn page_keys_step_by_the_pane_height() {
    let mut app = App::with_state(fixture());
    app.log = lines(5_000);
    app.fullscreen_log = true;
    draw_with_regions(&mut app, 80, 40);
    let page = app.regions.log_text.height as usize - 1;
    assert!(page > 10, "a 40-row pane pages by more than the old step");

    app.on_key(key(KeyCode::PageUp));
    assert_eq!(app.log_offset, page);
    app.on_key(key(KeyCode::PageUp));
    assert_eq!(app.log_offset, page * 2);
    app.on_key(key(KeyCode::PageDown));
    assert_eq!(app.log_offset, page);
}

/// Home fills the pane from the first line down. Clamping the offset to the
/// last line instead left line 0 alone above a blank pane.
#[test]
fn home_fills_the_pane() {
    let mut app = App::with_state(fixture());
    let id = app.selected.unwrap();
    app.fullscreen_log = true;
    app.apply_log(id, lines(400), false);
    draw_with_regions(&mut app, 80, 20);
    app.on_key(key(KeyCode::Home));
    app.apply_log(id, lines(5000), true);
    let screen = draw_with_regions(&mut app, 80, 20);
    let height = app.regions.log_text.height as usize;
    assert!(screen.contains("line 0 "), "{screen}");
    assert_eq!(screen.matches("line ").count(), height, "{screen}");

    // Still full after the pane grows underneath the stored offset.
    let screen = draw_with_regions(&mut app, 80, 40);
    let height = app.regions.log_text.height as usize;
    assert_eq!(screen.matches("line ").count(), height, "{screen}");
}

/// A fetch that lands mid-drag is discarded, so a drag auto-scrolling near
/// the top must not ask for one: each drag event would start another.
#[test]
fn dragging_does_not_request_history() {
    let mut app = App::with_state(fixture());
    let id = app.selected.unwrap();
    app.fullscreen_log = true;
    app.apply_log(id, lines(400), false);
    app.follow = false;
    app.log_offset = 360;
    draw_with_regions(&mut app, 80, 20);
    let r = app.regions.log_text;
    let mouse = |kind, row| MouseEvent {
        kind,
        column: r.x + 2,
        row,
        modifiers: KeyModifiers::NONE,
    };
    app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), r.y + 3));
    for _ in 0..10 {
        app.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 0));
    }
    assert!(!app.wants_full_log(), "no fetch while dragging");

    app.on_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 0));
    app.on_key(key(KeyCode::PageUp));
    assert!(app.wants_full_log(), "scrolling after release asks again");
}
