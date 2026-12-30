use crate::SortField;
use crate::config::{Column, CustomCommand};
use crate::queue;
use pueue_lib::state::{GroupStatus, State};
use pueue_lib::task::{Task, TaskResult, TaskStatus};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, Borders, Cell, Clear, Paragraph, Row, Scrollbar, ScrollbarOrientation,
        ScrollbarState, Table, TableState, Wrap,
    },
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

pub fn status_display(status: &TaskStatus) -> String {
    match status {
        TaskStatus::Locked { .. } => "Locked".to_string(),
        TaskStatus::Stashed { .. } => "Stashed".to_string(),
        TaskStatus::Queued { .. } => "Queued".to_string(),
        TaskStatus::Running { .. } => "Running".to_string(),
        TaskStatus::Paused { .. } => "Paused".to_string(),
        TaskStatus::Done { result, .. } => match result {
            TaskResult::Success => "Success".to_string(),
            TaskResult::Failed(code) => format!("Failed ({})", code),
            TaskResult::Killed => "Killed".to_string(),
            TaskResult::Errored => "Errored".to_string(),
            TaskResult::DependencyFailed => "Dependency Failed".to_string(),
            _ => "Done".to_string(),
        },
    }
}

pub struct FormattedTask<'a> {
    pub id: String,
    pub status: String,
    pub command: String,
    pub path: String,
    pub end: String,
    pub duration: String,
    pub full_command: &'a str,
    pub full_path: String,
    pub group: &'a str,
    pub label: Option<&'a str>,
    pub priority: String,
    /// Readable state (see `queue::state_text`); queue position is filled in by the caller
    pub state: String,
    pub time: String,
}

impl<'a> FormattedTask<'a> {
    /// Match against id, status, command and path, plus any optional column that is shown
    pub fn matches_filter(&self, filter: &str, columns: &[Column]) -> bool {
        if filter.is_empty() {
            return true;
        }
        let filter = filter.to_lowercase();
        let shown_matches = columns.iter().any(|column| match column {
            Column::Group => self.group.to_lowercase().contains(&filter),
            Column::Label => self
                .label
                .is_some_and(|label| label.to_lowercase().contains(&filter)),
            Column::Priority => self.priority.contains(&filter),
            Column::State => self.state.to_lowercase().contains(&filter),
            _ => false,
        });
        shown_matches
            || self.id.to_lowercase().contains(&filter)
            || self.status.to_lowercase().contains(&filter)
            || self.command.to_lowercase().contains(&filter)
            || self.path.to_lowercase().contains(&filter)
    }

    /// The text shown for this task in the given column
    pub fn cell(&self, column: Column) -> String {
        match column {
            Column::Id => self.id.clone(),
            Column::Path => self.path.clone(),
            Column::Command => self.command.clone(),
            Column::End => self.end.clone(),
            Column::Duration => self.duration.clone(),
            Column::Status => self.status.clone(),
            Column::Group => self.group.to_string(),
            Column::Label => self.label.unwrap_or("").to_string(),
            Column::Priority => self.priority.clone(),
            Column::State => self.state.clone(),
            Column::Time => self.time.clone(),
        }
    }
}

pub fn column_header(column: Column) -> &'static str {
    match column {
        Column::Id => "Id",
        Column::Path => "Path suffix",
        Column::Command => "Command",
        Column::End => "End",
        Column::Duration => "Duration",
        Column::Status => "Status",
        Column::Group => "Group",
        Column::Label => "Label",
        Column::Priority => "Prio",
        Column::State => "State",
        Column::Time => "Time",
    }
}

/// Share of the flexible width for columns that grow with the terminal; `None` for fixed columns
fn flex_weight(column: Column) -> Option<u16> {
    match column {
        Column::Path | Column::Command => Some(1),
        Column::Label => Some(2),
        _ => None,
    }
}

