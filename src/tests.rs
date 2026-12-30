use anyhow::Result;
use chrono::{Local, TimeZone};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use futures::StreamExt;
use pueue_lib::state::State;
use pueue_lib::task::{Task, TaskResult, TaskStatus};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, layout::Rect, widgets::TableState};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use crate::LogState;
use crate::SortField;
use crate::config::{Column, Config};
use crate::pueue_client::PueueClientOps;
use crate::ui;
use pueue_lib::message::TaskToRestart;

pub struct MockPueueClient {
    state: State,
}

impl MockPueueClient {
    pub fn new() -> Self {
        let mut state = State::default();

        // Fixed time for snapshot stability: 2026-01-01 00:00:00 (Local)
        let now = Local.timestamp_opt(1767225600, 0).unwrap();

        let task1 = Task {
            id: 0,
            created_at: now,
            original_command: "sleep 60".to_string(),
            command: "sleep 60".to_string(),
            path: PathBuf::from("/tmp"),
            envs: HashMap::new(),
            group: "default".to_string(),
            dependencies: vec![],
            priority: 0,
            label: None,
            status: TaskStatus::Running {
                enqueued_at: now,
                start: now,
            },
        };

        let task2 = Task {
            id: 1,
            created_at: now,
            original_command: "echo 'hello'".to_string(),
            command: "echo 'hello'".to_string(),
            path: PathBuf::from("/home/user"),
            envs: HashMap::new(),
            group: "default".to_string(),
            dependencies: vec![],
            priority: 0,
            label: None,
            status: TaskStatus::Done {
                enqueued_at: now,
                start: now,
                end: now,
                result: TaskResult::Success,
            },
        };

        let task3 = Task {
            id: 2,
            created_at: now,
            original_command: "false".to_string(),
            command: "false".to_string(),
            path: PathBuf::from("/tmp"),
            envs: HashMap::new(),
            group: "default".to_string(),
            dependencies: vec![],
            priority: 0,
            label: None,
            status: TaskStatus::Done {
                enqueued_at: now,
                start: now,
                end: now,
                result: TaskResult::Failed(1),
            },
        };

        state.tasks.insert(0, task1);
        state.tasks.insert(1, task2);
        state.tasks.insert(2, task3);

        Self { state }
    }
}

impl PueueClientOps for MockPueueClient {
    fn new(&self) -> impl std::future::Future<Output = Result<Self>> + 'static {
        // Give the viewing connection its own state, without borrowing the polling client.
        let state = self.state.clone();
        async move { Ok(Self { state }) }
    }

    async fn get_state(&mut self) -> Result<State> {
        Ok(self.state.clone())
    }

    async fn start_tasks(&mut self, _ids: Vec<usize>) -> Result<()> {
        Ok(())
    }

    async fn restart_tasks(&mut self, _tasks: Vec<TaskToRestart>) -> Result<()> {
        Ok(())
    }

    async fn enqueue_tasks(&mut self, _ids: Vec<usize>) -> Result<()> {
        Ok(())
    }

    async fn pause_tasks(&mut self, _ids: Vec<usize>) -> Result<()> {
        Ok(())
    }

    async fn kill_tasks(&mut self, _ids: Vec<usize>) -> Result<()> {
        Ok(())
    }

    async fn remove_tasks(&mut self, _ids: Vec<usize>) -> Result<()> {
        Ok(())
    }

    async fn start_log_stream(&mut self, id: usize, _lines: Option<usize>) -> Result<()> {
        // Only this independent mock connection is subscribed to the selected task.
        self.state.tasks.retain(|task_id, _| *task_id == id);
        Ok(())
    }

    async fn receive_stream_chunk(&mut self) -> Result<Option<String>> {
        // No first response for queued/quiet running tasks, just like Pueue.
        if self.state.tasks.values().any(|task| !task.is_done()) {
            std::future::pending::<()>().await;
        }
        if self.state.tasks.is_empty() {
            return Ok(None);
        }
        self.state.tasks.clear();
        Ok(Some("Log line 1\nLog line 2\nLog line 3".to_string()))
    }

    async fn reconnect(&mut self) -> Result<()> {
        Ok(())
    }
}

async fn setup_test_ui() -> Result<(State, Vec<usize>, Terminal<TestBackend>, jiff::Timestamp)> {
    // Set TZ to UTC for consistent snapshots across environments
    unsafe {
        std::env::set_var("TZ", "UTC");
    }

    let mut client = MockPueueClient::new();
    let state = client.get_state().await?;
    let task_ids: Vec<usize> = state.tasks.keys().cloned().collect();

    let backend = TestBackend::new(80, 24);
    let terminal = Terminal::new(backend)?;

    let now = Local.timestamp_opt(1767225600, 0).unwrap();
    let jiff_now = jiff::Timestamp::from_second(now.timestamp()).unwrap();

    Ok((state, task_ids, terminal, jiff_now))
}

