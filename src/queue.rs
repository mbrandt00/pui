//! Queue overview logic: run order, queue positions, readable states and times.
//! Pure functions over pueue's `State`, shared by the app and the UI.

use crate::SortField;
use pueue_lib::state::State;
use pueue_lib::task::{Task, TaskResult, TaskStatus};
use std::cmp::Ordering;
use std::collections::HashMap;

/// Label prefix of tasks stashed until another worktree's jobs are done
const HELD_BEHIND_PREFIX: &str = "held: behind ";

/// Order of states within a group: running, paused, queued, held, locked, done
fn state_rank(status: &TaskStatus) -> u8 {
    match status {
        TaskStatus::Running { .. } => 0,
        TaskStatus::Paused { .. } => 1,
        TaskStatus::Queued { .. } => 2,
        TaskStatus::Stashed { .. } => 3,
        TaskStatus::Locked { .. } => 4,
        TaskStatus::Done { .. } => 5,
    }
}

/// Pueue's run order for queued tasks: highest priority first, then lowest id
fn run_order(a: usize, ta: &Task, b: usize, tb: &Task) -> Ordering {
    tb.priority.cmp(&ta.priority).then_with(|| a.cmp(&b))
}

/// Compare two tasks by a sort field (the table's sort order)
fn field_order(a: usize, ta: &Task, b: usize, tb: &Task, sort_field: SortField) -> Ordering {
    match sort_field {
        SortField::Id => a.cmp(&b),
        SortField::Status => {
            let sa = crate::ui::status_display(&ta.status);
            let sb = crate::ui::status_display(&tb.status);
            sa.cmp(&sb).then_with(|| a.cmp(&b))
        }
        SortField::Command => ta.command.cmp(&tb.command).then_with(|| a.cmp(&b)),
        SortField::Path => ta.path.cmp(&tb.path).then_with(|| a.cmp(&b)),
        // Within a group, list tasks in the order pueue will run them
        SortField::Group => ta
            .group
            .cmp(&tb.group)
            .then_with(|| run_order(a, ta, b, tb)),
        SortField::Label => ta.label.cmp(&tb.label).then_with(|| a.cmp(&b)),
        // Highest priority first, as pueue starts those first
        SortField::Priority => run_order(a, ta, b, tb),
    }
}

/// Sort task ids for display. In the grouped view tasks are kept together by group;
/// within a group the default (id) order becomes running, queued in run order, held, done.
pub fn sort_task_ids(state: &State, ids: &mut [usize], sort_field: SortField, grouped: bool) {
    ids.sort_by(|&a, &b| match (state.tasks.get(&a), state.tasks.get(&b)) {
        (Some(ta), Some(tb)) if grouped => ta.group.cmp(&tb.group).then_with(|| {
            if sort_field == SortField::Id {
                state_rank(&ta.status)
                    .cmp(&state_rank(&tb.status))
                    .then_with(|| run_order(a, ta, b, tb))
            } else {
                field_order(a, ta, b, tb, sort_field)
            }
        }),
        (Some(ta), Some(tb)) => field_order(a, ta, b, tb, sort_field),
        _ => a.cmp(&b),
    });
}

/// 1-based position of each queued task in its group's queue
pub fn queue_positions(state: &State) -> HashMap<usize, usize> {
    let mut by_group: HashMap<&str, Vec<(usize, &Task)>> = HashMap::new();
    for (id, task) in &state.tasks {
        if matches!(task.status, TaskStatus::Queued { .. }) {
            by_group
                .entry(task.group.as_str())
                .or_default()
                .push((*id, task));
        }
    }
    let mut positions = HashMap::new();
    for queued in by_group.values_mut() {
        queued.sort_by(|(a, ta), (b, tb)| run_order(*a, ta, *b, tb));
        for (position, (id, _)) in queued.iter().enumerate() {
            positions.insert(*id, position + 1);
        }
    }
    positions
}

/// Readable state: building, queued #N, held (or held: <worktree>), paused, locked, ok, failed, killed
pub fn state_text(
    status: &TaskStatus,
    label: Option<&str>,
    queue_position: Option<usize>,
) -> String {
    match status {
        TaskStatus::Running { .. } => "building".to_string(),
        TaskStatus::Paused { .. } => "paused".to_string(),
        TaskStatus::Queued { .. } => match queue_position {
            Some(position) => format!("queued #{position}"),
            None => "queued".to_string(),
        },
        TaskStatus::Stashed { .. } => {
            match label.and_then(|l| l.strip_prefix(HELD_BEHIND_PREFIX)) {
                // "held: behind <worktree> · <label>" -> "held: <worktree>"
                Some(rest) => format!("held: {}", rest.split(" · ").next().unwrap_or(rest).trim()),
                None => "held".to_string(),
            }
        }
        TaskStatus::Locked { .. } => "locked".to_string(),
        TaskStatus::Done { result, .. } => match result {
            TaskResult::Success => "ok".to_string(),
            TaskResult::Killed => "killed".to_string(),
            _ => "failed".to_string(),
        },
    }
}

/// Seconds for the time column: runtime while running or paused, wait so far while
/// queued or held, total duration once done
pub fn time_secs(task: &Task, now: &jiff::Timestamp) -> Option<i64> {
    let now = now.as_second();
    match &task.status {
        TaskStatus::Running { start, .. } | TaskStatus::Paused { start, .. } => {
            Some(now - start.timestamp())
        }
        TaskStatus::Queued { enqueued_at } => Some(now - enqueued_at.timestamp()),
        TaskStatus::Stashed { .. } => Some(now - task.created_at.timestamp()),
        TaskStatus::Locked { .. } => None,
        TaskStatus::Done { start, end, .. } => Some(end.timestamp() - start.timestamp()),
    }
}

/// Task counts for the footer
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub running: usize,
    pub queued: usize,
    pub held: usize,
    pub failed: usize,
}

pub fn counts(state: &State) -> Counts {
    let mut counts = Counts::default();
    for task in state.tasks.values() {
        match &task.status {
            TaskStatus::Running { .. } => counts.running += 1,
            TaskStatus::Queued { .. } => counts.queued += 1,
            TaskStatus::Stashed { .. } => counts.held += 1,
            TaskStatus::Done { result, .. } if *result != TaskResult::Success => counts.failed += 1,
            _ => {}
        }
    }
    counts
}

/// Last non-blank line of a log tail, with ANSI escapes and \r progress redraws removed
pub fn last_output_line(tail: &[u8]) -> Option<String> {
    let text = strip_ansi(&String::from_utf8_lossy(tail));
    text.split(['\n', '\r'])
        .rfind(|line| !line.trim().is_empty())
        .map(|line| {
            // Tabs and other control characters would garble a one-line cell
            line.trim_end()
                .replace('\t', "    ")
                .chars()
                .filter(|c| !c.is_control())
                .collect()
        })
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            // CSI: ESC [ ... final byte in @..=~
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // OSC: ESC ] ... terminated by BEL or ESC \
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Last output line of a task from its pueue log file (reads only the end of the file)
pub fn read_last_output_line(log_path: &std::path::Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL_BYTES: u64 = 8192;

    let mut file = std::fs::File::open(log_path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))
        .ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    last_output_line(&tail)
}
