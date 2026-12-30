# Pui

Pui is a live, interactive terminal dashboard for non-interactive background tasks managed by [Pueue](https://github.com/nukesor/pueue). Watch tasks run, stream their logs, filter and sort the task list, and run custom commands without leaving your terminal.

Pui can manage long-running services. It is also useful for finite-lived processes that you run repeatedly, and for running multiple commands in parallel in the background. Typical examples include builds, tests, scripts, and development servers.

![demo](docs/demo.gif)

## Features

- **Real-time monitoring** — task statuses refresh automatically
- **Task management** — start, pause, kill, restart, and remove tasks
- **Streaming log viewer** — real-time log streaming with autoscroll
- **Task filtering** — interactive text filter across id, status, command, path, and any shown group/label/priority column
- **Column sorting** — sort tasks by id, status, command, or path; and by group, label, or priority when those columns are shown
- **Multi-select** — toggle selection on multiple tasks then apply actions to all selected tasks at once
- **Custom commands** — define key-bound commands that run in the selected task's working directory (e.g., launch lazygit, an editor, or shell)

## Pre-requisites

[Install Pueue](https://github.com/Nukesor/pueue#installation).

## Installation

Download the [latest Github release](https://github.com/tekumara/pui/releases/latest) manually, or using [eget](https://github.com/zyedidia/eget):

```bash
eget tekumara/pui
```

## Usage

Make sure the `pueued` daemon is running before starting `pui`.

Use `pueue` to create new tasks, and then `pui` to manage them.

To create a stashed task (ie: one that isn't started):

```bash
pueue add -s -- 'echo hello world'
```

To start pui:

```bash
pui
```

To start with the task list already filtered (as if typed after `f`; Esc clears it):

```bash
pui --filter build   # or: pui -f build, pui --filter=build
```

## Configuration

Pui is configured via a TOML file located at the platform-specific config directory:

| Platform    | Path                                                              |
| ----------- | ----------------------------------------------------------------- |
| Linux/macOS | `$XDG_CONFIG_HOME/pui/config.toml` or `~/.config/pui/config.toml` |
| Windows     | `%APPDATA%\pui\config.toml`                                       |

### Example

```toml
[custom_commands]
lazygit = { key = "g", cmd = ["lazygit"] }
editor = { key = "ctrl+e", cmd = ["nvim", "."] }
shell = { key = "alt+s", cmd = ["sh", "-c", "$SHELL"] }
```

### Columns

`columns` sets which task table columns are shown, and in what order. The default is:

```toml
columns = ["id", "path", "command", "end", "duration", "status"]
```

Also available: `group` (the pueue group), `label` and `priority`. For example, to see which group each task is queued in, and in what order it will run:

```toml
columns = ["id", "group", "priority", "label", "path", "duration", "status"]
```

Two more columns summarise the queue: `state` (building, queued #N in run order, held, paused, ok, failed) and `time` (runtime while running, wait so far while queued or held, duration once done).

### View

`view = "groups"` shows a section per pueue group, with the group's parallel limit and status, and its tasks in run order: running, queued, held, done. A running task's last output line is shown under it. Press `v` to switch between this and the flat table (`view = "table"`, the default).

### Sessions

A second view for work that isn't in pueue, such as terminal sessions and what they are running. `Tab` switches between it and the queue, and `pui --sessions` starts there. Its rows come from a command, run every `interval` seconds while the view is open:

```toml
[sessions]
cmd = ["my-sessions-script"]
interval = 3
```

The command prints JSON:

```json
{
  "summary": "1 working",
  "columns": [{ "title": "State", "width": 10 }, { "title": "Session", "fill": 2 }, { "title": "Branch" }],
  "rows": [
    { "id": "a", "key": "3", "cells": ["working", "Fix the parser", "fix/parser"], "color": "blue",
      "details": "Shown by d", "open": { "run": ["tmux", "switch-client", "-t", "%12"], "quit": true } },
    { "id": "a/1", "cells": ["running", "└ tests"], "color": "green", "open": { "log": 7 } },
    { "id": "rest", "heading": true, "cells": ["── other jobs ──"], "color": "grey" }
  ]
}
```

- A column has a fixed `width`, or shares the space left in proportion to `fill` (1 by default).
- `id` must stay the same between runs, so the cursor can follow its row. `color` is `red`, `green`, `yellow`, `blue`, `magenta`, `grey` or `plain`.
- `Enter` does what `open` says: show a pueue task's `log`, or `run` a command and, with `quit`, close pui. `key` is a digit that opens the row directly.

### Custom Commands

Custom commands are key-bound commands that run in the selected task's working directory. Each command has:

- **key** — the key binding to trigger the command (e.g., `"g"`, `"ctrl+e"`, `"alt+r"`, `"opt+q"`)
- **cmd** — the command and arguments to run as an array (e.g., `["lazygit", "log"]`)