fn buffer_contents(buffer: &Buffer) -> String {
    buffer
        .content
        .chunks(buffer.area.width as usize)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn test_ui_snapshot() -> Result<()> {
    let (state, task_ids, mut terminal, jiff_now) = setup_test_ui().await?;
    let mut table_state = TableState::default();
    table_state.select(Some(0));

    terminal.draw(|f| {
        let mut ui_state = ui::UiState {
            state: &Some(state),
            table_state: &mut table_state,
            task_ids: &task_ids,
            now: jiff_now.clone(),
            show_details: false,
            filter_text: "",
            input_mode: false,
            sort_mode: false,
            sort_field: SortField::default(),
            log_view: None,
            connection_error: None,
            error_modal: None,
            selected_task_ids: &HashSet::new(),
            help_mode: false,
            help_scroll_offset: 0,
            custom_commands: &BTreeMap::new(),
            config_path: None,
            columns: &Column::default_columns(),
            grouped: false,
            last_lines: &HashMap::new(),
        };
        ui::draw(f, &mut ui_state);
    })?;

    let ui = buffer_contents(terminal.backend().buffer());

    insta::assert_snapshot!(ui);

    Ok(())
}

/// A build-queue-like state: several lanes (groups), labels and priorities.
fn queue_state() -> State {
    // format_task reads the system time zone for end times; pin it like the other tests
    unsafe {
        std::env::set_var("TZ", "UTC");
    }
    let mut state = State::default();
    let now = Local.timestamp_opt(1767225600, 0).unwrap();
    let task =
        |id: usize, group: &str, label: Option<&str>, priority: i32, status: TaskStatus| Task {
            id,
            created_at: now,
            original_command: "xcodebuild test".to_string(),
            command: "xcodebuild test -scheme App".to_string(),
            path: PathBuf::from(format!("/work/app-wt{id}")),
            envs: HashMap::new(),
            group: group.to_string(),
            dependencies: vec![],
            priority,
            label: label.map(str::to_string),
            status,
        };
    let tasks = [
        task(
            0,
            "xcode",
            Some("app-wt0 · ios:test"),
            0,
            TaskStatus::Running {
                enqueued_at: now,
                start: now,
            },
        ),
        task(
            1,
            "xcode",
            Some("app-wt1 · ios:build"),
            5,
            TaskStatus::Queued { enqueued_at: now },
        ),
        task(
            2,
            "device-A8921915-D906-5B15-A89A-3793B530D96A",
            Some("app-wt2 · device:install"),
            0,
            TaskStatus::Queued { enqueued_at: now },
        ),
        task(
            3,
            "xcode",
            Some("held: behind app-wt1 · app-wt3 · ios:test"),
            0,
            TaskStatus::Stashed { enqueue_at: None },
        ),
        task(
            4,
            "research",
            None,
            -1,
            TaskStatus::Done {
                enqueued_at: now,
                start: now,
                end: now,
                result: TaskResult::Success,
            },
        ),
    ];
    for t in tasks {
        state.tasks.insert(t.id, t);
    }
    state
}

const QUEUE_COLUMNS: [Column; 8] = [
    Column::Id,
    Column::Group,
    Column::Priority,
    Column::Label,
    Column::Path,
    Column::Command,
    Column::Duration,
    Column::Status,
];

/// Render `queue_state()` with the queue columns on a 170-column terminal
fn render_queue(sort_mode: bool, sort_field: SortField) -> Result<String> {
    let state = queue_state();
    let task_ids: Vec<usize> = state.tasks.keys().cloned().collect();
    let mut terminal = Terminal::new(TestBackend::new(170, 16))?;
    let jiff_now = jiff::Timestamp::from_second(1767225600).unwrap();
    let mut table_state = TableState::default();
    table_state.select(Some(0));

    terminal.draw(|f| {
        let mut ui_state = ui::UiState {
            state: &Some(state),
            table_state: &mut table_state,
            task_ids: &task_ids,
            now: jiff_now,
            show_details: false,
            filter_text: "",
            input_mode: false,
            sort_mode,
            sort_field,
            log_view: None,
            connection_error: None,
            error_modal: None,
            selected_task_ids: &HashSet::new(),
            help_mode: false,
            help_scroll_offset: 0,
            custom_commands: &BTreeMap::new(),
            config_path: None,
            columns: &QUEUE_COLUMNS,
            grouped: false,
            last_lines: &HashMap::new(),
        };
        ui::draw(f, &mut ui_state);
    })?;

    Ok(buffer_contents(terminal.backend().buffer()))
}

#[tokio::test]
async fn test_ui_snapshot_queue_columns() -> Result<()> {
    insta::assert_snapshot!(render_queue(false, SortField::default())?);
    Ok(())
}

#[tokio::test]
async fn test_ui_snapshot_sort_mode_queue_columns() -> Result<()> {
    let ui = render_queue(true, SortField::Priority)?;
    let footer = ui.lines().nth(13).unwrap_or_default();
    assert!(
        footer.contains("[g]roup | p[r]iority | [l]abel"),
        "sort footer offers the shown optional columns: {footer}"
    );
    insta::assert_snapshot!(ui);
    Ok(())
}

#[tokio::test]
async fn test_sort_by_group_priority_and_label() {
    use crate::App;

    let state = queue_state();
    let config = Config {
        columns: QUEUE_COLUMNS.to_vec(),
        ..Config::default()
    };
    let mut app = App::new(
        MockPueueClient {
            state: state.clone(),
        },
        config,
    );
    app.state = Some(state);

    // Group, then highest priority first within the group, then id
    app.sort_field = SortField::Group;
    assert_eq!(app.get_filtered_task_ids(), vec![2, 4, 1, 0, 3]);

    // Highest priority first, then id
    app.sort_field = SortField::Priority;
    assert_eq!(app.get_filtered_task_ids(), vec![1, 0, 2, 3, 4]);

    // Unlabelled first, then by label
    app.sort_field = SortField::Label;
    assert_eq!(app.get_filtered_task_ids(), vec![4, 0, 1, 2, 3]);
}

#[test]
fn test_row_style_held_stashed_task_has_its_own_colour() {
    use ratatui::style::Color;

    let fg = |status, label| ui::row_style(status, label).fg;
    let held = Some("held: behind app-wt1 · app-wt3 · ios:test");

    assert_eq!(fg("Stashed", held), Some(Color::Magenta));
    // Plain stashed, queued and other statuses keep their colours
    assert_eq!(fg("Stashed", None), Some(Color::DarkGray));
    assert_eq!(
        fg("Stashed", Some("app-wt3 · ios:test")),
        Some(Color::DarkGray)
    );
    assert_eq!(fg("Queued", held), Some(Color::Yellow));
    assert_eq!(fg("Running", held), Some(Color::Green));
    assert_eq!(fg("Failed (1)", None), Some(Color::Red));
    assert_eq!(fg("Paused", None), Some(Color::Blue));
}

#[test]
fn test_filter_matches_shown_optional_columns_only() {
    let state = queue_state();
    let now = jiff::Timestamp::from_second(1767225600).unwrap();
    let held = ui::format_task(3, &state.tasks[&3], &now);
    let with_label = [Column::Id, Column::Label];

    assert!(held.matches_filter("behind", &with_label));
    assert!(!held.matches_filter("behind", &Column::default_columns()));
    let device = ui::format_task(2, &state.tasks[&2], &now);
    assert!(device.matches_filter("a8921915", &[Column::Group]));
    assert!(!device.matches_filter("a8921915", &Column::default_columns()));
    // Upstream fields still match without the optional columns
    assert!(held.matches_filter("stashed", &Column::default_columns()));
}

#[tokio::test]
async fn test_ui_snapshot_with_details() -> Result<()> {
    let (mut state, task_ids, mut terminal, jiff_now) = setup_test_ui().await?;
    let mut table_state = TableState::default();
    table_state.select(Some(0));

    // Add a long command and path to demonstrate wrapping
    if let Some(task) = state.tasks.get_mut(&0) {
        task.command = "long_command --option1 value1 --option2 value2 --option3 value3 --option4 value4 --option5 value5 --option6 value6".to_string();
        task.path = PathBuf::from(
            "/very/long/path/to/a/directory/that/should/definitely/wrap/at/some/point/in/the/ui/view",
        );
    }

    terminal.draw(|f| {
        let mut ui_state = ui::UiState {
            state: &Some(state),
            table_state: &mut table_state,
            task_ids: &task_ids,
            now: jiff_now,
            show_details: true,
            filter_text: "",
            input_mode: false,
            sort_mode: false,
            sort_field: SortField::default(),
            log_view: None,
            connection_error: None,
            error_modal: None,
            selected_task_ids: &HashSet::new(),
            help_mode: false,
            help_scroll_offset: 0,
            custom_commands: &BTreeMap::new(),
            config_path: None,
            columns: &Column::default_columns(),
            grouped: false,
            last_lines: &HashMap::new(),
        };
        ui::draw(f, &mut ui_state);
    })?;

    let ui = buffer_contents(terminal.backend().buffer());

    insta::assert_snapshot!(ui);

    Ok(())
}

#[tokio::test]
async fn test_ui_snapshot_with_scrollbar() -> Result<()> {
    let mut client = MockPueueClient::new();
    let mut state = client.get_state().await?;

    // Add many tasks to trigger scrollbar
    // Terminal height is 24, table area is ~16, visible rows ~13
    let now = Local.timestamp_opt(1767225600, 0).unwrap();
    for i in 3..20 {
        let task = Task {
            id: i,
            created_at: now,
            original_command: format!("sleep {}", i),
            command: format!("sleep {}", i),
            path: PathBuf::from("/tmp"),
            envs: HashMap::new(),
            group: "default".to_string(),
            dependencies: vec![],
            priority: 0,
            label: None,
            status: TaskStatus::Queued { enqueued_at: now },
        };
        state.tasks.insert(i, task);
    }

    let mut task_ids: Vec<usize> = state.tasks.keys().cloned().collect();
    task_ids.sort();

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend)?;
    let jiff_now = jiff::Timestamp::from_second(now.timestamp()).unwrap();

    let mut table_state = TableState::default();

    // Select the last task to move scrollbar to the bottom
    table_state.select(Some(task_ids.len().saturating_sub(1)));

    terminal.draw(|f| {
        let mut ui_state = ui::UiState {
            state: &Some(state),
            table_state: &mut table_state,
            task_ids: &task_ids,
            now: jiff_now.clone(),
            show_details: false,
            filter_text: "",
            input_mode: false,
            sort_mode: false,
            sort_field: SortField::default(),
            log_view: None,
            connection_error: None,
            error_modal: None,
            selected_task_ids: &HashSet::new(),
            help_mode: false,
            help_scroll_offset: 0,
            custom_commands: &BTreeMap::new(),
            config_path: None,
            columns: &Column::default_columns(),
            grouped: false,
            last_lines: &HashMap::new(),
        };
        ui::draw(f, &mut ui_state);
    })?;

    let ui = buffer_contents(terminal.backend().buffer());

    insta::assert_snapshot!(ui);

    Ok(())
}

