//! Sessions view: rows supplied as JSON by the command in `[sessions]`, so what a session is
//! (Claude, tmux, git) stays out of pui. The view owns its rows, cursor and refresh, and tells the
//! app what a key asked for.

use anyhow::{Context, Result, anyhow, bail};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{
        Block, Borders, Cell, Clear, Paragraph, Row, Scrollbar, ScrollbarOrientation,
        ScrollbarState, Table, TableState, Wrap,
    },
};
use serde::Deserialize;
use std::process::Stdio;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// A feed that hangs (an unreachable host) is stopped after this long
const FEED_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Deserialize, Clone)]
pub struct SessionsConfig {
    /// Command that prints a `Feed` as JSON
    pub cmd: Vec<String>,
    /// Seconds between two runs of the command
    #[serde(default = "default_interval")]
    pub interval: u64,
}

fn default_interval() -> u64 {
    3
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct Feed {
    pub columns: Vec<FeedColumn>,
    pub rows: Vec<FeedRow>,
    /// Footer text
    #[serde(default)]
    pub summary: String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct FeedColumn {
    pub title: String,
    /// Fixed width; without one the column shares the space left, by `fill`
    pub width: Option<u16>,
    #[serde(default = "default_fill")]
    pub fill: u16,
}

fn default_fill() -> u16 {
    1
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct FeedRow {
    /// Stable across refreshes: the cursor follows it
    pub id: String,
    pub cells: Vec<String>,
    #[serde(default)]
    pub color: RowColor,
    /// A section title: its first cell is drawn across the table and the cursor skips it
    #[serde(default)]
    pub heading: bool,
    /// Digit that opens this row directly
    pub key: Option<char>,
    /// Text for `d`
    #[serde(default)]
    pub details: String,
    /// What Enter does
    pub open: Option<Open>,
}

#[derive(Debug, Deserialize, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RowColor {
    #[default]
    Plain,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Grey,
}

impl RowColor {
    fn color(self) -> Color {
        match self {
            RowColor::Plain => Color::Reset,
            RowColor::Red => Color::Red,
            RowColor::Green => Color::Green,
            RowColor::Yellow => Color::Yellow,
            RowColor::Blue => Color::Blue,
            RowColor::Magenta => Color::Magenta,
            RowColor::Grey => Color::DarkGray,
        }
    }
}

#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
#[serde(untagged)]
pub enum Open {
    /// Show this pueue task's log
    Log { log: usize },
    /// Run a command, then return here or quit pui
    Run {
        run: Vec<String>,
        #[serde(default)]
        quit: bool,
    },
}

/// What a key asks the app to do
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Quit,
    ShowQueue,
    Open(Open),
}

/// Runs the feed command again and again until dropped
#[derive(Debug)]
struct Poller {
    updates: mpsc::Receiver<Result<Feed>>,
    task: JoinHandle<()>,
}

impl Poller {
    fn start(config: &SessionsConfig) -> Self {
        let (sender, updates) = mpsc::channel(1);
        let config = config.clone();
        let task = tokio::spawn(async move {
            while sender.send(fetch(&config.cmd).await).await.is_ok() {
                tokio::time::sleep(Duration::from_secs(config.interval)).await;
            }
        });
        Self { updates, task }
    }
}

impl Drop for Poller {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn fetch(cmd: &[String]) -> Result<Feed> {
    let (program, args) = cmd.split_first().context("[sessions] cmd is empty")?;
    let run = tokio::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(FEED_TIMEOUT, run)
        .await
        .map_err(|_| anyhow!("no answer after {}s", FEED_TIMEOUT.as_secs()))?
        .with_context(|| format!("can't run {program}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.lines().rfind(|line| !line.trim().is_empty());
        bail!("{}", reason.unwrap_or("the command failed"));
    }
    serde_json::from_slice(&output.stdout).context("unreadable rows")
}

#[derive(Debug)]
pub struct SessionsView {
    config: SessionsConfig,
    poller: Option<Poller>,
    feed: Option<Feed>,
    error: Option<String>,
    /// Row under the cursor, by id and by place (for when that id is gone)
    selected: Option<String>,
    last_index: usize,
    table_state: TableState,
    show_details: bool,
    show_help: bool,
}

impl SessionsView {
    pub fn new(config: SessionsConfig) -> Self {
        Self {
            config,
            poller: None,
            feed: None,
            error: None,
            selected: None,
            last_index: 0,
            table_state: TableState::default(),
            show_details: false,
            show_help: false,
        }
    }

    /// Start refreshing (when shown, or at once on `r`)
    pub fn start(&mut self) {
        self.poller = Some(Poller::start(&self.config));
    }

    /// Stop refreshing (when hidden)
    pub fn stop(&mut self) {
        self.poller = None;
    }

    /// The next refresh; never resolves while stopped. Safe to drop between polls.
    pub async fn next_update(&mut self) -> Result<Feed> {
        match &mut self.poller {
            Some(poller) => match poller.updates.recv().await {
                Some(update) => update,
                None => std::future::pending().await,
            },
            None => std::future::pending().await,
        }
    }

    /// Take in a refresh. A failed one keeps the rows already shown.
    pub fn on_update(&mut self, update: Result<Feed>) {
        match update {
            Ok(feed) => {
                self.feed = Some(feed);
                self.error = None;
                self.settle_cursor();
            }
            Err(e) => self.error = Some(format!("Sessions not refreshed: {e:#}")),
        }
    }

    fn rows(&self) -> &[FeedRow] {
        self.feed.as_ref().map_or(&[], |feed| &feed.rows)
    }

    /// Row numbers the cursor can stand on
    fn stops(&self) -> Vec<usize> {
        let rows = self.rows().iter().enumerate();
        rows.filter(|(_, row)| !row.heading)
            .map(|(i, _)| i)
            .collect()
    }

    fn cursor(&self) -> Option<usize> {
        let id = self.selected.as_ref()?;
        self.rows().iter().position(|row| &row.id == id)
    }

    fn current(&self) -> Option<&FeedRow> {
        self.rows().get(self.cursor()?)
    }

    fn select(&mut self, index: usize) {
        self.selected = self.rows().get(index).map(|row| row.id.clone());
        self.last_index = index;
        self.table_state.select(Some(index));
    }

    /// Keep the cursor on its row wherever it moved to, or near its old place if the row is gone
    fn settle_cursor(&mut self) {
        let stops = self.stops();
        let near = || {
            let after = stops.iter().find(|&&i| i >= self.last_index);
            after.or(stops.last()).copied()
        };
        match self.cursor().or_else(near) {
            Some(index) => self.select(index),
            None => {
                self.selected = None;
                self.table_state.select(None);
            }
        }
    }

    /// Move by rows, skipping headings. Single steps wrap around, as in the queue; longer ones stop
    /// at the ends.
    fn step(&mut self, by: isize) {
        let stops = self.stops();
        if stops.is_empty() {
            return;
        }
        let at = self
            .cursor()
            .and_then(|c| stops.iter().position(|&i| i == c));
        let last = stops.len() as isize - 1;
        let to = at.map_or(0, |at| at as isize + by);
        let to = if by.abs() == 1 {
            to.rem_euclid(last + 1)
        } else {
            to.clamp(0, last)
        };
        self.select(stops[to as usize]);
    }

    fn open(&self, row: Option<&FeedRow>) -> Action {
        row.and_then(|row| row.open.clone())
            .map_or(Action::None, Action::Open)
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.show_help {
            match key.code {
                KeyCode::Char('q') => return Action::Quit,
                KeyCode::Esc | KeyCode::Char('?') => self.show_help = false,
                _ => {}
            }
            return Action::None;
        }
        match key.code {
            KeyCode::Char('q') => return Action::Quit,
            KeyCode::Esc => self.show_details = false,
            KeyCode::Tab => return Action::ShowQueue,
            KeyCode::Enter => return self.open(self.current()),
            KeyCode::Char('d') if ctrl => self.step(5),
            KeyCode::Char('u') if ctrl => self.step(-5),
            KeyCode::PageDown => self.step(10),
            KeyCode::PageUp => self.step(-10),
            KeyCode::Char('j') | KeyCode::Down => self.step(1),
            KeyCode::Char('k') | KeyCode::Up => self.step(-1),
            KeyCode::Char('g') | KeyCode::Home => self.step(-(self.rows().len() as isize) - 1),
            KeyCode::Char('G') | KeyCode::End => self.step(self.rows().len() as isize + 1),
            KeyCode::Char('d') => self.show_details = !self.show_details,
            KeyCode::Char('r') => self.start(),
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char(c) if c.is_ascii_digit() => {
                return self.open(self.rows().iter().find(|row| row.key == Some(c)));
            }
            _ => {}
        }
        Action::None
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        let [title, body, footer] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(0),
            Constraint::Length(3),
        ])
        .margin(1)
        .areas(frame.area());

        let bordered = |title: &'static str| Block::default().borders(Borders::ALL).title(title);
        let keys = "Enter: Open | d: Details | 1-9: Go to tab | r: Refresh | Tab: Queue | ?: Help";
        frame.render_widget(
            Paragraph::new(keys).block(bordered(" Pui - Sessions ")),
            title,
        );

        match self.feed.take() {
            Some(feed) => {
                self.draw_rows(frame, body, &feed);
                self.feed = Some(feed);
            }
            None => frame.render_widget(
                Paragraph::new("Loading sessions...").block(bordered(" Sessions ")),
                body,
            ),
        }

        let status = match (&self.error, &self.feed) {
            (Some(error), _) => Line::from(error.as_str()).style(Style::default().fg(Color::Red)),
            (None, Some(feed)) => Line::from(feed.summary.as_str()),
            (None, None) => Line::default(),
        };
        frame.render_widget(
            Paragraph::new(status).block(Block::default().borders(Borders::ALL)),
            footer,
        );

        if self.show_details {
            let text = self.current().map_or("", |row| row.details.as_str());
            popup(frame, " Details (d or Esc to close) ", text);
        }
        if self.show_help {
            popup(frame, " Key Bindings (? or Esc to close) ", HELP);
        }
    }

    fn draw_rows(&mut self, frame: &mut Frame, area: Rect, feed: &Feed) {
        let widths = feed.columns.iter().map(|column| match column.width {
            Some(width) => Constraint::Length(width),
            None => Constraint::Fill(column.fill),
        });
        let rows = feed.rows.iter().map(|row| {
            if row.heading {
                return Row::new(Vec::<Cell>::new()); // drawn over the table below
            }
            Row::new(row.cells.iter().map(|cell| Cell::from(cell.as_str())))
                .style(Style::default().fg(row.color.color()))
        });
        let header = Row::new(feed.columns.iter().map(|column| column.title.as_str())).style(
            Style::default()
                .add_modifier(Modifier::BOLD)
                .fg(Color::Cyan),
        );
        let table = Table::new(rows, widths)
            .header(header)
            .block(Block::default().borders(Borders::ALL).title(" Sessions "))
            // The theme's soft surface, as in the task table (ui.rs says why)
            .row_highlight_style(
                Style::default()
                    .add_modifier(Modifier::BOLD)
                    .bg(Color::Indexed(236)),
            )
            .highlight_symbol(">> ");
        frame.render_stateful_widget(table, area, &mut self.table_state);

        let inner = area.inner(Margin::new(1, 1));
        let visible = inner.height.saturating_sub(1) as usize; // less the column header
        let shown = feed.rows.iter().skip(self.table_state.offset());
        for (y, row) in shown.take(visible).enumerate() {
            if row.heading {
                let text = row.cells.first().map_or("", String::as_str);
                let line = Line::from(text).style(Style::default().fg(row.color.color()));
                let area = Rect::new(inner.x, inner.y + 1 + y as u16, inner.width, 1);
                frame.render_widget(Paragraph::new(line), area);
            }
        }
        if feed.rows.len() > visible {
            let mut state = ScrollbarState::new(feed.rows.len())
                .viewport_content_length(visible)
                .position(self.table_state.selected().unwrap_or(0));
            let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(Some("↑"))
                .end_symbol(Some("↓"));
            frame.render_stateful_widget(bar, area, &mut state);
        }
    }
}

const HELP: &str = "\
j/k, arrows     Move
g/G             First/last row
Ctrl+d/Ctrl+u   Move 5 rows
Enter           Go to the session, or open the job's log
1-9             Go to the session in that tab
d               Details: size, reviews, context, agents
r               Refresh now
Tab             The pueue queue
q               Quit";

fn popup(frame: &mut Frame, title: &str, text: &str) {
    let area = crate::ui::centered_rect(70, 70, frame.area());
    frame.render_widget(Clear, area);
    let block = Block::default().borders(Borders::ALL).title(title);
    let text = Paragraph::new(text).block(block).wrap(Wrap { trim: false });
    frame.render_widget(text, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    const FEED: &str = r#"{
        "summary": "2 working",
        "columns": [{"title": "State", "width": 10}, {"title": "Session"}],
        "rows": [
            {"id": "a", "key": "4", "cells": ["your turn", "Alpha"], "color": "yellow",
             "details": "1,900 lines", "open": {"run": ["tmux", "switch-client"], "quit": true}},
            {"id": "a/job", "cells": ["", "└ ci"], "open": {"log": 7}},
            {"id": "h", "heading": true, "cells": ["── jobs with no open session ──"]},
            {"id": "b", "cells": ["running", "Overnight"]}
        ]}"#;

    fn view() -> SessionsView {
        let mut view = SessionsView::new(SessionsConfig {
            cmd: vec![],
            interval: 3,
        });
        view.on_update(Ok(serde_json::from_str(FEED).unwrap()));
        view
    }

    fn press(view: &mut SessionsView, code: KeyCode) -> Action {
        view.on_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn screen(view: &mut SessionsView) -> String {
        let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
        terminal.draw(|frame| view.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let width = buffer.area.width as usize;
        let cells: Vec<&str> = buffer.content.iter().map(|cell| cell.symbol()).collect();
        cells.chunks(width).map(|row| row.concat() + "\n").collect()
    }

    #[test]
    fn cursor_skips_headings_and_wraps() {
        let mut view = view();
        let mut visited = vec![view.selected.clone().unwrap()];
        for _ in 0..3 {
            press(&mut view, KeyCode::Char('j'));
            visited.push(view.selected.clone().unwrap());
        }
        assert_eq!(visited, ["a", "a/job", "b", "a"]);
        press(&mut view, KeyCode::Char('k'));
        assert_eq!(view.selected.as_deref(), Some("b"));
        press(&mut view, KeyCode::Char('g'));
        assert_eq!(view.selected.as_deref(), Some("a"));
        press(&mut view, KeyCode::Char('G'));
        assert_eq!(view.selected.as_deref(), Some("b"));
    }

    #[test]
    fn cursor_follows_its_row_and_stays_near_when_it_goes() {
        let mut view = view();
        press(&mut view, KeyCode::Char('j')); // a/job
        let mut feed: Feed = serde_json::from_str(FEED).unwrap();
        feed.rows.rotate_right(1);
        view.on_update(Ok(feed.clone()));
        assert_eq!(view.selected.as_deref(), Some("a/job"));
        // The job ends: the next row that can hold the cursor takes it, not the heading
        feed.rows.retain(|row| row.id != "a/job");
        feed.rows.rotate_left(1);
        view.on_update(Ok(feed));
        assert_eq!(view.selected.as_deref(), Some("b"));
        view.on_update(Ok(Feed::default()));
        assert_eq!(press(&mut view, KeyCode::Enter), Action::None);
        press(&mut view, KeyCode::Char('j'));
        screen(&mut view);
    }

    #[test]
    fn enter_and_digits_open_rows() {
        let mut view = view();
        let session = Action::Open(Open::Run {
            run: vec!["tmux".into(), "switch-client".into()],
            quit: true,
        });
        assert_eq!(press(&mut view, KeyCode::Enter), session);
        press(&mut view, KeyCode::Char('j'));
        assert_eq!(
            press(&mut view, KeyCode::Enter),
            Action::Open(Open::Log { log: 7 })
        );
        assert_eq!(press(&mut view, KeyCode::Char('4')), session);
        assert_eq!(press(&mut view, KeyCode::Char('5')), Action::None);
        assert_eq!(press(&mut view, KeyCode::Tab), Action::ShowQueue);
    }

    #[test]
    fn draws_rows_headings_and_details() {
        let mut view = view();
        let shown = screen(&mut view);
        assert!(shown.contains(">> your turn  Alpha"), "{shown}");
        assert!(
            shown.contains("│── jobs with no open session ──"),
            "{shown}"
        );
        assert!(shown.contains("2 working"), "{shown}");
        press(&mut view, KeyCode::Char('d'));
        let shown = screen(&mut view);
        assert!(shown.contains("1,900 lines"), "{shown}");
    }

    #[tokio::test]
    async fn a_failed_refresh_keeps_the_rows_and_says_why() {
        let mut view = view();
        view.config.cmd = ["sh", "-c", "echo 'no tmux here' >&2; exit 3"]
            .map(String::from)
            .to_vec();
        view.start();
        let update = view.next_update().await;
        view.on_update(update);
        let shown = screen(&mut view);
        assert!(shown.contains("Alpha"), "{shown}");
        assert!(shown.contains("not refreshed: no tmux here"), "{shown}");

        view.config.cmd = ["echo", FEED].map(String::from).to_vec();
        view.start();
        let update = view.next_update().await;
        view.on_update(update);
        assert!(!screen(&mut view).contains("not refreshed"));
    }
}
