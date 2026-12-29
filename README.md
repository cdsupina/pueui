# pueui

A terminal manager & viewer for [pueue](https://github.com/Nukesor/pueue), built with [Ratatui](https://ratatui.rs).

Pueue is deliberately CLI-first and ships no TUI; pueui fills that gap: a live-refreshing
dashboard of every group and task, a log viewer that follows running output, and the common
management actions on single keys.

```
 pueui  All  cargo·1  default·1
┌ ▶ active (1) ──────────────────────────────────────────────────────────┐
│ 20  ▶ run     3m12s   cargo test -p thetawave-mobs cargo  peppy-… 00:24 │
└─────────────────────────────────────────────────────────────────────────┘
 tasks (3) · newest first ───────────────────────────────────────────────
  id  status    time    command                      group   dir      start
  21  · queued  (1m02s) cargo test --workspace       cargo   silly-…
  16  ✔ ok      5m40s   cargo build --bin …          cargo   silly-…  00:03:26
 task 20 log · follow ──────────────────────────────────────────────────
    Compiling thetawave-mobs v0.1.0
    ...
 q quit  ? help  / filter  Tab group  x kill  d rm  r restart  </> reorder
```

Running and paused tasks are pinned in an emphasized box at the top; everything
below is newest → oldest, so what's happening now is always visible and
scrolling down walks back through history.

## Install

```sh
cargo install --path .    # or copy target/release/pueui onto your PATH
```

Requires the `pueue` CLI on PATH and a running `pueued`. State comes from
`pueue status --json` and logs from `pueue log --json` (so any daemon config —
custom directories, profiles — just works). Fetches run on a background thread:
a slow or hung daemon can never freeze the UI (a red "data Ns stale" marker
appears instead). Colors honor `NO_COLOR` and `TERM=dumb`. Minimum terminal
size 40x7.

## Keys

| Key | Action |
|---|---|
| `j`/`k`, arrows · `gg`/`G` | select task · jump top/bottom |
| `Tab` / `Shift-Tab` | next / previous group filter (All → each group) |
| `/` | filter tasks by command text (`Esc` clears) |
| `Enter` | fullscreen log toggle |
| `f` / `End` · `PgUp`/`PgDn` · `Home` | follow log tail · page by a screenful · jump to the log's first line |
| `x` | kill a running/paused task (confirm shows the command) |
| `d` | remove a finished/queued/stashed task (confirm) |
| `r` | restart a finished task (always as a new task, appears at the top) |
| `s` / `u` | stash / enqueue |
| `<` / `>` | move a queued task earlier / later in run order |
| `p` | pause/start the current group |
| `+`/`-` | group parallel slots (0 = unlimited, shown as ∞) |
| `l` | limit the CPU and memory of everything the queue runs, on/off |
| `L` | choose the amounts for that limit |
| `c` | clean finished tasks in the group (confirm) |
| `a` | add a task to the current group (runs in pueui's cwd — shown in the dialog) |
| `R` refresh · `?` help · `q`/`Ctrl+C` quit | `Esc` closes/clears, never quits |

Mouse: the wheel scrolls whatever is under the cursor — the log over the log pane
(scrolling back to the bottom re-engages follow), the task selection over the
tables, the group filter over the header. Clicking selects a task row or a group
tab. While a confirm/input dialog is open the mouse is inert, so a stray click
can never confirm an action.

Copying: drag in the log pane (or the fullscreen log) to select text — dragging
past the top/bottom edge auto-scrolls — and release to copy the selection to the
system clipboard, via OSC 52 (the terminal sets the clipboard itself, so it works
over SSH) plus `wl-copy`/`xclip`/`xsel` when installed. `Esc` or a plain click
deselects. (Terminals also usually allow `Shift`+drag for native selection while
mouse capture is active.)

Scrollback: following a task costs one cheap 400-line tail per second, but
scrolling back past that tail transparently pulls in a 50,000-line window, so
the first error of a long `cargo test` run is always reachable. That window is
a deliberate bound rather than `pueue log --full`, whose JSON cannot be
streamed and which pueue itself warns can exhaust RAM on a huge log — and
since scrolling triggers the fetch on its own, it has to be bounded at the
source. A second 8 MB cap covers pathologically long lines. Whichever bound
bites, the newest output is kept and the cut is marked in the pane. Back at
the tail, the cheap refresh resumes.

Because the window lands *behind* where you are reading, the viewport holds
still rather than jumping — so `Home` is the way to reach the beginning of a
long log, and it stays pinned to the first line as the history arrives.
`PgUp`/`PgDn` move a screenful at a time.

Group-level actions target the filtered group, or the selected task's group under "All".
The All view shows a `group` column; queued rows show their wait time dimmed in parentheses.

## Limiting the queue

`l` caps the CPU and memory of everything `pueued` runs, including tasks already
running, for when you need the machine but don't want to pause. Press it again
to go back to full speed.

`L` opens a panel to choose the amounts, which `l` then uses. `↑`/`↓` choose a slider, `←`/`→` move it, `Home`/`End` jump to its ends;
all the way right means no limit. `Enter` turns the limit on, or changes it if it
already is, and `o` turns it off. `r` resets to the default, a quarter of the
machine.

The header shows `limit 8 cpu · 16G` while a limit is on. It belongs to the
service, so it stays on after you quit pueui, until you turn it off or reboot.
Your amounts are remembered in `~/.local/state/pueui/limit`. A stricter limit
already set on the service itself is kept.

It works through `systemctl --user set-property`, so `pueued` must run as a
systemd user service. It covers the whole daemon, not one group or task. Memory
is a soft cap: over it, tasks are slowed and swapped rather than killed. GPU use
is not limited, and slowed-down tasks with timeouts can fail.

## Development

```sh
cargo test          # fixture parsing + TestBackend renders + hardening & scrollback suites
cargo test -- --ignored   # plus a live daemon check; needs PUEUI_LIVE_TASK=<id>
cargo clippy --all-targets -- -D warnings
```

Design notes: `src/pueue.rs` is the data layer (serde over `pueue status --json`, with the
variable-shape `status` field inspected lazily), `src/app.rs` the state machine, key handling,
and background refresher, `src/ui.rs` pure rendering — all testable headlessly via
`TestBackend`. The code was adversarially reviewed (correctness, pueue semantics verified
against a live 4.0.4 daemon, interaction design, rendering robustness); the regression suite
in `tests/hardening.rs` pins every crash and key-model defect that review found, and
`tests/scrollback.rs` pins the log-window rules (including the `--lines` flag combination,
since `pueue log --json` alone silently returns only a handful of trailing lines). A possible
future upgrade is talking to the daemon via the `pueue-lib` socket protocol instead of the CLI.

## License

[MIT](LICENSE)