#[tokio::test]
async fn test_ui_snapshot_filter_active() -> Result<()> {
    let (state, _, mut terminal, jiff_now) = setup_test_ui().await?;
    let mut table_state = TableState::default();
    table_state.select(Some(0));

    // Filter tasks by "1"
    let task_ids: Vec<usize> = state
        .tasks
        .iter()
        .filter(|(id, task)| {
            ui::format_task(**id, task, &jiff_now).matches_filter("1", &Column::default_columns())
        })
        .map(|(id, _)| *id)
        .collect();

    // Show filter active state with "1" as text
    terminal.draw(|f| {
        let mut ui_state = ui::UiState {
            state: &Some(state),
            table_state: &mut table_state,
            task_ids: &task_ids,
            now: jiff_now,
            show_details: false,
            filter_text: "1",
            input_mode: false,
            sort_mode: false,
            sort_field: SortField::default(),
            log_view: None,
            connection_error: None,
            error_modal: None,
            selected_task_ids: &HashSet::new(),
            help_mode: false,
            help_scroll_offset: 0,
            custom_commands: &BTreeMap::new(),
            config_path: None,
            columns: &Column::default_columns(),
            grouped: false,
            last_lines: &HashMap::new(),
        };
        ui::draw(f, &mut ui_state);
    })?;

    let ui = buffer_contents(terminal.backend().buffer());

    insta::assert_snapshot!(ui);

    Ok(())
}

#[tokio::test]
async fn test_ui_snapshot_remove_task() -> Result<()> {
    let (mut state, _, mut terminal, jiff_now) = setup_test_ui().await?;
    let mut table_state = TableState::default();
    table_state.select(Some(0));

    // Remove task with ID 1 to verify UI updates
    state.tasks.remove(&1);
    let mut task_ids: Vec<usize> = state.tasks.keys().cloned().collect();
    task_ids.sort();

    terminal.draw(|f| {
        let mut ui_state = ui::UiState {
            state: &Some(state),
            table_state: &mut table_state,
            task_ids: &task_ids,
            now: jiff_now,
            show_details: false,
            filter_text: "",
            input_mode: false,
            sort_mode: false,
            sort_field: SortField::default(),
            log_view: None,
            connection_error: None,
            error_modal: None,
            selected_task_ids: &HashSet::new(),
            help_mode: false,
            help_scroll_offset: 0,
            custom_commands: &BTreeMap::new(),
            config_path: None,
            columns: &Column::default_columns(),
            grouped: false,
            last_lines: &HashMap::new(),
        };
        ui::draw(f, &mut ui_state);
    })?;

    let ui = buffer_contents(terminal.backend().buffer());

    insta::assert_snapshot!(ui);

    Ok(())
}

#[tokio::test]
async fn test_ui_snapshot_log_view() -> Result<()> {
    let (state, task_ids, mut terminal, jiff_now) = setup_test_ui().await?;
    let mut table_state = TableState::default();
    table_state.select(Some(0));

    // Log with tabs and long lines
    let logs = "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua.\n\
                \t- Ut enim ad minim veniam, quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo consequat.\n\
                \t- Duis aute irure dolor in reprehenderit in voluptate velit esse cillum dolore eu fugiat nulla pariatur.\n\
                Excepteur sint occaecat cupidatat non proident, sunt in culpa qui officia deserunt mollit anim id est laborum.\n\
                Long line: Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo consequat. Duis aute irure dolor in reprehenderit in voluptate velit esse cillum dolore eu fugiat nulla pariatur.";
    let scroll_offset = 0;

    terminal.draw(|f| {
        let mut ui_state = ui::UiState {
            state: &Some(state),
            table_state: &mut table_state,
            task_ids: &task_ids,
            now: jiff_now,
            show_details: false,
            filter_text: "",
            input_mode: false,
            sort_mode: false,
            sort_field: SortField::default(),
            log_view: Some((logs, scroll_offset)),
            connection_error: None,
            error_modal: None,
            selected_task_ids: &HashSet::new(),
            help_mode: false,
            help_scroll_offset: 0,
            custom_commands: &BTreeMap::new(),
            config_path: None,
            columns: &Column::default_columns(),
            grouped: false,
            last_lines: &HashMap::new(),
        };
        ui::draw(f, &mut ui_state);
    })?;

    let ui = buffer_contents(terminal.backend().buffer());

    insta::assert_snapshot!(ui);

    Ok(())
}

#[tokio::test]
async fn test_ui_snapshot_log_view_end_key() -> Result<()> {
    // This test is designed to fail if using textwrap of naive line count
    // instead of Ratatui's Paragraph wrapper

    // Width 42 -> content wrap width is 40 (after borders).
    let backend = TestBackend::new(42, 4);
    let mut terminal = Terminal::new(backend)?;

    let mut table_state = TableState::default();
    table_state.select(Some(0));

    let mut log_state = LogState::new(0);
    log_state.logs = [
        // A long line that will be wrapped. At width>=6, Ratatui and textwrap disagree on
        // wrapped row count, so a textwrap-based "End" scroll doesn't reach the end of the logs.
        "PATH  /very/long/path/preceded/with/spaces/to/align/columns",
        // Final marker line we must be able to reach with End/G
        // Keep the marker <= page_width so it doesn't wrap (makes the assertion simple).
        "ZZ",
    ]
    .join("\n");

    // Simulate 'G' / End key press.
    // Borders take 2 lines => 2 lines of content visible and 40 columns of content width for wrapping.
    let page_height = 4 - 2;
    let page_width = 42 - 2;
    log_state.handle_key(
        KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT),
        page_height,
        page_width,
    );
    log_state.update_autoscroll(page_height, page_width);

    terminal.draw(|f| {
        let mut ui_state = ui::UiState {
            state: &None,
            table_state: &mut table_state,
            task_ids: &[],
            now: jiff::Timestamp::now(),
            show_details: false,
            filter_text: "",
            input_mode: false,
            sort_mode: false,
            sort_field: SortField::default(),
            log_view: Some((&log_state.logs, log_state.scroll_offset)),
            connection_error: None,
            error_modal: None,
            selected_task_ids: &HashSet::new(),
            help_mode: false,
            help_scroll_offset: 0,
            custom_commands: &BTreeMap::new(),
            config_path: None,
            columns: &Column::default_columns(),
            grouped: false,
            last_lines: &HashMap::new(),
        };
        ui::draw(f, &mut ui_state);
    })?;

    let ui = buffer_contents(terminal.backend().buffer());

    let buffer_lines: Vec<&str> = ui.lines().collect();
    let last_content_line = buffer_lines
        .iter()
        .rev()
        // Only consider actual paragraph lines (not the top/bottom border).
        .find(|line| line.starts_with('│') && line.ends_with('│'))
        .unwrap_or(&"");
    assert!(
        // Second to last line is the wrapped tail of the long path
        last_content_line.contains("ZZ"),
        "Expected last visible content line to contain the end marker, but got: {:?}",
        last_content_line
    );

    insta::assert_snapshot!(ui);

    Ok(())
}

#[tokio::test]
async fn test_ui_snapshot_log_view_end_key_then_down() -> Result<()> {
    // Ensure "scroll to end" (G/End) followed by a further down-step doesn't move beyond the end.

    // Width 42 -> content wrap width is 40 (after borders).
    let backend = TestBackend::new(42, 4);
    let mut terminal = Terminal::new(backend)?;

    let mut table_state = TableState::default();
    table_state.select(Some(0));

    let mut log_state = LogState::new(0);
    log_state.logs = ["AA", "ZZ"].join("\n");

    // Borders take 2 lines => 2 lines of content visible and 40 columns of content width for wrapping.
    let page_height = 4 - 2;
    let page_width = 42 - 2;

    // 'G' / End
    log_state.handle_key(
        KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT),
        page_height,
        page_width,
    );
    log_state.update_autoscroll(page_height, page_width);

    // One line beyond end
    log_state.handle_key(
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        page_height,
        page_width,
    );
    log_state.update_autoscroll(page_height, page_width);

    terminal.draw(|f| {
        let mut ui_state = ui::UiState {
            state: &None,
            table_state: &mut table_state,
            task_ids: &[],
            now: jiff::Timestamp::now(),
            show_details: false,
            filter_text: "",
            input_mode: false,
            sort_mode: false,
            sort_field: SortField::default(),
            log_view: Some((&log_state.logs, log_state.scroll_offset)),
            connection_error: None,
            error_modal: None,
            selected_task_ids: &HashSet::new(),
            help_mode: false,
            help_scroll_offset: 0,
            custom_commands: &BTreeMap::new(),
            config_path: None,
            columns: &Column::default_columns(),
            grouped: false,
            last_lines: &HashMap::new(),
        };
        ui::draw(f, &mut ui_state);
    })?;

    let ui = buffer_contents(terminal.backend().buffer());

    // Verify clamping: "ZZ" should remain on the last visible content line.
    let buffer_lines: Vec<&str> = ui.lines().collect();
    let content_lines: Vec<&&str> = buffer_lines
        .iter()
        .filter(|line| line.starts_with('│') && line.ends_with('│'))
        .collect();
    assert!(
        content_lines[1].contains("ZZ"),
        "Expected last visible content line to contain the end marker, but got: {:?}",
        content_lines[1]
    );

    insta::assert_snapshot!(ui);

    Ok(())
}