/// Width constraints for the selection marker followed by `columns`.
/// Flexible columns share the width left by the fixed ones, by weight.
pub fn column_widths(columns: &[Column]) -> Vec<Constraint> {
    std::iter::once(Constraint::Length(1)) // Select indicator
        .chain(columns.iter().map(|column| match flex_weight(*column) {
            Some(weight) => Constraint::Fill(weight),
            None => Constraint::Length(match column {
                Column::Id => 4,
                Column::End | Column::Duration => 10,
                Column::Status => 12,
                Column::Group => 18,
                Column::Priority => 4,
                Column::State => 16,
                Column::Time => 8,
                _ => unreachable!("flexible columns are handled above"),
            }),
        }))
        .collect()
}

/// Format seconds as "42s", "3m 7s" or "2h 5m"
pub fn format_secs(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        format!("{}s", secs)
    } else if secs < 3600 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    }
}

pub fn format_task<'a>(id: usize, task: &'a Task, now: &jiff::Timestamp) -> FormattedTask<'a> {
    let (start, end) = task.start_and_end();
    let duration_str = if let Some(start) = start {
        let start_ts = jiff::Timestamp::from_second(start.timestamp()).unwrap();
        let end_ts = end
            .map(|e| jiff::Timestamp::from_second(e.timestamp()).unwrap())
            .unwrap_or_else(|| *now);
        format_secs(end_ts.duration_since(start_ts).as_secs())
    } else {
        "-".to_string()
    };

    let end_str = if let Some(end_time) = end {
        let end_ts = jiff::Timestamp::from_second(end_time.timestamp()).unwrap();
        let end_zoned = end_ts.to_zoned_datetime(jiff::tz::TimeZone::system());
        let now_zoned = now.to_zoned_datetime(jiff::tz::TimeZone::system());
        if end_zoned.date() == now_zoned.date() {
            format!("{:02}:{:02}", end_zoned.hour(), end_zoned.minute())
        } else {
            format!("{}", end_zoned.date())
        }
    } else {
        "-".to_string()
    };

    let command_basename = Path::new(&task.command)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&task.command)
        .to_string();

    FormattedTask {
        id: id.to_string(),
        status: status_display(&task.status),
        command: command_basename,
        path: task
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .map(|name| format!("{}/", name))
            .unwrap_or_else(|| task.path.to_string_lossy().into_owned()),
        end: end_str,
        duration: duration_str,
        full_command: &task.command,
        full_path: task.path.to_string_lossy().into_owned(),
        group: &task.group,
        label: task.label.as_deref(),
        priority: task.priority.to_string(),
        state: queue::state_text(&task.status, task.label.as_deref(), None),
        time: queue::time_secs(task, now)
            .map(format_secs)
            .unwrap_or_else(|| "-".to_string()),
    }
}

/// Label prefix of tasks stashed until another worktree's jobs are done
pub const HELD_LABEL_PREFIX: &str = "held:";

/// Row colour for a task, from its displayed status and label
pub fn row_style(status: &str, label: Option<&str>) -> Style {
    let color = if status == "Running" || status == "Success" {
        Color::Green
    } else if status.starts_with("Failed") || status == "Errored" || status == "Killed" {
        Color::Red
    } else if status == "Queued" {
        Color::Yellow
    } else if status == "Paused" {
        Color::Blue
    } else if status == "Stashed" && label.is_some_and(|l| l.starts_with(HELD_LABEL_PREFIX)) {
        // Held back, but will be released: set apart from plain stashed tasks
        Color::Magenta
    } else {
        Color::DarkGray
    };
    Style::default().fg(color)
}

/// A line of the task table: a group header (grouped view) or a task
enum DisplayRow {
    Header(String),
    Task(usize),
}

/// Group section header: "xcode  (1 parallel, running)", yellow when the group is paused
fn group_header(state: &State, group: &str) -> Line<'static> {
    let (text, color) = match state.groups.get(group) {
        Some(g) => {
            let status = format!("{:?}", g.status).to_lowercase();
            // Reset = the terminal's text colour; palette white is near-invisible on light themes.
            let color = if g.status == GroupStatus::Running {
                Color::Reset
            } else {
                Color::Yellow
            };
            (
                format!("{group}  ({} parallel, {status})", g.parallel_tasks),
                color,
            )
        }
        None => (group.to_string(), Color::Reset),
    };
    Line::from(text).style(Style::default().fg(color).add_modifier(Modifier::BOLD))
}

