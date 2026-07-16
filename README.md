# pueui

A terminal manager & viewer for [pueue](https://github.com/Nukesor/pueue), built with [Ratatui](https://ratatui.rs).

Pueue is deliberately CLI-first and ships no TUI; pueui fills that gap: a live-refreshing
dashboard of every group and task, a log viewer that follows running output, and the common
management actions on single keys.

```
 pueui  All  cargo·1  default·1
 tasks (4) ─────────────────────────────────────────────────────────────
  id  status    time    command                        dir          start
  20  ▶ run     3m12s   cargo test -p thetawave-mobs   peppy-…      00:24:11
  21  · queued  1m02s   cargo test --workspace         silly-…
  16  ✔ ok      5m40s   cargo build --bin …            silly-…      00:03:26
 task 20 log · follow ──────────────────────────────────────────────────
    Compiling thetawave-mobs v0.1.0
    ...
 q quit  ? help  j/k select  Tab group  x kill  d rm  r restart  J/K reorder
```

## Install

```sh
cargo install --path .
```

Requires the `pueue` CLI on PATH and a running `pueued`. pueui shells out to
`pueue status --json` for state (1 s refresh) and to pueue subcommands for actions,
so it tolerates daemon versions and config without speaking the socket protocol.
Task logs are read from `$PUEUE_DATA_DIR/task_logs/` or `~/.local/share/pueue/task_logs/`.

## Keys

| Key | Action |
|---|---|
| `j`/`k`, arrows | select task |
| `Tab` / `g` | cycle group filter (All → each group) |
| `Enter` | fullscreen log toggle |
| `f` / `End` | follow log tail · `PgUp`/`PgDn` scroll |
| `x` | kill task (confirm) |
| `d` | remove finished/queued task (confirm) |
| `r` | restart a finished task (re-enqueues at the back) |
| `s` / `u` | stash / enqueue |
| `J`/`K` | move a queued task down/up in run order (`pueue switch`) |
| `G` | pause/start the current group |
| `+`/`-` | adjust the group's parallel slots |
| `c` | clean finished tasks in the group (confirm) |
| `a` | add a task to the current group (runs in pueui's cwd) |
| `R` | refresh now · `?` help · `q` quit |

Group-level actions target the filtered group, or the selected task's group under "All".

## Development

```sh
cargo test          # parses a real captured status fixture + TestBackend render tests
cargo clippy --all-targets -- -D warnings
```

Design notes: `src/pueue.rs` is the data layer (serde over `pueue status --json`, with the
variable-shape `status` field inspected lazily), `src/app.rs` the state machine and key
handling, `src/ui.rs` pure rendering — testable headlessly via `TestBackend`. A possible
future upgrade is talking to the daemon directly via the `pueue-lib` crate instead of the CLI.