/// Viewing logs on a stashed task should show an empty log view, not hang.
/// The pueue daemon hangs on stream requests for tasks that have never run,
/// so the app must skip the stream and show empty logs instead.
#[tokio::test]
async fn test_log_view_stashed_task_shows_empty() -> Result<()> {
    use crate::App;
    use std::time::Duration;

    // Set TZ to UTC for consistent snapshots across environments
    unsafe {
        std::env::set_var("TZ", "UTC");
    }

    let mut state = State::default();
    let now = Local.timestamp_opt(1767225600, 0).unwrap();

    // Create a stashed task (has never run, so no logs)
    let stashed_task = Task {
        id: 0,
        created_at: now,
        original_command: "sleep 100".to_string(),
        command: "sleep 100".to_string(),
        path: PathBuf::from("/tmp"),
        envs: HashMap::new(),
        group: "default".to_string(),
        dependencies: vec![],
        priority: 0,
        label: None,
        status: TaskStatus::Stashed { enqueue_at: None },
    };
    state.tasks.insert(0, stashed_task);

    let mock_client = MockPueueClient {
        state: state.clone(),
    };
    let mut app = App::new(mock_client, Config::default());
    app.state = Some(state);

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend)?;

    // Initial draw to sync selection
    terminal.draw(|f| app.draw(f))?;
    assert_eq!(app.current_task_id, Some(0));

    // Send Enter key through the real on_key_event handler.
    // Stashed tasks have no log stream; opening the empty view must not wait.
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    tokio::time::timeout(
        Duration::from_secs(1),
        app.on_key_event(enter, &mut terminal),
    )
    .await
    .expect("on_key_event should not hang for a stashed task")
    .expect("on_key_event should not return an error");

    // Redraw with the new app mode
    terminal.draw(|f| app.draw(f))?;

    let ui = buffer_contents(terminal.backend().buffer());

    // The log view should be empty — no log content for a stashed task
    assert!(
        !ui.contains("Log line"),
        "Stashed task log view should be empty, but found log content"
    );
    // Should still show the log view border/title
    assert!(
        ui.contains("Task Log"),
        "Log view should be displayed with its title"
    );

    insta::assert_snapshot!(ui);

    Ok(())
}

/// Quiet running tasks and tasks waiting to start must not block the key handler.
#[tokio::test]
async fn test_log_view_without_output_remains_responsive() -> Result<()> {
    use crate::{App, AppMode};
    use std::time::Duration;

    let now = Local.timestamp_opt(1767225600, 0).unwrap();
    for status in [
        TaskStatus::Running {
            enqueued_at: now,
            start: now,
        },
        TaskStatus::Queued { enqueued_at: now },
    ] {
        let mut client = MockPueueClient::new();
        client.state.tasks.get_mut(&0).unwrap().status = status;
        let mut app = App::new(client, Config::default());
        app.refresh_state().await?;
        let mut terminal = Terminal::new(TestBackend::new(80, 24))?;
        terminal.draw(|f| app.draw(f))?;

        tokio::time::timeout(
            Duration::from_secs(1),
            app.on_key_event(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut terminal,
            ),
        )
        .await
        .expect("opening a quiet task must not block input")?;
        assert!(matches!(app.app_mode, AppMode::Log(_)));
        // Actually poll through connection/request setup to the pending log read.
        assert!(futures::poll!(app.log_stream.as_mut().unwrap().0.next()).is_pending());
        tokio::time::timeout(Duration::from_secs(1), app.refresh_state())
            .await
            .expect("state polling must continue while output is silent")?;
        terminal.draw(|f| app.draw(f))?;
        tokio::time::timeout(
            Duration::from_secs(1),
            app.on_key_event(
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                &mut terminal,
            ),
        )
        .await
        .expect("Esc must remain responsive")?;
        assert!(matches!(app.app_mode, AppMode::Normal));
        assert!(app.log_stream.is_none());
        app.on_key_event(
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            &mut terminal,
        )
        .await?;
        assert!(!app.running);
    }
    Ok(())
}

/// Test that selection follows task ID when sort order changes
#[tokio::test]
async fn test_selection_follows_task_id_after_sort() -> Result<()> {
    use crate::App;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    // Create a state with tasks that will reorder when sorted differently
    let mut state = State::default();
    let now = Local.timestamp_opt(1767225600, 0).unwrap();

    // Task 0: command "zzz" (will be last alphabetically)
    let task0 = Task {
        id: 0,
        created_at: now,
        original_command: "zzz".to_string(),
        command: "zzz".to_string(),
        path: PathBuf::from("/tmp"),
        envs: HashMap::new(),
        group: "default".to_string(),
        dependencies: vec![],
        priority: 0,
        label: None,
        status: TaskStatus::Queued { enqueued_at: now },
    };

    // Task 1: command "aaa" (will be first alphabetically)
    let task1 = Task {
        id: 1,
        created_at: now,
        original_command: "aaa".to_string(),
        command: "aaa".to_string(),
        path: PathBuf::from("/tmp"),
        envs: HashMap::new(),
        group: "default".to_string(),
        dependencies: vec![],
        priority: 0,
        label: None,
        status: TaskStatus::Queued { enqueued_at: now },
    };

    state.tasks.insert(0, task0);
    state.tasks.insert(1, task1);

    let mock_client = MockPueueClient {
        state: state.clone(),
    };
    let mut app = App::new(mock_client, Config::default());
    app.state = Some(state);

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend)?;

    // 1. select a task (Task 1 at row 1 when sorted by ID)
    app.table_state.select(Some(1));
    app.update_current_task_id();
    assert_eq!(app.current_task_id, Some(1));

    // 2. resorts the table so that the selected task ends up in a different row
    app.sort_field = SortField::Command;

    // 3. checks that the selected is still for the task in 1.
    // This triggers the sync logic via redraw
    terminal.draw(|f| app.draw(f))?;

    assert_eq!(
        app.current_task_id,
        Some(1),
        "Selection should still be Task 1"
    );
    assert_eq!(
        app.table_state.selected(),
        Some(0),
        "Task 1 (aaa) should now be at row 0"
    );

    let ui = buffer_contents(terminal.backend().buffer());

    insta::assert_snapshot!(ui);

    Ok(())
}

/// Test that deleting the last task keeps selection on the new last row
#[tokio::test]
async fn test_selection_after_deleting_last_task() -> Result<()> {
    use crate::App;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut state = State::default();
    let now = Local.timestamp_opt(1767225600, 0).unwrap();

    for id in 0..3 {
        let task = Task {
            id,
            created_at: now,
            original_command: format!("task_{id}"),
            command: format!("task_{id}"),
            path: PathBuf::from("/tmp"),
            envs: HashMap::new(),
            group: "default".to_string(),
            dependencies: vec![],
            priority: 0,
            label: None,
            status: TaskStatus::Queued { enqueued_at: now },
        };
        state.tasks.insert(id, task);
    }

    let mock_client = MockPueueClient {
        state: state.clone(),
    };
    let mut app = App::new(mock_client, Config::default());
    app.state = Some(state);

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend)?;

    // Select the last row (task 2)
    app.table_state.select(Some(2));
    app.update_current_task_id();
    assert_eq!(app.current_task_id, Some(2));

    // Remove the last task and re-sync selection
    if let Some(app_state) = app.state.as_mut() {
        app_state.tasks.remove(&2);
    }
    app.update_current_task_id();

    assert_eq!(
        app.table_state.selected(),
        Some(1),
        "Selection should move to the new last row"
    );
    assert_eq!(
        app.current_task_id,
        Some(1),
        "Selection should stay on the previous row after deletion"
    );

    // Ensure draw/sync doesn't reset to the first row
    terminal.draw(|f| app.draw(f))?;
    assert_eq!(app.table_state.selected(), Some(1));
    assert_eq!(app.current_task_id, Some(1));

    Ok(())
}

