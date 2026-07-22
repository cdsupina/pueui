//! Application state and event handling.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::pueue::{self, Kind, State};
use crate::ui;

pub const HELP_TEXT: &str = "\
pueui — a pueue manager & viewer TUI

navigation   j/k arrows  select      gg / G     top / bottom of list
             Tab / S-Tab next/prev group filter
             /           filter by command text (Esc clears)
             Enter       fullscreen log          R  refresh now
log pane     f / End     follow tail             PgUp/PgDn  scroll
task         x  kill running/paused task         d  remove finished/queued
             r  restart a finished task (appears as a new task at the top)
             s  stash    u  enqueue stashed      < / >  move queued task
                                                        earlier / later
group        p  pause/start group    +/-  parallel slots (0 = unlimited)
             c  clean finished tasks in group
add          a  add a task to the current group (runs in pueui's cwd)
misc         ?  help     q / Ctrl+C quit         Esc  close/clear (never quits)

header:  name·N running / name⏸N paused, N = parallel slots (∞ = unlimited)
list:    running/paused tasks are pinned in the box on top; below them,
         tasks are newest → oldest (scroll down for older history)
logs come from `pueue log --json`; colors honor NO_COLOR / TERM=dumb.";

const REFRESH_EVERY: Duration = Duration::from_millis(1000);
const TOAST_FOR: Duration = Duration::from_secs(4);
const MAX_INPUT: usize = 500;

pub enum Modal {
    None,
    Help,
    Confirm { prompt: String, args: Vec<String> },
    Add { input: String },
    Filter { input: String },
}

/// One background snapshot: the state fetch result plus, when a task was
/// selected, that task's (id, log tail).
type Snapshot = (Result<State, String>, Option<(u64, String)>);

/// Background refresher: fetches state + the selected task's log off the UI
/// thread, so a slow or hung daemon can never freeze input.
struct Refresher {
    rx: Receiver<Snapshot>,
    want_id: Arc<AtomicI64>,
    poke: Arc<AtomicBool>,
}

fn spawn_refresher() -> Refresher {
    let want_id = Arc::new(AtomicI64::new(-1));
    let poke = Arc::new(AtomicBool::new(true));
    let (tx, rx) = channel();
    let (wid, pk) = (Arc::clone(&want_id), Arc::clone(&poke));
    std::thread::spawn(move || {
        let mut last = Instant::now() - REFRESH_EVERY;
        loop {
            if pk.swap(false, Ordering::Relaxed) || last.elapsed() >= REFRESH_EVERY {
                last = Instant::now();
                let state = pueue::fetch_state().map_err(|e| e.to_string());
                let id = wid.load(Ordering::Relaxed);
                let log = (id >= 0).then(|| (id as u64, pueue::fetch_log(id as u64)));
                if tx.send((state, log)).is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    Refresher { rx, want_id, poke }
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
    pub fullscreen_log: bool,
    pub toast: Option<(String, bool, Instant)>, // (message, is_error, when)
    pub modal: Modal,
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
            fullscreen_log: false,
            toast: None,
            modal: Modal::None,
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
        loop {
            self.drain_updates();
            if let Some((_, _, when)) = &self.toast
                && when.elapsed() > TOAST_FOR
            {
                self.toast = None;
            }
            terminal.draw(|f| ui::draw(f, &self))?;
            if event::poll(Duration::from_millis(150))?
                && let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
                && self.on_key(key)
            {
                return Ok(());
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
        let mut got = false;
        while let Ok((state, log)) = refresher.rx.try_recv() {
            match state {
                Ok(s) => {
                    self.state = Some(s);
                    self.fetch_error = None;
                    self.last_ok = Some(Instant::now());
                }
                Err(e) => self.fetch_error = Some(e),
            }
            if let Some((id, text)) = log
                && Some(id) == self.selected
            {
                self.log = text;
                if self.follow {
                    self.log_offset = 0;
                }
            }
            got = true;
        }
        if got && (self.selected.is_none() || self.selected_task().is_none()) {
            self.select_default();
        }
        self.sync_want();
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
        self.selected = tasks
            .iter()
            .find(|t| t.kind() == Kind::Running)
            .or(tasks.first())
            .map(|t| t.id);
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
        self.sync_want();
        self.poke();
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
                        let is_add = matches!(self.modal, Modal::Add { .. });
                        self.modal = Modal::None;
                        if is_add {
                            if !text.is_empty() {
                                let group = self.target_group();
                                self.do_action(vec![
                                    "add".into(),
                                    "-g".into(),
                                    group,
                                    "--".into(),
                                    text,
                                ]);
                            }
                        } else {
                            self.search = (!text.is_empty()).then_some(text);
                            self.select_default();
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
                if self.fullscreen_log {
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
                self.log_offset = 0;
            }
            KeyCode::PageUp => {
                self.follow = false;
                let max = self.log.lines().count().saturating_sub(1);
                self.log_offset = (self.log_offset + 10).min(max);
            }
            KeyCode::PageDown => {
                self.log_offset = self.log_offset.saturating_sub(10);
                if self.log_offset == 0 {
                    self.follow = true;
                }
            }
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
            KeyCode::Char('a') => {
                self.modal = Modal::Add {
                    input: String::new(),
                }
            }
            _ => {}
        }
        false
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
