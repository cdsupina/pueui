//! Application state and event handling.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::layout::Position;

use crate::limit::{self, Limiter, Limits, Panel};
use crate::pueue::{self, Kind, State};
use crate::ui;

pub const HELP_TEXT: &str = "\
pueui — a pueue manager & viewer TUI

navigation   j/k arrows  select      gg / G     top / bottom of list
             Tab / S-Tab next/prev group filter
             /           filter by command text (Esc clears)
             Enter       fullscreen log          R  refresh now
log pane     f / End     follow tail             PgUp/PgDn  scroll
             Home        jump to the first line of the log
             scrolling back past the live tail loads up to 50k more lines
             of history; a marked line shows where the cut landed
mouse        wheel       scroll log (over it) / walk tasks / cycle groups (header)
             click       select a task · switch group tab · close help
             drag in log select text; release copies it to the clipboard
                         (OSC 52 + wl-copy/xclip; Esc or a click deselects)
task         x  kill running/paused task         d  remove finished/queued
             r  restart a finished task (appears as a new task at the top)
             s  stash    u  enqueue stashed      < / >  move queued task
                                                        earlier / later
group        p  pause/start group    +/-  parallel slots (0 = unlimited)
             c  clean finished tasks in group
queue        l  limit CPU/memory of everything the queue runs, on/off
             L  choose the amounts for that limit
add          a  add a task to the current group (runs in pueui's cwd)
misc         ?  help     q / Ctrl+C quit         Esc  close/clear (never quits)

header:  name·N running / name⏸N paused, N = parallel slots (∞ = unlimited);
         `limit 8 cpu · 16G` = a limit is on (L to change it)
list:    running/paused tasks are pinned in the box on top; below them,
         tasks are newest → oldest (scroll down for older history)
logs come from `pueue log --json`; colors honor NO_COLOR / TERM=dumb.";

const REFRESH_EVERY: Duration = Duration::from_millis(1000);
const TOAST_FOR: Duration = Duration::from_secs(2);
const MAX_INPUT: usize = 500;

/// How close to the top of the loaded tail scrolling may get before the
/// scrollback window is pulled in behind it, so the wall is never hit.
const SCROLLBACK_PREFETCH: usize = 50;

pub enum Modal {
    None,
    Help,
    Confirm { prompt: String, args: Vec<String> },
    Add { input: String },
    Filter { input: String },
    Limit(Panel),
}

/// A mouse text selection over the log, in content coordinates
/// (line index, char index within that line) — stable under scrolling.
pub struct Selection {
    pub anchor: (usize, usize),
    pub head: (usize, usize),
    /// True while the mouse button is still held.
    pub dragging: bool,
}

impl Selection {
    /// (start, end) with start <= end, regardless of drag direction.
    pub fn ordered(&self) -> ((usize, usize), (usize, usize)) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }
}

/// A refresh result: the daemon state, the selected task's log and whether
/// that log is a scrollback fetch rather than the rolling tail, and the
/// active resource limit.
type Snapshot = (
    Result<State, String>,
    Option<(u64, String, bool)>,
    Option<Limits>,
);

/// Background refresher: fetches state + the selected task's log off the UI
/// thread, so a slow or hung daemon can never freeze input.
struct Refresher {
    rx: Receiver<Snapshot>,
    want_id: Arc<AtomicI64>,
    /// Set by the UI to upgrade the next fetch to the scrollback window.
    want_full: Arc<AtomicBool>,
    poke: Arc<AtomicBool>,
}