/// Test multi-select mode with 2 of 4 items selected
#[tokio::test]
async fn test_ui_snapshot_multiselect() -> Result<()> {
    // Set TZ to UTC for consistent snapshots across environments
    unsafe {
        std::env::set_var("TZ", "UTC");
    }

    let mut state = State::default();
    let now = Local.timestamp_opt(1767225600, 0).unwrap();

    // Create 4 tasks
    for i in 0..4 {
        let task = Task {
            id: i,
            created_at: now,
            original_command: format!("task_{}", i),
            command: format!("task_{}", i),
            path: PathBuf::from("/tmp"),
            envs: HashMap::new(),
            group: "default".to_string(),
            dependencies: vec![],
            priority: 0,
            label: None,
            status: TaskStatus::Queued { enqueued_at: now },
        };
        state.tasks.insert(i, task);
    }

    let mut task_ids: Vec<usize> = state.tasks.keys().cloned().collect();
    task_ids.sort();

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend)?;

    let jiff_now = jiff::Timestamp::from_second(now.timestamp()).unwrap();
    let mut table_state = TableState::default();
    table_state.select(Some(0));

    // Select tasks 0 and 2 (2 of 4)
    let mut selected_task_ids = HashSet::new();
    selected_task_ids.insert(0);
    selected_task_ids.insert(2);

    terminal.draw(|f| {
        let mut ui_state = ui::UiState {
            state: &Some(state),
            table_state: &mut table_state,
            task_ids: &task_ids,
            now: jiff_now,
            show_details: false,
            filter_text: "",
            input_mode: false,
            sort_mode: false,
            sort_field: SortField::default(),
            log_view: None,
            connection_error: None,
            error_modal: None,
            selected_task_ids: &selected_task_ids,
            help_mode: false,
            help_scroll_offset: 0,
            custom_commands: &BTreeMap::new(),
            config_path: None,
            columns: &Column::default_columns(),
            grouped: false,
            last_lines: &HashMap::new(),
        };
        ui::draw(f, &mut ui_state);
    })?;

    let ui = buffer_contents(terminal.backend().buffer());

    insta::assert_snapshot!(ui);

    Ok(())
}

/// Test select_all selects all visible tasks
#[tokio::test]
async fn test_select_all_selects_all_tasks() -> Result<()> {
    use crate::App;

    let mut state = State::default();
    let now = Local.timestamp_opt(1767225600, 0).unwrap();

    // Create 4 tasks
    for id in 0..4 {
        let task = Task {
            id,
            created_at: now,
            original_command: format!("task_{}", id),
            command: format!("task_{}", id),
            path: PathBuf::from("/tmp"),
            envs: HashMap::new(),
            group: "default".to_string(),
            dependencies: vec![],
            priority: 0,
            label: None,
            status: TaskStatus::Queued { enqueued_at: now },
        };
        state.tasks.insert(id, task);
    }

    let mock_client = MockPueueClient {
        state: state.clone(),
    };
    let mut app = App::new(mock_client, Config::default());
    app.state = Some(state);

    app.table_state.select(Some(0));
    app.update_current_task_id();
    assert!(app.selected_task_ids.is_empty());

    // Ctrl+A: select all
    app.select_all();
    assert_eq!(app.selected_task_ids.len(), 4);
    for id in 0..4 {
        assert!(
            app.selected_task_ids.contains(&id),
            "Task {} should be selected",
            id
        );
    }

    // Calling again still has all selected
    app.select_all();
    assert_eq!(app.selected_task_ids.len(), 4);

    Ok(())
}

/// Test select_all with filter only affects visible tasks
#[tokio::test]
async fn test_select_all_filtered_only_affects_visible() -> Result<()> {
    use crate::App;

    let mut state = State::default();
    let now = Local.timestamp_opt(1767225600, 0).unwrap();

    // Task 0: "sleep 60" running
    let task0 = Task {
        id: 0,
        created_at: now,
        original_command: "sleep 60".to_string(),
        command: "sleep 60".to_string(),
        path: PathBuf::from("/tmp"),
        envs: HashMap::new(),
        group: "default".to_string(),
        dependencies: vec![],
        priority: 0,
        label: None,
        status: TaskStatus::Running {
            enqueued_at: now,
            start: now,
        },
    };

    // Task 1: "echo hello" success
    let task1 = Task {
        id: 1,
        created_at: now,
        original_command: "echo hello".to_string(),
        command: "echo hello".to_string(),
        path: PathBuf::from("/tmp"),
        envs: HashMap::new(),
        group: "default".to_string(),
        dependencies: vec![],
        priority: 0,
        label: None,
        status: TaskStatus::Done {
            enqueued_at: now,
            start: now,
            end: now,
            result: TaskResult::Success,
        },
    };

    // Task 2: "sleep 10" running
    let task2 = Task {
        id: 2,
        created_at: now,
        original_command: "sleep 10".to_string(),
        command: "sleep 10".to_string(),
        path: PathBuf::from("/tmp"),
        envs: HashMap::new(),
        group: "default".to_string(),
        dependencies: vec![],
        priority: 0,
        label: None,
        status: TaskStatus::Running {
            enqueued_at: now,
            start: now,
        },
    };

    state.tasks.insert(0, task0);
    state.tasks.insert(1, task1);
    state.tasks.insert(2, task2);

    let mock_client = MockPueueClient {
        state: state.clone(),
    };
    let mut app = App::new(mock_client, Config::default());
    app.state = Some(state);

    // Filter to only show "Running" tasks (tasks 0 and 2)
    app.filter_text = "Running".to_string();

    app.table_state.select(Some(0));
    app.update_current_task_id();

    // Select all visible — should select only tasks 0 and 2
    app.select_all();
    assert_eq!(app.selected_task_ids.len(), 2);
    assert!(app.selected_task_ids.contains(&0));
    assert!(!app.selected_task_ids.contains(&1));
    assert!(app.selected_task_ids.contains(&2));

    Ok(())
}

// Custom command tests
use crate::exec::spawn_process;

/// Test that custom command runs in the specified directory
#[test]
fn test_custom_command_runs_in_correct_directory() {
    let temp_dir = tempfile::tempdir().unwrap();
    let marker_file = temp_dir.path().join("marker.txt");

    // Command that creates a file in the current directory
    let result = spawn_process(
        &["touch".to_string(), "marker.txt".to_string()],
        temp_dir.path(),
    );

    assert!(result.is_ok());
    assert!(
        marker_file.exists(),
        "Command should run in specified directory"
    );
}

/// Test that command arguments are passed correctly
#[test]
fn test_custom_command_passes_arguments() {
    let temp_dir = tempfile::tempdir().unwrap();
    let output_file = temp_dir.path().join("output.txt");

    // Write specific content to verify args were passed
    #[cfg(not(windows))]
    let cmd = vec![
        "sh".to_string(),
        "-c".to_string(),
        format!("echo 'hello world' > {}", output_file.display()),
    ];
    #[cfg(windows)]
    let cmd = vec![
        "cmd".to_string(),
        "/C".to_string(),
        format!("echo hello world > {}", output_file.display()),
    ];

    let result = spawn_process(&cmd, temp_dir.path());

    assert!(result.is_ok());
    let content = std::fs::read_to_string(&output_file).unwrap();
    assert_eq!(content.trim(), "hello world");
}

/// Test that command failure is reported
#[test]
fn test_custom_command_reports_failure() {
    let temp_dir = tempfile::tempdir().unwrap();

    #[cfg(not(windows))]
    let cmd = vec!["sh".to_string(), "-c".to_string(), "exit 42".to_string()];
    #[cfg(windows)]
    let cmd = vec![
        "cmd".to_string(),
        "/C".to_string(),
        "exit /b 42".to_string(),
    ];

    let result = spawn_process(&cmd, temp_dir.path());

    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("42"));
}

