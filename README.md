# pueui

A terminal manager & viewer for [pueue](https://github.com/Nukesor/pueue), built with [Ratatui](https://ratatui.rs).

Pueue is deliberately CLI-first and ships no TUI; pueui fills that gap: a live-refreshing
dashboard of every group and task, a log viewer that follows running output, and the common
management actions on single keys.

```
 pueui  All  cargo·1  default·1
 tasks (4) ─────────────────────────────────────────────────────────────
  id  status    time    command                      group   dir      start
  20  ▶ run     3m12s   cargo test -p thetawave-mobs cargo   peppy-…  00:24:11
  21  · queued  (1m02s) cargo test --workspace       cargo   silly-…
  16  ✔ ok      5m40s   cargo build --bin …          cargo   silly-…  00:03:26
 task 20 log · follow ──────────────────────────────────────────────────
    Compiling thetawave-mobs v0.1.0
    ...
 q quit  ? help  / filter  Tab group  x kill  d rm  r restart  </> reorder
```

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
| `f` / `End` · `PgUp`/`PgDn` | follow log tail · scroll |
| `x` | kill a running/paused task (confirm shows the command) |
| `d` | remove a finished/queued/stashed task (confirm) |
| `r` | restart a finished task (always as a new task at the back) |
| `s` / `u` | stash / enqueue |
| `<` / `>` | move a queued task earlier / later in run order |
| `p` | pause/start the current group |
| `+`/`-` | group parallel slots (0 = unlimited, shown as ∞) |
| `c` | clean finished tasks in the group (confirm) |
| `a` | add a task to the current group (runs in pueui's cwd — shown in the dialog) |
| `R` refresh · `?` help · `q`/`Ctrl+C` quit | `Esc` closes/clears, never quits |

Group-level actions target the filtered group, or the selected task's group under "All".
The All view shows a `group` column; queued rows show their wait time dimmed in parentheses.

## Development

```sh
cargo test          # fixture parsing + TestBackend renders + hardening regression suite
cargo clippy --all-targets -- -D warnings
```

Design notes: `src/pueue.rs` is the data layer (serde over `pueue status --json`, with the
variable-shape `status` field inspected lazily), `src/app.rs` the state machine, key handling,
and background refresher, `src/ui.rs` pure rendering — all testable headlessly via
`TestBackend`. The code was adversarially reviewed (correctness, pueue semantics verified
against a live 4.0.4 daemon, interaction design, rendering robustness); the regression suite
in `tests/hardening.rs` pins every crash and key-model defect that review found. A possible
future upgrade is talking to the daemon via the `pueue-lib` socket protocol instead of the CLI.