/// helper function to create a centered rect using up certain percentage of the available rect `r`
pub(crate) fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

pub struct UiState<'a> {
    pub state: &'a Option<State>,
    pub table_state: &'a mut TableState,
    pub task_ids: &'a [usize],
    pub now: jiff::Timestamp,
    pub show_details: bool,
    pub filter_text: &'a str,
    pub input_mode: bool,
    pub sort_mode: bool,
    pub sort_field: SortField,
    pub log_view: Option<(&'a str, u16)>,
    pub connection_error: Option<&'a str>,
    pub error_modal: Option<&'a str>,
    pub selected_task_ids: &'a HashSet<usize>,
    pub help_mode: bool,
    pub help_scroll_offset: u16,
    pub custom_commands: &'a BTreeMap<String, CustomCommand>,
    pub config_path: Option<&'a std::path::Path>,
    pub columns: &'a [Column],
    /// Show a section per pueue group
    pub grouped: bool,
    /// Last output line of running tasks, shown dimmed under their row
    pub last_lines: &'a HashMap<usize, String>,
}

pub fn build_help_text(
    custom_commands: &BTreeMap<String, CustomCommand>,
    config_path: Option<&Path>,
) -> String {
    let mut help_text = String::new();
    help_text.push_str("Navigation\n");
    help_text.push_str("  j/↓       Move down\n");
    help_text.push_str("  k/↑       Move up\n");
    help_text.push_str("  PgUp/PgDn Page up/down\n");
    help_text.push_str("  Home/End  First/last task\n");
    help_text.push_str("\nActions\n");
    help_text.push_str("  r         Run/restart task(s)\n");
    help_text.push_str("  p         Pause task(s)\n");
    help_text.push_str("  x         Kill task(s)\n");
    help_text.push_str("  Enter     View task logs\n");
    help_text.push_str("  Backspace Remove task(s)\n");
    help_text.push_str("  Space     Toggle selection\n");
    help_text.push_str("  ?         Show this help\n");
    help_text.push_str("\nOther\n");
    help_text.push_str("  Ctrl+a    Select all tasks\n");
    help_text.push_str("  d         Show task details\n");
    help_text.push_str("  f         Filter tasks\n");
    help_text.push_str("  s         Sort tasks\n");
    help_text.push_str("  v         Toggle group view\n");
    help_text.push_str("  Tab       Sessions view (if configured)\n");
    help_text.push_str("  c         Edit config file\n");
    help_text.push_str("  q         Quit\n");
    help_text.push_str("  Esc       Clear selection/filter\n");

    if !custom_commands.is_empty() {
        help_text.push_str("\nCustom Commands\n");
        for (name, cmd) in custom_commands {
            help_text.push_str(&format!("  {:10} {}\n", cmd.key, name));
        }
    }

    if let Some(path) = config_path {
        help_text.push_str(&format!("\nConfig: {}", path.display()));
    }

    help_text
}

pub(crate) fn help_modal_line_count(
    custom_commands: &BTreeMap<String, CustomCommand>,
    config_path: Option<&Path>,
    content_width: u16,
    content_height: u16,
) -> u16 {
    let help_text = build_help_text(custom_commands, config_path);
    let width = content_width.max(1);
    let paragraph = Paragraph::new(help_text).wrap(Wrap { trim: false });
    let mut line_count = paragraph.line_count(width) as u16;

    if line_count > content_height && width > 1 {
        // Account for the scrollbar column overwriting the last text column.
        line_count = paragraph.line_count(width.saturating_sub(1)) as u16;
    }

    line_count
}