/// Test that pwd matches working directory in spawned command
#[test]
fn test_custom_command_pwd_matches_working_directory() {
    let temp_dir = tempfile::tempdir().unwrap();
    let output_file = temp_dir.path().join("pwd.txt");

    // On Unix, `pwd` prints the working directory; on Windows, `cd` does the same
    #[cfg(not(windows))]
    let cmd = vec![
        "sh".to_string(),
        "-c".to_string(),
        format!("pwd > {}", output_file.display()),
    ];
    #[cfg(windows)]
    let cmd = vec![
        "cmd".to_string(),
        "/C".to_string(),
        format!("cd > {}", output_file.display()),
    ];

    let result = spawn_process(&cmd, temp_dir.path());

    assert!(result.is_ok());
    let pwd = std::fs::read_to_string(&output_file).unwrap();
    // Canonicalize both to handle symlinks (e.g., /tmp -> /private/tmp on macOS)
    assert_eq!(
        std::fs::canonicalize(pwd.trim()).unwrap(),
        std::fs::canonicalize(temp_dir.path()).unwrap()
    );
}

// Help mode tests

/// Test help modal UI
#[tokio::test]
async fn test_ui_snapshot_help_mode() -> Result<()> {
    // Set TZ to UTC for consistent snapshots across environments
    unsafe {
        std::env::set_var("TZ", "UTC");
    }

    let (state, task_ids, mut terminal, jiff_now) = setup_test_ui().await?;
    let mut table_state = TableState::default();
    table_state.select(Some(0));

    // Create some custom commands for display
    let mut custom_commands = BTreeMap::new();
    custom_commands.insert(
        "lazygit".to_string(),
        crate::config::CustomCommand {
            key: "ctrl+g".to_string(),
            cmd: vec!["lazygit".to_string()],
        },
    );
    custom_commands.insert(
        "editor".to_string(),
        crate::config::CustomCommand {
            key: "alt+e".to_string(),
            cmd: vec!["nvim".to_string()],
        },
    );

    terminal.draw(|f| {
        let mut ui_state = ui::UiState {
            state: &Some(state),
            table_state: &mut table_state,
            task_ids: &task_ids,
            now: jiff_now,
            show_details: false,
            filter_text: "",
            input_mode: false,
            sort_mode: false,
            sort_field: SortField::default(),
            log_view: None,
            connection_error: None,
            error_modal: None,
            selected_task_ids: &HashSet::new(),
            help_mode: true,
            help_scroll_offset: 0,
            custom_commands: &custom_commands,
            config_path: Some(std::path::Path::new("/home/user/.config/pui/config.toml")),
            columns: &Column::default_columns(),
            grouped: false,
            last_lines: &HashMap::new(),
        };
        ui::draw(f, &mut ui_state);
    })?;

    let ui = buffer_contents(terminal.backend().buffer());

    insta::assert_snapshot!(ui);

    Ok(())
}

/// Test help modal UI scrolled to the bottom
#[tokio::test]
async fn test_ui_snapshot_help_mode_scrolled_bottom() -> Result<()> {
    // Set TZ to UTC for consistent snapshots across environments
    unsafe {
        std::env::set_var("TZ", "UTC");
    }

    let (state, task_ids, mut terminal, jiff_now) = setup_test_ui().await?;
    let mut table_state = TableState::default();
    table_state.select(Some(0));

    // Create some custom commands for display
    let mut custom_commands = BTreeMap::new();
    custom_commands.insert(
        "lazygit".to_string(),
        crate::config::CustomCommand {
            key: "ctrl+g".to_string(),
            cmd: vec!["lazygit".to_string()],
        },
    );
    custom_commands.insert(
        "editor".to_string(),
        crate::config::CustomCommand {
            key: "alt+e".to_string(),
            cmd: vec!["nvim".to_string()],
        },
    );

    let modal_area = ui::centered_rect(70, 80, Rect::new(0, 0, 80, 24));
    let content_height = modal_area.height.saturating_sub(2);
    let content_width = modal_area.width.saturating_sub(2).max(1);
    let line_count = ui::help_modal_line_count(
        &custom_commands,
        Some(std::path::Path::new("/home/user/.config/pui/config.toml")),
        content_width,
        content_height,
    );
    let max_offset = line_count.saturating_sub(content_height);

    terminal.draw(|f| {
        let mut ui_state = ui::UiState {
            state: &Some(state),
            table_state: &mut table_state,
            task_ids: &task_ids,
            now: jiff_now,
            show_details: false,
            filter_text: "",
            input_mode: false,
            sort_mode: false,
            sort_field: SortField::default(),
            log_view: None,
            connection_error: None,
            error_modal: None,
            selected_task_ids: &HashSet::new(),
            help_mode: true,
            help_scroll_offset: max_offset,
            custom_commands: &custom_commands,
            config_path: Some(std::path::Path::new("/home/user/.config/pui/config.toml")),
            columns: &Column::default_columns(),
            grouped: false,
            last_lines: &HashMap::new(),
        };
        ui::draw(f, &mut ui_state);
    })?;

    let ui = buffer_contents(terminal.backend().buffer());

    insta::assert_snapshot!(ui);

    Ok(())
}

/// Test find_matching_custom_command with simple key
#[tokio::test]
async fn test_find_matching_custom_command_simple_key() {
    use crate::App;
    use crate::config::{Config, CustomCommand};

    let mut config = Config::default();
    config.custom_commands.insert(
        "test".to_string(),
        CustomCommand {
            key: "g".to_string(),
            cmd: vec!["echo".to_string(), "test".to_string()],
        },
    );

    let mock_client = MockPueueClient::new();
    let app = App::new(mock_client, config);

    // Test matching key
    let key_event = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE);
    let result = app.find_matching_custom_command(&key_event);
    assert!(result.is_some());
    let (name, _) = result.unwrap();
    assert_eq!(name, "test");

    // Test non-matching key
    let key_event = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE);
    let result = app.find_matching_custom_command(&key_event);
    assert!(result.is_none());

    // Test with modifier when none expected - should not match
    let key_event = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL);
    let result = app.find_matching_custom_command(&key_event);
    assert!(result.is_none());
}

/// Test find_matching_custom_command with ctrl modifier
#[tokio::test]
async fn test_find_matching_custom_command_ctrl_key() {
    use crate::App;
    use crate::config::{Config, CustomCommand};

    let mut config = Config::default();
    config.custom_commands.insert(
        "test".to_string(),
        CustomCommand {
            key: "ctrl+g".to_string(),
            cmd: vec!["echo".to_string()],
        },
    );

    let mock_client = MockPueueClient::new();
    let app = App::new(mock_client, config);

    // Test matching key with ctrl
    let key_event = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL);
    let result = app.find_matching_custom_command(&key_event);
    assert!(result.is_some());

    // Test without modifier - should not match
    let key_event = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE);
    let result = app.find_matching_custom_command(&key_event);
    assert!(result.is_none());
}

/// Test find_matching_custom_command with alt modifier
#[tokio::test]
async fn test_find_matching_custom_command_alt_key() {
    use crate::App;
    use crate::config::{Config, CustomCommand};

    let mut config = Config::default();
    config.custom_commands.insert(
        "test".to_string(),
        CustomCommand {
            key: "alt+r".to_string(),
            cmd: vec!["echo".to_string()],
        },
    );

    let mock_client = MockPueueClient::new();
    let app = App::new(mock_client, config);

    // Test matching key with alt
    let key_event = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::ALT);
    let result = app.find_matching_custom_command(&key_event);
    assert!(result.is_some());
}

/// Test find_matching_custom_command with opt modifier (alias for alt)
#[tokio::test]
async fn test_find_matching_custom_command_opt_key() {
    use crate::App;
    use crate::config::{Config, CustomCommand};

    let mut config = Config::default();
    config.custom_commands.insert(
        "test".to_string(),
        CustomCommand {
            key: "opt+q".to_string(),
            cmd: vec!["echo".to_string()],
        },
    );

    let mock_client = MockPueueClient::new();
    let app = App::new(mock_client, config);

    // Test matching key with alt (opt is alias for alt)
    let key_event = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::ALT);
    let result = app.find_matching_custom_command(&key_event);
    assert!(result.is_some());
}

