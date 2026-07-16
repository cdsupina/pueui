//! Application state and event handling.

use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};

use crate::pueue::{self, Kind, State};
use crate::ui;

pub const HELP_TEXT: &str = "\
pueui — a pueue manager & viewer TUI

navigation      j/k or arrows  select task        Tab/g  cycle group filter
                Enter          fullscreen log     R      refresh now
log pane        f              toggle follow      PgUp/PgDn  scroll   End  jump to end
task actions    x  kill        d  remove          r  restart (done tasks)
                s  stash       u  enqueue stashed
                J/K            move queued task down/up in run order
group actions   G  pause/start group    +/-  adjust parallel slots    c  clean done
add             a              add a task to the current group (runs in pueui's cwd)
misc            ?  help        q/Esc  quit (Esc closes dialogs first)

pueui talks to the daemon via the `pueue` CLI; logs are read from
$PUEUE_DATA_DIR or ~/.local/share/pueue/task_logs/.";

const REFRESH_EVERY: Duration = Duration::from_millis(1000);
const TOAST_FOR: Duration = Duration::from_secs(4);
const LOG_TAIL_BYTES: u64 = 64 * 1024;

pub enum Modal {
    None,
    Help,
    Confirm {
        prompt: String,
        args: Vec<String>,
        follow_up: Option<Vec<String>>,
    },
    Add {
        input: String,
    },
}

pub struct App {
    pub state: Option<State>,
    pub fetch_error: Option<String>,
    /// Index into `group_names()`; 0 = "All".
    pub filter: usize,
    pub selected: Option<u64>,
    pub log: String,
    /// Lines scrolled up from the end of the log; 0 + follow = pinned to tail.
    pub log_offset: usize,
    pub follow: bool,
    pub fullscreen_log: bool,
    pub toast: Option<(String, bool, Instant)>, // (message, is_error, when)
    pub modal: Modal,
    last_refresh: Option<Instant>,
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
            filter: 0,
            selected: None,
            log: String::new(),
            log_offset: 0,
            follow: true,
            fullscreen_log: false,
            toast: None,
            modal: Modal::None,
            last_refresh: None,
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
        loop {
            if self
                .last_refresh
                .is_none_or(|t| t.elapsed() >= REFRESH_EVERY)
            {
                self.refresh();
            }
            if let Some((_, _, when)) = &self.toast
                && when.elapsed() > TOAST_FOR
            {
                self.toast = None;
            }
            terminal.draw(|f| ui::draw(f, &self))?;
            if event::poll(Duration::from_millis(200))?
                && let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
                && self.on_key(key)
            {
                return Ok(());
            }
        }
    }

    fn refresh(&mut self) {
        self.last_refresh = Some(Instant::now());
        match pueue::fetch_state() {
            Ok(state) => {
                self.state = Some(state);
                self.fetch_error = None;
            }
            Err(e) => self.fetch_error = Some(e.to_string()),
        }
        if self.selected.is_none() || !self.visible_ids().contains(&self.selected.unwrap_or(0)) {
            self.select_default();
        }
        self.reload_log();
    }

    fn reload_log(&mut self) {
        self.log = match self.selected {
            Some(id) => pueue::log_tail(id, LOG_TAIL_BYTES),
            None => String::new(),
        };
        if self.follow {
            self.log_offset = 0;
        }
    }

    /// Prefer the running task, else the newest.
    fn select_default(&mut self) {
        let tasks = self.visible_tasks();
        self.selected = tasks
            .iter()
            .find(|t| t.kind() == Kind::Running)
            .or(tasks.last())
            .map(|t| t.id);
    }

    pub fn group_names(&self) -> Vec<String> {
        let mut names = vec!["All".to_string()];
        if let Some(state) = &self.state {
            names.extend(state.groups.keys().cloned());
        }
        names
    }

    /// The concrete group the filter points at, if not "All".
    pub fn filter_group(&self) -> Option<String> {
        (self.filter > 0)
            .then(|| self.group_names().get(self.filter).cloned())
            .flatten()
    }

    pub fn visible_tasks(&self) -> Vec<&crate::pueue::Task> {
        let Some(state) = &self.state else {
            return Vec::new();
        };
        let group = self.filter_group();
        let mut tasks: Vec<_> = state
            .tasks
            .values()
            .filter(|t| group.as_deref().is_none_or(|g| t.group == g))
            .collect();
        tasks.sort_by_key(|t| t.id);
        tasks
    }

    fn visible_ids(&self) -> Vec<u64> {
        self.visible_tasks().iter().map(|t| t.id).collect()
    }

    pub fn selected_task(&self) -> Option<&crate::pueue::Task> {
        let id = self.selected?;
        self.visible_tasks().into_iter().find(|t| t.id == id)
    }

    fn move_selection(&mut self, delta: i64) {
        let ids = self.visible_ids();
        if ids.is_empty() {
            self.selected = None;
            return;
        }
        let cur = self
            .selected
            .and_then(|id| ids.iter().position(|&x| x == id))
            .unwrap_or(ids.len().saturating_sub(1));
        let next = (cur as i64 + delta).clamp(0, ids.len() as i64 - 1) as usize;
        self.selected = Some(ids[next]);
        self.follow = true;
        self.reload_log();
    }

    fn toast_ok(&mut self, msg: String) {
        self.toast = Some((msg, false, Instant::now()));
    }

    fn toast_err(&mut self, msg: String) {
        self.toast = Some((msg, true, Instant::now()));
    }

    fn do_action(&mut self, args: Vec<String>) {
        match pueue::action(&args) {
            Ok(msg) => self.toast_ok(msg),
            Err(e) => self.toast_err(e.to_string()),
        }
        self.refresh();
    }

    /// Group targeted by group-level actions: the filtered one, else the
    /// selected task's, else "default".
    fn target_group(&self) -> String {
        self.filter_group()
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
        // `pueue switch` swaps the two tasks' ids, so follow the command.
        self.selected = Some(other);
        self.do_action(vec!["switch".into(), id.to_string(), other.to_string()]);
    }

    /// Returns true when the app should exit.
    fn on_key(&mut self, key: KeyEvent) -> bool {
        // Modal input steals keys first.
        match &mut self.modal {
            Modal::Help => {
                self.modal = Modal::None;
                return false;
            }
            Modal::Confirm {
                args, follow_up, ..
            } => {
                match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                        let args = std::mem::take(args);
                        let follow_up = follow_up.take();
                        self.modal = Modal::None;
                        self.do_action(args);
                        if let Some(extra) = follow_up {
                            self.do_action(extra);
                        }
                    }
                    _ => self.modal = Modal::None,
                }
                return false;
            }
            Modal::Add { input } => {
                match key.code {
                    KeyCode::Esc => self.modal = Modal::None,
                    KeyCode::Enter => {
                        let cmd = input.trim().to_string();
                        let group = self.target_group();
                        self.modal = Modal::None;
                        if !cmd.is_empty() {
                            self.do_action(vec![
                                "add".into(),
                                "-g".into(),
                                group,
                                "--".into(),
                                cmd,
                            ]);
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                    }
                    KeyCode::Char(c) => input.push(c),
                    _ => {}
                }
                return false;
            }
            Modal::None => {}
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                if self.fullscreen_log {
                    self.fullscreen_log = false;
                    return false;
                }
                return true;
            }
            KeyCode::Char('?') => self.modal = Modal::Help,
            KeyCode::Char('j') | KeyCode::Down => self.move_selection(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_selection(-1),
            KeyCode::Tab | KeyCode::Char('g') => {
                self.filter = (self.filter + 1) % self.group_names().len().max(1);
                self.select_default();
                self.reload_log();
            }
            KeyCode::Char('R') => self.refresh(),
            KeyCode::Enter => self.fullscreen_log = !self.fullscreen_log,
            KeyCode::Char('f') | KeyCode::End => {
                self.follow = true;
                self.log_offset = 0;
            }
            KeyCode::PageUp => {
                self.follow = false;
                self.log_offset += 10;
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
                        Kind::Running | Kind::Paused | Kind::Queued => {
                            self.modal = Modal::Confirm {
                                prompt: format!("kill task {}? (y/n)", t.id),
                                args: vec!["kill".into(), t.id.to_string()],
                                follow_up: None,
                            };
                        }
                        _ => self.toast_err("task is not running or queued".into()),
                    }
                }
            }
            KeyCode::Char('d') => {
                if let Some(t) = self.selected_task() {
                    match t.kind() {
                        Kind::Running | Kind::Paused => self.toast_err("kill it first (x)".into()),
                        _ => {
                            self.modal = Modal::Confirm {
                                prompt: format!("remove task {} from the list? (y/n)", t.id),
                                args: vec!["remove".into(), t.id.to_string()],
                                follow_up: None,
                            };
                        }
                    }
                }
            }
            KeyCode::Char('r') => {
                if let Some(t) = self.selected_task() {
                    if t.kind() == Kind::Done {
                        self.do_action(vec!["restart".into(), t.id.to_string()]);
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
            KeyCode::Char('J') => self.reorder(1),
            KeyCode::Char('K') => self.reorder(-1),
            KeyCode::Char('G') => {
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
                    follow_up: None,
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
        let next = (current as i64 + delta).max(1);
        self.do_action(vec![
            "parallel".into(),
            next.to_string(),
            "-g".into(),
            group,
        ]);
    }
}