pub fn draw(f: &mut Frame, ui_state: &mut UiState) {
    if let Some((logs, scroll_offset)) = ui_state.log_view {
        let size = f.area();
        let block = Block::default()
            .borders(Borders::ALL)
            .title(" Task Log (Esc to close) ");

        // default tab stop width in terminals is typically 8 characters
        let logs = logs.replace('\t', "        ");
        let p = Paragraph::new(logs)
            .block(block)
            .wrap(Wrap { trim: false })
            .scroll((scroll_offset, 0)); // (y, x)

        f.render_widget(p, size);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints(
            [
                Constraint::Length(3),
                Constraint::Min(0),
                Constraint::Length(3),
            ]
            .as_ref(),
        )
        .split(f.area());

    let title_block = Block::default()
        .borders(Borders::ALL)
        .title(" Pui - Pueue TUI ");
    let title = Paragraph::new(
        "r: Run | p: Pause | x: Kill | Enter: Logs | Backspace: Remove | Space: Select | ?: Help",
    )
    .block(title_block);
    f.render_widget(title, chunks[0]);

    // Use full width for the table (chunks[1])
    let table_area = chunks[1];

    if let Some(s) = &ui_state.state {
        // The group column is redundant when tasks are already sectioned by group
        let columns: Vec<Column> = ui_state
            .columns
            .iter()
            .copied()
            .filter(|c| !(ui_state.grouped && *c == Column::Group))
            .collect();
        let positions = queue::queue_positions(s);

        // Display rows: a header before each group's tasks (grouped view), then the tasks.
        // task_ids is already ordered by group in the grouped view.
        let mut display: Vec<DisplayRow> = Vec::new();
        for id in ui_state.task_ids {
            let Some(task) = s.tasks.get(id) else {
                continue;
            };
            let new_group = match display.iter().rev().find_map(|row| match row {
                DisplayRow::Task(prev) => s.tasks.get(prev).map(|t| t.group.as_str()),
                DisplayRow::Header(_) => None,
            }) {
                Some(prev_group) => prev_group != task.group,
                None => true,
            };
            if ui_state.grouped && new_group {
                display.push(DisplayRow::Header(task.group.clone()));
            }
            display.push(DisplayRow::Task(*id));
        }
        let last_line = |id: &usize| -> Option<&String> {
            s.tasks
                .get(id)
                .filter(|t| matches!(t.status, TaskStatus::Running { .. }))
                .and(ui_state.last_lines.get(id))
        };
        let heights: Vec<u16> = display
            .iter()
            .map(|row| match row {
                DisplayRow::Task(id) if last_line(id).is_some() => 2,
                _ => 1,
            })
            .collect();

        let rows: Vec<Row> = display
            .iter()
            .zip(&heights)
            .map(|(row, height)| {
                let DisplayRow::Task(id) = row else {
                    // Group headers are drawn over this empty row after the table
                    return Row::new(Vec::<Cell>::new());
                };
                let task = &s.tasks[id];
                let mut ft = format_task(*id, task, &ui_state.now);
                ft.state = queue::state_text(&task.status, ft.label, positions.get(id).copied());
                let style = row_style(&ft.status, ft.label);

                // Selection indicator: * for selected, empty for unselected
                let indicator = if ui_state.selected_task_ids.contains(id) {
                    "*"
                } else {
                    " "
                };

                Row::new(
                    std::iter::once(Cell::from(indicator))
                        .chain(columns.iter().map(|c| Cell::from(ft.cell(*c)))),
                )
                .height(*height)
                .style(style)
            })
            .collect();

        let header =
            Row::new(std::iter::once(" ").chain(columns.iter().map(|c| column_header(*c)))).style(
                Style::default()
                    .add_modifier(Modifier::BOLD)
                    .fg(Color::Cyan),
            );

        let widths = column_widths(&columns);

        let task_table = Table::new(rows, widths)
            .header(header)
            .block(Block::default().borders(Borders::ALL).title(" Tasks "))
            // Palette slot 236, not a fixed RGB: the terminal theme defines it (Ghostty's
            // custom-light/-dark set it one step from their background), so the selection
            // stays subtle in light and dark mode and keeps the row's own text colour.
            .row_highlight_style(Style::default().add_modifier(Modifier::BOLD).bg(Color::Indexed(236)))
            .highlight_symbol(">> ");

        // The table selects display rows; the app selects tasks. Map, render, map back.
        let selected_task_row = ui_state.table_state.selected();
        let selected_display_row = selected_task_row
            .and_then(|i| ui_state.task_ids.get(i))
            .and_then(|id| {
                display
                    .iter()
                    .position(|row| matches!(row, DisplayRow::Task(t) if t == id))
            });
        ui_state.table_state.select(selected_display_row);
        // Keep the selected task's group header in view when scrolling up to it
        if let Some(row) = selected_display_row
            && row > 0
            && matches!(display[row - 1], DisplayRow::Header(_))
            && ui_state.table_state.offset() >= row
        {
            *ui_state.table_state.offset_mut() = row - 1;
        }

        f.render_stateful_widget(task_table, table_area, ui_state.table_state);

        // Draw group headers and last output lines over their reserved lines
        let inner = table_area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        let bottom = inner.y + inner.height;
        let mut y = inner.y + 1; // below the column header
        for (row, height) in display
            .iter()
            .zip(&heights)
            .skip(ui_state.table_state.offset())
        {
            if y + height > bottom {
                break;
            }
            match row {
                DisplayRow::Header(group) => {
                    let line = group_header(s, group);
                    f.render_widget(Paragraph::new(line), Rect::new(inner.x, y, inner.width, 1));
                }
                DisplayRow::Task(id) => {
                    if let Some(text) = last_line(id) {
                        const INDENT: u16 = 5;
                        let area = Rect::new(
                            inner.x + INDENT,
                            y + 1,
                            inner.width.saturating_sub(INDENT),
                            1,
                        );
                        let line = Line::from(format!("└ {text}"))
                            .style(Style::default().fg(Color::DarkGray));
                        f.render_widget(Paragraph::new(line), area);
                    }
                }
            }
            y += height;
        }
        ui_state.table_state.select(selected_task_row);

        // Calculate visible rows: height - 2 (top/bottom borders) - 1 (header)
        let visible_rows = table_area.height.saturating_sub(3) as usize;
        let content_lines: usize = heights.iter().map(|h| *h as usize).sum();
        if content_lines > visible_rows {
            let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(Some("↑"))
                .end_symbol(Some("↓"));
            let mut scrollbar_state = ScrollbarState::new(display.len())
                .viewport_content_length(visible_rows)
                .position(selected_display_row.unwrap_or(0));

            f.render_stateful_widget(scrollbar, table_area, &mut scrollbar_state);
        }

        // Task Details Popup
        if ui_state.show_details {
            let selected_id = ui_state
                .table_state
                .selected()
                .and_then(|i| ui_state.task_ids.get(i));

            let details_text = if let Some(id) = selected_id {
                if let Some(task) = s.tasks.get(id) {
                    let ft = format_task(*id, task, &ui_state.now);

                    let mut details = format!(
                        "ID: {}\nStatus: {}\nCommand: {}\nPath: {}\nEnd: {}\nDuration: {}\nGroup: {}\n",
                        ft.id, ft.status, ft.command, ft.path, ft.end, ft.duration, ft.group
                    );
                    if let Some(label) = ft.label {
                        details.push_str(&format!("Label: {}\n", label));
                    }
                    details.push_str(&format!(
                        "\nFull Command: {}\nFull Path: {}\n",
                        ft.full_command, ft.full_path
                    ));
                    details
                } else {
                    "Task not found".to_string()
                }
            } else {
                "No task selected".to_string()
            };

            let area = centered_rect(60, 60, f.area());
            f.render_widget(Clear, area); // Clear the background

            let details_block = Paragraph::new(details_text)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(" Details (Esc to close) "),
                )
                .wrap(Wrap { trim: false });
            f.render_widget(details_block, area);
        }
    } else {
        let loading = Paragraph::new("Loading state from Pueue...")
            .block(Block::default().borders(Borders::ALL).title(" Tasks "));
        f.render_widget(loading, table_area);
    }

    let footer_content: Line = if let Some(error) = ui_state.connection_error {
        Line::from(error).style(Style::default().fg(Color::Red))
    } else if ui_state.sort_mode {
        // Build sort options with highlighting for currently selected field
        let highlight = Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD);
        let normal = Style::default();

        // (text before the key, key, text after the key, field)
        let mut options = vec![
            ("", "i", "d", SortField::Id),
            ("", "s", "tatus", SortField::Status),
            ("", "c", "ommand", SortField::Command),
            ("", "p", "ath", SortField::Path),
        ];
        for column in ui_state.columns {
            match column {
                Column::Group => options.push(("", "g", "roup", SortField::Group)),
                Column::Label => options.push(("", "l", "abel", SortField::Label)),
                Column::Priority => options.push(("p", "r", "iority", SortField::Priority)),
                _ => {}
            }
        }

        let mut spans = vec![Span::raw("Sort by: ")];
        for (before, key, after, field) in options {
            let style = if ui_state.sort_field == field {
                highlight
            } else {
                normal
            };
            spans.push(Span::raw(format!("{before}[")).style(style));
            spans.push(Span::raw(key).style(style.add_modifier(Modifier::UNDERLINED)));
            spans.push(Span::raw(format!("]{after}")).style(style));
            spans.push(Span::raw(" | "));
        }
        spans.push(Span::raw("Esc: cancel"));
        Line::from(spans)
    } else if ui_state.input_mode {
        Line::from(format!("Filter: {}_ (Esc to clear)", ui_state.filter_text))
    } else if !ui_state.filter_text.is_empty() {
        Line::from(format!("Filter: {} (Esc to clear)", ui_state.filter_text))
    } else if !ui_state.selected_task_ids.is_empty() {
        Line::from(format!(
            "{} selected (Esc to clear)",
            ui_state.selected_task_ids.len()
        ))
    } else if let Some(state) = ui_state.state {
        let c = queue::counts(state);
        Line::from(format!(
            "{} running · {} queued · {} held · {} failed",
            c.running, c.queued, c.held, c.failed
        ))
    } else {
        Line::from("Connected to Pueue daemon")
    };

    let footer = Paragraph::new(footer_content).block(Block::default().borders(Borders::ALL));
    f.render_widget(footer, chunks[2]);

    // Help modal
    if ui_state.help_mode {
        let area = centered_rect(70, 80, f.area());
        f.render_widget(Clear, area);

        let help_text = build_help_text(ui_state.custom_commands, ui_state.config_path);
        let content_width = area.width.saturating_sub(2).max(1);
        let content_height = area.height.saturating_sub(2);
        let line_count = help_modal_line_count(
            ui_state.custom_commands,
            ui_state.config_path,
            content_width,
            content_height,
        );

        let help_block = Paragraph::new(help_text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Key Bindings (? or Esc to close) "),
            )
            .wrap(Wrap { trim: false })
            .scroll((ui_state.help_scroll_offset, 0));
        f.render_widget(help_block, area);

        if line_count > content_height {
            let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(Some("↑"))
                .end_symbol(Some("↓"));
            let line_count = line_count as usize;
            let max_offset = line_count.saturating_sub(content_height as usize);
            // Map scroll offset to full content range so the thumb reaches both ends.
            // This is needed because help_scroll_offset is a top-of-viewport index,
            // while the scrollbar thumb position expects a position within the full content range.
            // Passing the raw offset means the thumb never reaches the bottom.
            // So we map offset from [0..max_offset] to [0..line_count-1]
            // The task table doesn't need this because it uses the selected row index.
            let position = if max_offset == 0 || line_count <= 1 {
                0
            } else {
                let scaled = (ui_state.help_scroll_offset as usize)
                    .saturating_mul(line_count.saturating_sub(1))
                    / max_offset;
                scaled.min(line_count.saturating_sub(1))
            };
            let mut scrollbar_state = ScrollbarState::new(line_count)
                .viewport_content_length(content_height as usize)
                .position(position);
            // rnender scrollbar within the help modal border
            let scrollbar_area = area.inner(Margin {
                vertical: 1,
                horizontal: 1,
            });
            f.render_stateful_widget(scrollbar, scrollbar_area, &mut scrollbar_state);
        }
    }

    // Error modal (takes priority over everything else)
    if let Some(error) = ui_state.error_modal {
        let area = centered_rect(60, 20, f.area());
        f.render_widget(Clear, area);

        let error_block = Paragraph::new(error)
            .style(Style::default().fg(Color::Red))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Error (Esc to dismiss) ")
                    .border_style(Style::default().fg(Color::Red)),
            )
            .wrap(Wrap { trim: false });
        f.render_widget(error_block, area);
    }
}