/// Test config command parsing with new single key format
#[test]
fn test_config_parse_with_modifiers() {
    let toml = r#"
[custom_commands]
lazygit = { key = "ctrl+g", cmd = ["lazygit"] }
editor = { key = "alt+e", cmd = ["nvim", "."] }
simple = { key = "t", cmd = ["echo", "test"] }
"#;
    let config: Config = toml::from_str(toml).unwrap();
    assert_eq!(config.custom_commands.len(), 3);

    let lazygit = config.custom_commands.get("lazygit").unwrap();
    assert_eq!(lazygit.key, "ctrl+g");

    let editor = config.custom_commands.get("editor").unwrap();
    assert_eq!(editor.key, "alt+e");

    let simple = config.custom_commands.get("simple").unwrap();
    assert_eq!(simple.key, "t");
}

#[test]
fn test_parse_args_filter() {
    let parse = |a: &[&str]| crate::parse_args(a.iter().map(|s| s.to_string()));
    let args = |a: &[&str]| parse(a).map(|args| args.filter);

    assert_eq!(args(&[]).unwrap(), None);
    assert_eq!(args(&["--filter", "wt3"]).unwrap().as_deref(), Some("wt3"));
    assert_eq!(args(&["-f", "app wt"]).unwrap().as_deref(), Some("app wt"));
    assert_eq!(args(&["--filter=wt3"]).unwrap().as_deref(), Some("wt3"));
    assert!(args(&["--filter"]).is_err());
    assert!(args(&["--nope"]).is_err());
    assert!(!parse(&["-f", "x"]).unwrap().sessions);
    assert!(parse(&["--sessions"]).unwrap().sessions);
}

#[tokio::test]
async fn test_startup_filter_acts_as_typed_filter() -> Result<()> {
    use crate::App;

    let state = queue_state();
    let config = Config {
        columns: QUEUE_COLUMNS.to_vec(),
        ..Config::default()
    };
    let mut app = App::new(
        MockPueueClient {
            state: state.clone(),
        },
        config,
    );
    app.state = Some(state);
    app.filter_text = crate::parse_args(["-f".to_string(), "wt3".to_string()])?
        .filter
        .unwrap();

    // Only the matching task is listed, and the footer shows the filter
    assert_eq!(app.get_filtered_task_ids(), vec![3]);
    let mut terminal = Terminal::new(TestBackend::new(170, 16))?;
    terminal.draw(|f| app.draw(f))?;
    let ui = buffer_contents(terminal.backend().buffer());
    assert!(ui.contains("Filter: wt3 (Esc to clear)"), "{ui}");

    // Esc clears it as usual
    let mut terminal = Terminal::new(TestBackend::new(170, 16))?;
    app.on_key_event(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut terminal,
    )
    .await?;
    assert_eq!(app.get_filtered_task_ids(), vec![0, 1, 2, 3, 4]);
    Ok(())
}

// ---- Grouped overview: state text, ordering, grouping ----

const NOW: i64 = 1767225600;

/// Three groups (one paused), with distinct start/enqueue times so the time column says something
fn overview_state() -> State {
    use pueue_lib::state::{Group, GroupStatus};
    unsafe {
        std::env::set_var("TZ", "UTC");
    }
    let at = |ago: i64| Local.timestamp_opt(NOW - ago, 0).unwrap();
    let task =
        |id: usize, group: &str, label: Option<&str>, priority: i32, status: TaskStatus| Task {
            id,
            created_at: at(600),
            original_command: "xcodebuild test".to_string(),
            command: "xcodebuild test -scheme App".to_string(),
            path: PathBuf::from(format!("/work/app-wt{id}")),
            envs: HashMap::new(),
            group: group.to_string(),
            dependencies: vec![],
            priority,
            label: label.map(str::to_string),
            status,
        };
    let mut state = State::default();
    for (name, status) in [
        ("xcode", GroupStatus::Running),
        ("research", GroupStatus::Paused),
        ("sim-main", GroupStatus::Running),
    ] {
        state.groups.insert(
            name.to_string(),
            Group {
                status,
                parallel_tasks: 1,
            },
        );
    }
    let tasks = [
        task(
            10,
            "xcode",
            Some("app-wt0 · ios:test"),
            0,
            TaskStatus::Running {
                enqueued_at: at(300),
                start: at(125),
            },
        ),
        task(
            11,
            "xcode",
            Some("app-wt1 · ios:build"),
            0,
            TaskStatus::Queued {
                enqueued_at: at(60),
            },
        ),
        task(
            12,
            "xcode",
            Some("app-wt2 · ios:test"),
            5,
            TaskStatus::Queued {
                enqueued_at: at(30),
            },
        ),
        task(
            13,
            "xcode",
            Some("held: behind app-wt0 · app-wt3 · ios:test"),
            0,
            TaskStatus::Stashed { enqueue_at: None },
        ),
        task(
            14,
            "xcode",
            Some("app-wt4 · ios:build"),
            0,
            TaskStatus::Done {
                enqueued_at: at(1000),
                start: at(900),
                end: at(800),
                result: TaskResult::Success,
            },
        ),
        task(
            15,
            "xcode",
            Some("app-wt5 · ios:test"),
            0,
            TaskStatus::Done {
                enqueued_at: at(1000),
                start: at(700),
                end: at(690),
                result: TaskResult::Failed(65),
            },
        ),
        task(
            20,
            "research",
            Some("retrain"),
            0,
            TaskStatus::Paused {
                enqueued_at: at(4000),
                start: at(3700),
            },
        ),
        task(
            21,
            "research",
            None,
            0,
            TaskStatus::Stashed { enqueue_at: None },
        ),
        task(
            30,
            "sim-main",
            Some("app-wt6 · ui:test"),
            0,
            TaskStatus::Running {
                enqueued_at: at(40),
                start: at(20),
            },
        ),
    ];
    for t in tasks {
        state.tasks.insert(t.id, t);
    }
    state
}

const OVERVIEW_COLUMNS: [Column; 7] = [
    Column::Id,
    Column::Group,
    Column::State,
    Column::Time,
    Column::Priority,
    Column::Label,
    Column::Command,
];

fn overview_order(state: &State, grouped: bool) -> Vec<usize> {
    let mut ids: Vec<usize> = state.tasks.keys().copied().collect();
    crate::queue::sort_task_ids(state, &mut ids, SortField::Id, grouped);
    ids
}

fn overview_last_lines() -> HashMap<usize, String> {
    HashMap::from([
        (10, "Compiling DayCardView.swift".to_string()),
        (
            30,
            "Test Case '-[UITests testLaunch]' passed (4.2 seconds)".to_string(),
        ),
        // Not running: never shown
        (14, "** BUILD SUCCEEDED **".to_string()),
    ])
}

/// Render the overview through ui::draw with the fixed `NOW`
fn render_overview(
    state: &State,
    grouped: bool,
    width: u16,
    height: u16,
    table_state: &mut TableState,
    terminal: Option<&mut Terminal<TestBackend>>,
) -> Result<String> {
    let mut own_terminal;
    let terminal = match terminal {
        Some(t) => t,
        None => {
            own_terminal = Terminal::new(TestBackend::new(width, height))?;
            &mut own_terminal
        }
    };
    let task_ids = overview_order(state, grouped);
    let last_lines = overview_last_lines();
    terminal.draw(|f| {
        let mut ui_state = ui::UiState {
            state: &Some(state.clone()),
            table_state,
            task_ids: &task_ids,
            now: jiff::Timestamp::from_second(NOW).unwrap(),
            show_details: false,
            filter_text: "",
            input_mode: false,
            sort_mode: false,
            sort_field: SortField::Id,
            log_view: None,
            connection_error: None,
            error_modal: None,
            selected_task_ids: &HashSet::new(),
            help_mode: false,
            help_scroll_offset: 0,
            custom_commands: &BTreeMap::new(),
            config_path: None,
            columns: &OVERVIEW_COLUMNS,
            grouped,
            last_lines: &last_lines,
        };
        ui::draw(f, &mut ui_state);
    })?;
    Ok(buffer_contents(terminal.backend().buffer()))
}