fn spawn_refresher() -> Refresher {
    let want_id = Arc::new(AtomicI64::new(-1));
    let want_full = Arc::new(AtomicBool::new(false));
    let poke = Arc::new(AtomicBool::new(true));
    let (tx, rx) = channel();
    let (wid, wf, pk) = (
        Arc::clone(&want_id),
        Arc::clone(&want_full),
        Arc::clone(&poke),
    );
    std::thread::spawn(move || {
        let mut last = Instant::now() - REFRESH_EVERY;
        loop {
            if pk.swap(false, Ordering::Relaxed) || last.elapsed() >= REFRESH_EVERY {
                last = Instant::now();
                let state = pueue::fetch_state().map_err(|e| e.to_string());
                let id = wid.load(Ordering::Relaxed);
                // Claim the request only when a log is actually fetched, so
                // it cannot be swallowed by a tick with nothing selected.
                let log = (id >= 0).then(|| {
                    let full = wf.swap(false, Ordering::Relaxed);
                    (id as u64, pueue::fetch_log(id as u64, full), full)
                });
                if tx.send((state, log, limit::status())).is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    Refresher {
        rx,
        want_id,
        want_full,
        poke,
    }
}

pub struct App {
    pub state: Option<State>,
    pub fetch_error: Option<String>,
    /// Filtered group by NAME (survives groups appearing/vanishing); None = All.
    pub filter: Option<String>,
    /// Substring filter over commands (the `/` search).
    pub search: Option<String>,
    pub selected: Option<u64>,
    pub log: String,
    /// Lines scrolled up from the end of the log; 0 + follow = pinned to tail.
    pub log_offset: usize,
    pub follow: bool,
    /// The held log is a scrollback fetch rather than the rolling tail.
    pub log_full: bool,
    /// A complete fetch has been asked for and has not come back yet.
    full_pending: bool,
    /// Home was pressed: hold the first line, including across the moment the
    /// scrollback window lands and the content grows underneath.
    pin_top: bool,
    pub fullscreen_log: bool,
    pub toast: Option<(String, bool, Instant)>, // (message, is_error, when)
    pub modal: Modal,
    /// Mouse text selection over the log, if any.
    pub selection: Option<Selection>,
    /// Pane geometry from the last draw, for routing mouse events.
    pub regions: ui::Regions,
    /// The resource limit in force on the queue, if one is switched on.
    pub limit: Option<Limits>,
    /// Inert until `run`.
    pub limiter: Limiter,
    last_ok: Option<Instant>,
    pending_g: bool,
    refresher: Option<Refresher>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        Self {
            state: None,
            fetch_error: None,
            filter: None,
            search: None,
            selected: None,
            log: String::new(),
            log_offset: 0,
            follow: true,
            log_full: false,
            full_pending: false,
            pin_top: false,
            fullscreen_log: false,
            toast: None,
            modal: Modal::None,
            selection: None,
            regions: ui::Regions::default(),
            limit: None,
            limiter: Limiter::INERT,
            last_ok: None,
            pending_g: false,
            refresher: None,
        }
    }

    /// Construct with a pre-loaded state (used by tests; skips the daemon).
    pub fn with_state(state: State) -> Self {
        let mut app = Self::new();
        app.state = Some(state);
        app.select_default();
        app
    }

    pub fn run(mut self, mut terminal: DefaultTerminal) -> Result<()> {
        self.refresher = Some(spawn_refresher());
        self.limiter = Limiter::LIVE;
        loop {
            self.drain_updates();
            if let Some((_, _, when)) = &self.toast
                && when.elapsed() > TOAST_FOR
            {
                self.toast = None;
            }
            let mut regions = ui::Regions::default();
            terminal.draw(|f| regions = ui::draw(f, &self))?;
            self.regions = regions;
            if event::poll(Duration::from_millis(150))? {
                // Handle everything already queued before redrawing again.
                // One draw per event cannot keep up with a trackpad's event
                // rate over SSH: input backs up, and the log goes on
                // scrolling long after the gesture stopped.
                loop {
                    match event::read()? {
                        Event::Key(key) if key.kind == KeyEventKind::Press => {
                            if self.on_key(key) {
                                return Ok(());
                            }
                        }
                        Event::Mouse(m) => self.on_mouse(m),
                        _ => {}
                    }
                    if !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
            }
        }
    }

    /// Seconds since the last successful refresh, when concerning (>3s).
    pub fn stale_secs(&self) -> Option<u64> {
        let secs = self.last_ok?.elapsed().as_secs();
        (secs > 3).then_some(secs)
    }

    fn drain_updates(&mut self) {
        let Some(refresher) = &self.refresher else {
            return;
        };
        // Drained up front: applying a snapshot needs &mut self, which cannot
        // overlap the borrow of the receiver.
        let snapshots: Vec<Snapshot> = refresher.rx.try_iter().collect();
        let got = !snapshots.is_empty();
        for (state, log, limit) in snapshots {
            self.limit = limit;
            match state {
                Ok(s) => {
                    self.state = Some(s);
                    self.fetch_error = None;
                    self.last_ok = Some(Instant::now());
                }
                Err(e) => self.fetch_error = Some(e),
            }
            if let Some((id, text, full)) = log {
                self.apply_log(id, text, full);
            }
        }
        if got && (self.selected.is_none() || self.selected_task().is_none()) {
            self.select_default();
        }
        self.sync_want();
    }

    /// Take a freshly fetched log for `id` and decide whether it may replace
    /// what is on screen. Separate from the channel plumbing so the rule is
    /// testable without a live refresher thread.
    pub fn apply_log(&mut self, id: u64, text: String, full: bool) {
        if Some(id) != self.selected {
            return;
        }
        // The request is answered either way: if the text is dropped below,
        // the next scroll simply asks again.
        if full {
            self.full_pending = false;
        }
        // Freeze the log while a selection drag is in progress — content
        // shifting mid-gesture would corrupt the copy.
        let dragging = self.selection.as_ref().is_some_and(|s| s.dragging);
        // Once scrolled back into loaded scrollback, ignore the rolling
        // tail: swapping it in would collapse the history out from under the
        // reader. Returning to the tail accepts them again.
        let collapses = self.log_full && !full && self.log_offset > 0;
        if dragging || collapses {
            return;
        }
        // A finished selection survives pure appends (line indices stay put);
        // any other rewrite — a rolling tail, or the swap to the scrollback
        // window — shifts lines under it, so drop it.
        if self.selection.is_some() && !text.starts_with(&self.log) {
            self.selection = None;
        }
        self.log = text;
        self.log_full = full;
        if self.follow {
            self.log_offset = 0;
        } else if self.pin_top {
            // The scrollback window landing grows the log underneath the
            // viewport; Home means the start of the log, not of the tail.
            self.log_offset = self.max_log_offset();
        }
    }

    fn sync_want(&self) {
        if let Some(r) = &self.refresher {
            r.want_id
                .store(self.selected.map_or(-1, |id| id as i64), Ordering::Relaxed);
        }
    }

    fn poke(&self) {
        if let Some(r) = &self.refresher {
            r.poke.store(true, Ordering::Relaxed);
        }
    }

    /// Prefer the running task, else the newest (top of the list).
    fn select_default(&mut self) {
        let tasks = self.visible_tasks();
        let id = tasks
            .iter()
            .find(|t| t.kind() == Kind::Running)
            .or(tasks.first())
            .map(|t| t.id);
        // Re-resolving to the same task must not discard loaded scrollback.
        if id != self.selected {
            self.selected = id;
            self.reset_log_view();
        }
        self.sync_want();
    }

    pub fn group_names(&self) -> Vec<String> {
        self.state
            .as_ref()
            .map(|s| s.groups.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn visible_tasks(&self) -> Vec<&crate::pueue::Task> {
        let Some(state) = &self.state else {
            return Vec::new();
        };
        let needle = self.search.as_ref().map(|s| s.to_lowercase());
        let mut tasks: Vec<_> = state
            .tasks
            .values()
            .filter(|t| self.filter.as_deref().is_none_or(|g| t.group == g))
            .filter(|t| {
                needle
                    .as_ref()
                    .is_none_or(|n| t.command.to_lowercase().contains(n))
            })
            .collect();
        // Running/paused tasks pinned first, then everything newest → oldest:
        // what's happening now is visible without scrolling, and scrolling
        // down walks back through history.
        tasks.sort_by_key(|t| (!t.kind().is_active(), std::cmp::Reverse(t.id)));
        tasks
    }

    fn visible_ids(&self) -> Vec<u64> {
        self.visible_tasks().iter().map(|t| t.id).collect()
    }

    pub fn selected_task(&self) -> Option<&crate::pueue::Task> {
        let id = self.selected?;
        self.visible_tasks().into_iter().find(|t| t.id == id)
    }

    fn select_id(&mut self, id: Option<u64>) {
        self.selected = id;
        self.follow = true;
        self.log.clear();
        self.selection = None;
        self.reset_log_view();
        self.sync_want();
        self.poke();
    }

    /// Forget scrollback state tied to the previously selected task's log.
    fn reset_log_view(&mut self) {
        self.log_full = false;
        self.full_pending = false;
        self.pin_top = false;
    }

    /// Ask the refresher to upgrade the next fetch to the scrollback window.
    /// Idempotent while one is outstanding — holding PgUp at the top must not
    /// queue a stream of 50k-line fetches.
    fn request_full_log(&mut self) {
        if self.log_full || self.full_pending || self.selected.is_none() {
            return;
        }
        self.full_pending = true;
        if let Some(r) = &self.refresher {
            r.want_full.store(true, Ordering::Relaxed);
            r.poke.store(true, Ordering::Relaxed);
        }
    }

    /// True while a scrollback fetch is outstanding; the title says so,
    /// because pulling 50k lines through the daemon is not instant.
    pub fn wants_full_log(&self) -> bool {
        self.full_pending
    }

    fn move_selection(&mut self, delta: i64) {
        let ids = self.visible_ids();
        if ids.is_empty() {
            self.select_id(None);
            return;
        }
        let cur = self
            .selected
            .and_then(|id| ids.iter().position(|&x| x == id))
            .unwrap_or(0);
        let next = (cur as i64 + delta).clamp(0, ids.len() as i64 - 1) as usize;
        self.select_id(Some(ids[next]));
    }

    fn cycle_group(&mut self, delta: i64) {
        let names = self.group_names();
        // Positions: 0 = All, 1..=names.len() = named groups.
        let count = names.len() as i64 + 1;
        let cur = self
            .filter
            .as_ref()
            .and_then(|f| names.iter().position(|n| n == f))
            .map_or(0, |i| i as i64 + 1);
        let next = (cur + delta).rem_euclid(count);
        self.filter = (next > 0).then(|| names[(next - 1) as usize].clone());
        self.select_default();
    }

    fn toast_ok(&mut self, msg: String) {
        self.toast = Some((msg, false, Instant::now()));
    }

    fn toast_err(&mut self, msg: String) {
        self.toast = Some((msg, true, Instant::now()));
    }

    /// Run a pueue action; returns true on success. Refreshes state inline
    /// (the action just proved the daemon responsive) and pokes the worker.
    fn do_action(&mut self, args: Vec<String>) -> bool {
        let ok = match pueue::action(&args) {
            Ok(msg) => {
                self.toast_ok(msg);
                true
            }
            Err(e) => {
                self.toast_err(e.to_string());
                false
            }
        };
        if let Ok(state) = pueue::fetch_state() {
            self.state = Some(state);
            self.last_ok = Some(Instant::now());
        }
        if self.selected_task().is_none() {
            self.select_default();
        }
        self.poke();
        ok
    }

    /// Change the limit and report it. The panel stays open on a failure.
    fn set_limit(&mut self, limits: Option<Limits>) {
        match (self.limiter.set)(limits) {
            Ok(limit) => {
                self.limit = limit;
                self.modal = Modal::None;
                self.toast_ok(match limit {
                    Some(l) => format!("whole queue limited to {}", l.label()),
                    None => "queue limit off".into(),
                });
            }
            Err(e) => self.toast_err(format!("limit: {e:#}")),
        }
        self.poke();
    }

    /// Group targeted by group-level actions: the filtered one, else the
    /// selected task's, else "default".
    fn target_group(&self) -> String {
        self.filter
            .clone()
            .or_else(|| self.selected_task().map(|t| t.group.clone()))
            .unwrap_or_else(|| "default".to_string())
    }

    /// Swap the selected queued task with its queued neighbor (run order).
    fn reorder(&mut self, delta: i64) {
        let Some(task) = self.selected_task() else {
            return;
        };
        if task.kind() != Kind::Queued {
            self.toast_err("only queued tasks can be reordered".into());
            return;
        }
        let (id, group, prio) = (task.id, task.group.clone(), task.priority);
        let mut queued: Vec<_> = self
            .state
            .as_ref()
            .map(|s| {
                s.tasks
                    .values()
                    .filter(|t| t.kind() == Kind::Queued && t.group == group && t.priority == prio)
                    .map(|t| t.id)
                    .collect()
            })
            .unwrap_or_default();
        queued.sort_unstable();
        let Some(pos) = queued.iter().position(|&x| x == id) else {
            return;
        };
        let other = pos as i64 + delta;
        if other < 0 || other as usize >= queued.len() {
            self.toast_err("already at that end of the queue".into());
            return;
        }
        let other = queued[other as usize];
        // `pueue switch` swaps the two tasks' ids; follow the command only
        // if the swap actually happened.
        if self.do_action(vec!["switch".into(), id.to_string(), other.to_string()]) {
            self.select_id(Some(other));
        }
    }

    fn confirm_for(&mut self, verb: &str, args: Vec<String>) {
        let Some(t) = self.selected_task() else {
            return;
        };
        let prompt = format!("{verb} {} · {}? (y/n)", t.id, snip(&t.command, 44));
        self.modal = Modal::Confirm { prompt, args };
    }

    /// Returns true when the app should exit.
    pub fn on_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let pending_g = std::mem::take(&mut self.pending_g);

        // Modal input steals keys first.
        match &mut self.modal {
            Modal::Help => {
                self.modal = Modal::None;
                return false;
            }
            Modal::Confirm { args, .. } => {
                match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                        let args = std::mem::take(args);
                        self.modal = Modal::None;
                        self.do_action(args);
                    }
                    _ => self.modal = Modal::None,
                }
                return false;
            }
            Modal::Limit(panel) => {
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => panel.on_memory = false,
                    KeyCode::Down | KeyCode::Char('j') => panel.on_memory = true,
                    KeyCode::Tab | KeyCode::BackTab => panel.on_memory = !panel.on_memory,
                    KeyCode::Left | KeyCode::Char('h') => panel.step(false),
                    KeyCode::Right | KeyCode::Char('l') => panel.step(true),
                    KeyCode::Home => panel.jump(false),
                    KeyCode::End => panel.jump(true),
                    KeyCode::Char('r') => panel.reset(),
                    KeyCode::Enter => {
                        // Both sliders at "no limit" is the same as off.
                        let l = panel.limits;
                        self.set_limit((l != Limits::default()).then_some(l));
                    }
                    KeyCode::Char('o') => self.set_limit(None),
                    KeyCode::Esc | KeyCode::Char('q') => self.modal = Modal::None,
                    KeyCode::Char('c') if ctrl => self.modal = Modal::None,
                    _ => {}
                }
                return false;
            }
            Modal::Add { input } | Modal::Filter { input } => {
                if ctrl {
                    match key.code {
                        KeyCode::Char('c') => self.modal = Modal::None,
                        KeyCode::Char('u') => input.clear(),
                        _ => {}
                    }
                    return false;
                }
                match key.code {
                    KeyCode::Esc => self.modal = Modal::None,
                    KeyCode::Backspace => {
                        input.pop();
                    }
                    KeyCode::Enter => {
                        let text = input.trim().to_string();
                        match std::mem::replace(&mut self.modal, Modal::None) {
                            Modal::Add { .. } if text.is_empty() => {}
                            Modal::Add { .. } => {
                                let group = self.target_group();
                                self.do_action(vec![
                                    "add".into(),
                                    "-g".into(),
                                    group,
                                    "--".into(),
                                    text,
                                ]);
                            }
                            _ => {
                                self.search = (!text.is_empty()).then_some(text);
                                self.select_default();
                            }
                        }
                    }
                    KeyCode::Char(c) if input.len() < MAX_INPUT => input.push(c),
                    _ => {}
                }
                return false;
            }
            Modal::None => {}
        }

        if ctrl {
            // Ctrl+C quits; every other Ctrl-chord is deliberately inert.
            return matches!(key.code, KeyCode::Char('c'));
        }

        match key.code {
            KeyCode::Char('q') => return true,
            KeyCode::Esc => {
                // Esc never quits: close/back/clear, in that order.
                if self.selection.is_some() {
                    self.selection = None;
                } else if self.fullscreen_log {
                    self.fullscreen_log = false;
                } else if self.search.is_some() {
                    self.search = None;
                    self.select_default();
                } else {
                    self.toast = None;
                }
            }
            KeyCode::Char('?') => self.modal = Modal::Help,
            KeyCode::Char('j') | KeyCode::Down => self.move_selection(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_selection(-1),
            KeyCode::Char('g') => {
                if pending_g {
                    let first = self.visible_ids().first().copied();
                    self.select_id(first);
                } else {
                    self.pending_g = true;
                }
            }
            KeyCode::Char('G') => {
                let last = self.visible_ids().last().copied();
                self.select_id(last);
            }
            KeyCode::Tab => self.cycle_group(1),
            KeyCode::BackTab => self.cycle_group(-1),
            KeyCode::Char('/') => {
                self.modal = Modal::Filter {
                    input: self.search.clone().unwrap_or_default(),
                }
            }
            KeyCode::Char('R') => self.poke(),
            KeyCode::Enter => self.fullscreen_log = !self.fullscreen_log,
            KeyCode::Char('f') | KeyCode::End => {
                self.follow = true;
                self.pin_top = false;
                self.log_offset = 0;
            }
            KeyCode::Home => self.scroll_log_to_top(),
            KeyCode::PageUp => self.scroll_log(self.log_page()),
            KeyCode::PageDown => self.scroll_log(-self.log_page()),
            KeyCode::Char('x') => {
                if let Some(t) = self.selected_task() {
                    match t.kind() {
                        Kind::Running | Kind::Paused => {
                            let args = vec!["kill".into(), t.id.to_string()];
                            self.confirm_for("kill", args);
                        }
                        Kind::Queued => {
                            self.toast_err("queued task: d removes it, s stashes it".into())
                        }
                        _ => self.toast_err("task is not running".into()),
                    }
                }
            }
            KeyCode::Char('d') => {
                if let Some(t) = self.selected_task() {
                    match t.kind() {
                        Kind::Running | Kind::Paused => self.toast_err("kill it first (x)".into()),
                        _ => {
                            let args = vec!["remove".into(), t.id.to_string()];
                            self.confirm_for("remove", args);
                        }
                    }
                }
            }
            KeyCode::Char('r') => {
                if let Some(t) = self.selected_task() {
                    if t.kind() == Kind::Done {
                        self.do_action(vec![
                            "restart".into(),
                            "--not-in-place".into(),
                            t.id.to_string(),
                        ]);
                    } else {
                        self.toast_err("only finished tasks can be restarted".into());
                    }
                }
            }
            KeyCode::Char('s') => {
                if let Some(t) = self.selected_task() {
                    self.do_action(vec!["stash".into(), t.id.to_string()]);
                }
            }
            KeyCode::Char('u') => {
                if let Some(t) = self.selected_task() {
                    self.do_action(vec!["enqueue".into(), t.id.to_string()]);
                }
            }
            KeyCode::Char('>') => self.reorder(1),
            KeyCode::Char('<') => self.reorder(-1),
            KeyCode::Char('p') => {
                let group = self.target_group();
                let paused = self
                    .state
                    .as_ref()
                    .and_then(|s| s.groups.get(&group))
                    .map(|g| g.status == "Paused")
                    .unwrap_or(false);
                let verb = if paused { "start" } else { "pause" };
                self.do_action(vec![verb.into(), "-g".into(), group]);
            }
            KeyCode::Char('+') | KeyCode::Char('=') => self.adjust_parallel(1),
            KeyCode::Char('-') => self.adjust_parallel(-1),
            KeyCode::Char('c') => {
                let group = self.target_group();
                self.modal = Modal::Confirm {
                    prompt: format!("clean finished tasks in group '{group}'? (y/n)"),
                    args: vec!["clean".into(), "-g".into(), group],
                };
            }
            KeyCode::Char('l') if self.limit.is_some() => self.set_limit(None),
            KeyCode::Char(c @ ('l' | 'L')) => match (self.limiter.open)() {
                Ok(panel) if c == 'L' => self.modal = Modal::Limit(panel),
                // The amounts the panel would open with: the last ones used.
                Ok(panel) => self.set_limit(Some(panel.limits)),
                Err(e) => self.toast_err(format!("limit: {e:#}")),
            },
            KeyCode::Char('a') => {
                self.modal = Modal::Add {
                    input: String::new(),
                }
            }
            _ => {}
        }
        false
    }

    /// One screenful of the log pane, for PgUp/PgDn. Falls back to a fixed
    /// step before the first draw has reported any geometry.
    fn log_page(&self) -> i64 {
        let h = self.regions.log_text.height as i64;
        if h > 1 { h - 1 } else { 10 }
    }

    /// Largest useful scroll offset: the first line at the top of a full
    /// pane, rather than alone at the top of a blank one.
    fn max_log_offset(&self) -> usize {
        let height = self.regions.log_text.height.max(1) as usize;
        self.log.lines().count().saturating_sub(height)
    }

    /// Which of `len` log lines a pane of `height` rows shows. Shared by
    /// drawing and mouse mapping so they cannot disagree; keeps the pane full
    /// when it grew (resize, fullscreen) after the offset was set.
    pub fn log_window(&self, len: usize, height: usize) -> std::ops::Range<usize> {
        let end = len.saturating_sub(self.log_offset).max(height.min(len));
        end.saturating_sub(height)..end
    }

    /// Jump to the first line of the log. With only the tail loaded that is
    /// the top of 400 lines, so pull the scrollback window in behind it and
    /// stay pinned to the start once it lands.
    fn scroll_log_to_top(&mut self) {
        self.follow = false;
        self.pin_top = true;
        self.request_full_log();
        self.log_offset = self.max_log_offset();
    }

    /// Positive delta scrolls up (away from the tail, disabling follow);
    /// negative scrolls back down, re-engaging follow at the bottom.
    fn scroll_log(&mut self, delta: i64) {
        self.pin_top = false;
        let max = self.max_log_offset();
        // The pane may have grown since the offset was set.
        self.log_offset = self.log_offset.min(max);
        if delta > 0 {
            self.follow = false;
            self.log_offset = (self.log_offset + delta as usize).min(max);
            // Approaching the top of the rolling tail: pull the scrollback
            // window in behind it, so history is not walled off there. Not
            // mid-drag: apply_log discards the result then, so every further
            // drag event would ask for the whole window again.
            let dragging = self.selection.as_ref().is_some_and(|s| s.dragging);
            if !dragging && self.log_offset + SCROLLBACK_PREFETCH >= max {
                self.request_full_log();
            }
        } else {
            self.log_offset = self
                .log_offset
                .saturating_sub(delta.unsigned_abs() as usize);
            if self.log_offset == 0 {
                self.follow = true;
            }
        }
    }

    pub fn on_mouse(&mut self, ev: MouseEvent) {
        let pos = Position::new(ev.column, ev.row);
        // Modals: a click closes help (any key does); everything else stays
        // keyboard-only so a stray click can't confirm a kill or edit input.
        match &self.modal {
            Modal::Help => {
                if matches!(ev.kind, MouseEventKind::Down(_)) {
                    self.modal = Modal::None;
                }
                return;
            }
            Modal::Confirm { .. } | Modal::Add { .. } | Modal::Filter { .. } | Modal::Limit(_) => {
                return;
            }
            Modal::None => {}
        }
        let (log, header) = (self.regions.log, self.regions.header);
        match ev.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = matches!(ev.kind, MouseEventKind::ScrollUp);
                if self.fullscreen_log || log.contains(pos) {
                    self.scroll_log(if up { 3 } else { -3 });
                } else if header.contains(pos) {
                    self.cycle_group(if up { -1 } else { 1 });
                } else {
                    // Anywhere else (tables, footer): walk the task list,
                    // matching what terminals fake via arrow keys.
                    self.move_selection(if up { -1 } else { 1 });
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if self.regions.log_text.contains(pos) {
                    // Anchor a log text selection (a plain click, with no
                    // drag before release, just clears the old one).
                    self.selection = self.log_content_pos(pos).map(|p| Selection {
                        anchor: p,
                        head: p,
                        dragging: true,
                    });
                } else if self.fullscreen_log {
                    // Only the log is on screen; its title row is inert.
                } else if header.contains(pos) {
                    let tab = self
                        .regions
                        .tabs
                        .iter()
                        .find(|(x0, x1, _)| (*x0..*x1).contains(&ev.column))
                        .map(|(_, _, group)| group.clone());
                    if let Some(group) = tab {
                        self.filter = group;
                        self.select_default();
                    }
                } else if let Some(id) = self.task_at(pos) {
                    self.select_id(Some(id));
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => self.drag_selection(pos),
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(sel) = &mut self.selection
                    && sel.dragging
                {
                    sel.dragging = false;
                    if sel.anchor == sel.head {
                        self.selection = None;
                    } else {
                        self.copy_selection();
                    }
                }
            }
            _ => {}
        }
    }

    /// Extend the active selection to the dragged-to position, auto-scrolling
    /// when the drag leaves the pane vertically. The selection lives in
    /// content coordinates, so scrolling extends it naturally.
    fn drag_selection(&mut self, pos: Position) {
        if !self.selection.as_ref().is_some_and(|s| s.dragging) {
            return;
        }
        let r = self.regions.log_text;
        let above_tail = self.log.lines().count().saturating_sub(self.log_offset);
        if pos.y < r.y && above_tail > r.height as usize {
            self.scroll_log(1);
        } else if pos.y >= r.y.saturating_add(r.height) {
            self.scroll_log(-1);
        }
        if let Some(p) = self.log_content_pos(pos)
            && let Some(sel) = &mut self.selection
        {
            sel.head = p;
        }
    }

    /// Map a screen position (clamped into the log text area) to content
    /// coordinates. Char index == the line's char count means "end of line".
    fn log_content_pos(&self, pos: Position) -> Option<(usize, usize)> {
        let r = self.regions.log_text;
        if r.width == 0 || r.height == 0 {
            return None;
        }
        let lines: Vec<&str> = self.log.lines().collect();
        if lines.is_empty() {
            return None;
        }
        let start = self.log_window(lines.len(), r.height as usize).start;
        let row = pos.y.clamp(r.y, r.y + r.height - 1) - r.y;
        let line = (start + row as usize).min(lines.len() - 1);
        let col = pos.x.clamp(r.x, r.x + r.width - 1) - r.x;
        Some((line, char_at_col(lines[line], col as usize)))
    }

    /// The selected log text: endpoints inclusive, like terminal selection.
    pub fn selection_text(&self) -> Option<String> {
        let ((l0, c0), (l1, c1)) = self.selection.as_ref()?.ordered();
        let lines: Vec<&str> = self.log.lines().collect();
        let last = lines.len().checked_sub(1)?;
        let (l0, l1) = (l0.min(last), l1.min(last));
        if l0 == l1 {
            let line = lines[l0];
            return Some(line[byte_at(line, c0)..byte_at(line, c1 + 1)].to_string());
        }
        let mut out = lines[l0][byte_at(lines[l0], c0)..].to_string();
        for line in &lines[l0 + 1..l1] {
            out.push('\n');
            out.push_str(line);
        }
        out.push('\n');
        out.push_str(&lines[l1][..byte_at(lines[l1], c1 + 1)]);
        Some(out)
    }

    fn copy_selection(&mut self) {
        let Some(text) = self.selection_text() else {
            return;
        };
        let lines = text.lines().count();
        let msg = if lines <= 1 {
            format!("copied {} chars", text.chars().count())
        } else {
            format!("copied {lines} lines")
        };
        // Only a real session (tests build App without a refresher) owns the
        // terminal and should touch the system clipboard.
        if self.refresher.is_some() {
            osc52_copy(&text);
            spawn_clipboard_tool(text);
        }
        self.toast_ok(msg);
    }

    /// Map a screen position to the task row rendered there, honoring each
    /// table's scroll offset. Geometry comes from the last draw, and state
    /// only refreshes between draws, so the mapping can't go stale.
    fn task_at(&self, pos: Position) -> Option<u64> {
        let tasks = self.visible_tasks();
        let pinned = tasks.iter().take_while(|t| t.kind().is_active()).count();
        let (active, rest) = tasks.split_at(pinned);
        let hit = |(rect, offset): (ratatui::layout::Rect, usize), list: &[&crate::pueue::Task]| {
            rect.contains(pos)
                .then(|| offset + (pos.y - rect.y) as usize)
                .and_then(|i| list.get(i))
                .map(|t| t.id)
        };
        hit(self.regions.active_rows, active).or_else(|| hit(self.regions.rest_rows, rest))
    }

    fn adjust_parallel(&mut self, delta: i64) {
        let group = self.target_group();
        let Some(current) = self
            .state
            .as_ref()
            .and_then(|s| s.groups.get(&group))
            .map(|g| g.parallel_tasks)
        else {
            return;
        };
        // 0 is valid: pueue treats it as "unlimited parallel tasks".
        let next = (current as i64 + delta).max(0);
        self.do_action(vec![
            "parallel".into(),
            next.to_string(),
            "-g".into(),
            group,
        ]);
    }
}

/// OSC 52: ask the terminal itself to set the clipboard — dependency-free
/// and it works over SSH. Called from the UI thread only, between frames, so
/// the escape sequence can't interleave with ratatui's output. Terminals
/// without support ignore it.
fn osc52_copy(text: &str) {
    const MAX: usize = 1_000_000; // huge payloads can wedge some terminals
    if text.len() > MAX {
        return;
    }
    use base64::Engine as _;
    use std::io::Write as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let mut out = std::io::stdout();
    let _ = write!(out, "\x1b]52;c;{b64}\x07");
    let _ = out.flush();
}

/// Also hand the text to wl-copy/xclip/xsel when one is present — unlike
/// OSC 52 these don't depend on terminal support (and have no size cap).
/// Runs on a thread; the tools fork to serve the selection, so it's quick.
fn spawn_clipboard_tool(text: String) {
    std::thread::spawn(move || {
        use std::io::Write as _;
        use std::process::{Command, Stdio};
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let x11 = std::env::var_os("DISPLAY").is_some();
        let tools: [(bool, &str, &[&str]); 3] = [
            (wayland, "wl-copy", &[]),
            (x11, "xclip", &["-selection", "clipboard", "-in"]),
            (x11, "xsel", &["--clipboard", "--input"]),
        ];
        for (available, cmd, args) in tools {
            if !available {
                continue;
            }
            let Ok(mut child) = Command::new(cmd)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                continue;
            };
            let fed = child
                .stdin
                .take()
                .is_some_and(|mut sin| sin.write_all(text.as_bytes()).is_ok());
            if fed && child.wait().is_ok_and(|s| s.success()) {
                return;
            }
        }
    });
}

/// Byte offset of the `char_idx`-th char (the string's length if past end),
/// for safe slicing at selection boundaries.
pub fn byte_at(s: &str, char_idx: usize) -> usize {
    s.char_indices().nth(char_idx).map_or(s.len(), |(b, _)| b)
}

/// Char index whose display cells cover screen column `col`; the line's char
/// count if `col` is past the end of the text.
fn char_at_col(line: &str, col: usize) -> usize {
    let mut acc = 0;
    for (i, ch) in line.chars().enumerate() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if w > 0 && acc + w > col {
            return i;
        }
        acc += w;
    }
    line.chars().count()
}

/// Char-boundary-safe prefix with ellipsis.
pub fn snip(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}