#[test]
fn test_state_text() {
    use crate::queue::state_text;
    let now = Local.timestamp_opt(NOW, 0).unwrap();
    let done = |result| TaskStatus::Done {
        enqueued_at: now,
        start: now,
        end: now,
        result,
    };
    let stashed = TaskStatus::Stashed { enqueue_at: None };

    let running = TaskStatus::Running {
        enqueued_at: now,
        start: now,
    };
    assert_eq!(state_text(&running, None, None), "building");
    let paused = TaskStatus::Paused {
        enqueued_at: now,
        start: now,
    };
    assert_eq!(state_text(&paused, None, None), "paused");
    let queued = TaskStatus::Queued { enqueued_at: now };
    assert_eq!(state_text(&queued, None, Some(3)), "queued #3");
    assert_eq!(state_text(&stashed, None, None), "held");
    assert_eq!(
        state_text(&stashed, Some("app-wt3 · ios:test"), None),
        "held"
    );
    assert_eq!(
        state_text(
            &stashed,
            Some("held: behind app-wt0 · app-wt3 · ios:test"),
            None
        ),
        "held: app-wt0"
    );
    assert_eq!(state_text(&done(TaskResult::Success), None, None), "ok");
    assert_eq!(
        state_text(&done(TaskResult::Failed(65)), None, None),
        "failed"
    );
    assert_eq!(state_text(&done(TaskResult::Errored), None, None), "failed");
    assert_eq!(state_text(&done(TaskResult::Killed), None, None), "killed");
    let locked = TaskStatus::Locked {
        previous_status: Box::new(stashed.clone()),
    };
    assert_eq!(state_text(&locked, None, None), "locked");
}

#[test]
fn test_queue_positions_follow_run_order_per_group() {
    let positions = crate::queue::queue_positions(&overview_state());
    // Priority 5 runs before the older priority 0 task
    assert_eq!(positions.get(&12), Some(&1));
    assert_eq!(positions.get(&11), Some(&2));
    assert_eq!(positions.len(), 2);
}

#[test]
fn test_grouped_order_running_queued_held_done() {
    let state = overview_state();
    // Groups alphabetically; within each: running/paused, queued in run order, held, done
    assert_eq!(
        overview_order(&state, true),
        vec![20, 21, 30, 10, 12, 11, 13, 14, 15]
    );
    // The flat table keeps sorting by id
    assert_eq!(
        overview_order(&state, false),
        vec![10, 11, 12, 13, 14, 15, 20, 21, 30]
    );
}

#[test]
fn test_time_and_counts() {
    use crate::queue::{Counts, counts, time_secs};
    let state = overview_state();
    let now = jiff::Timestamp::from_second(NOW).unwrap();
    let time = |id| time_secs(&state.tasks[&id], &now);
    assert_eq!(time(10), Some(125)); // runtime
    assert_eq!(time(11), Some(60)); // wait so far
    assert_eq!(time(13), Some(600)); // held since created
    assert_eq!(time(14), Some(100)); // duration
    assert_eq!(time(20), Some(3700)); // paused: runtime
    assert_eq!(ui::format_secs(3700), "1h 1m");

    assert_eq!(
        counts(&state),
        Counts {
            running: 2,
            queued: 2,
            held: 2,
            failed: 1,
        }
    );
}

#[test]
fn test_last_output_line_is_cleaned() {
    use crate::queue::last_output_line;
    assert_eq!(
        last_output_line(b"one\n\x1b[32mtwo\x1b[0m\n\n  \n"),
        Some("two".to_string())
    );
    // \r progress redraws: keep the latest
    assert_eq!(
        last_output_line(b"build\nprogress 10%\rprogress 90%\r"),
        Some("progress 90%".to_string())
    );
    assert_eq!(last_output_line(b"\n \n"), None);
    assert_eq!(
        last_output_line(b"a.swift:3:\tlet x\x07 = 1\n"),
        Some("a.swift:3:    let x = 1".to_string())
    );
    assert_eq!(
        last_output_line("caf\u{e9} \u{2713}\n".as_bytes()),
        Some("caf\u{e9} \u{2713}".to_string())
    );
}

#[tokio::test]
async fn test_ui_snapshot_grouped_overview() -> Result<()> {
    let state = overview_state();
    let mut table_state = TableState::default();
    table_state.select(Some(0));
    insta::assert_snapshot!(render_overview(
        &state,
        true,
        150,
        26,
        &mut table_state,
        None
    )?);
    Ok(())
}

#[tokio::test]
async fn test_ui_snapshot_grouped_overview_scrolled() -> Result<()> {
    let state = overview_state();
    let mut terminal = Terminal::new(TestBackend::new(150, 14))?;
    let mut table_state = TableState::default();

    // Select the last task, so the table scrolls down
    table_state.select(Some(8));
    render_overview(&state, true, 150, 14, &mut table_state, Some(&mut terminal))?;
    assert!(table_state.offset() > 0);

    // Move up to the first task of the sim-main group: its header scrolls into view too
    table_state.select(Some(2));
    let ui = render_overview(&state, true, 150, 14, &mut table_state, Some(&mut terminal))?;
    let first_row = ui.lines().nth(6).unwrap_or_default();
    assert!(
        first_row.contains("sim-main  (1 parallel, running)"),
        "header above the selected task is shown: {first_row}"
    );
    // The app's selection is still the task index
    assert_eq!(table_state.selected(), Some(2));
    insta::assert_snapshot!(ui);
    Ok(())
}

#[tokio::test]
async fn test_view_toggle_key() -> Result<()> {
    use crate::App;
    use crate::config::View;

    let state = overview_state();
    let config = Config {
        columns: OVERVIEW_COLUMNS.to_vec(),
        view: View::Groups,
        ..Config::default()
    };
    let mut app = App::new(
        MockPueueClient {
            state: state.clone(),
        },
        config,
    );
    app.state = Some(state);
    assert!(app.grouped);
    assert_eq!(app.get_filtered_task_ids()[..3], [20, 21, 30]);

    let mut terminal = Terminal::new(TestBackend::new(150, 26))?;
    app.on_key_event(
        KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
        &mut terminal,
    )
    .await?;
    assert!(!app.grouped);
    assert_eq!(app.get_filtered_task_ids()[..3], [10, 11, 12]);
    Ok(())
}

#[tokio::test]
async fn test_tab_switches_between_queue_and_sessions() -> Result<()> {
    use crate::App;

    let config: Config = toml::from_str(
        r#"
[sessions]
cmd = ["echo", '{"columns": [{"title": "Session"}], "rows": [{"id": "a", "cells": ["Alpha"], "open": {"log": 0}}]}']
"#,
    )?;
    let mut app = App::new(MockPueueClient::new(), config);
    app.state = Some(MockPueueClient::new().state);
    let mut terminal = Terminal::new(TestBackend::new(100, 20))?;
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);

    app.on_key_event(press(KeyCode::Tab), &mut terminal).await?;
    assert!(app.showing_sessions);
    let update = app.sessions.as_mut().unwrap().next_update().await;
    app.sessions.as_mut().unwrap().on_update(update);
    terminal.draw(|f| app.draw(f))?;
    let ui = buffer_contents(terminal.backend().buffer());
    assert!(ui.contains("Alpha") && !ui.contains("sleep 60"), "{ui}");

    // A job's log opens over the sessions view, and closing it returns there
    app.on_key_event(press(KeyCode::Enter), &mut terminal)
        .await?;
    assert!(matches!(app.app_mode, crate::AppMode::Log(_)));
    app.app_mode = crate::AppMode::Normal;
    app.on_key_event(press(KeyCode::Tab), &mut terminal).await?;
    terminal.draw(|f| app.draw(f))?;
    let ui = buffer_contents(terminal.backend().buffer());
    assert!(ui.contains("sleep 60"), "{ui}");

    // Without a [sessions] command, Tab does nothing
    let mut app = App::new(MockPueueClient::new(), Config::default());
    app.on_key_event(press(KeyCode::Tab), &mut terminal).await?;
    assert!(!app.showing_sessions);
    Ok(())
}
