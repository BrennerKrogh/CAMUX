//! The tracker menu: one day's active time, what it went on, and a timeline
//! of recaps and messages.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use eframe::egui::{
    self, Align, Color32, Id, Label, Layout, Rect, RichText, Sense, Ui, pos2, text::LayoutJob,
    vec2,
};

use super::report::{self, Report};
use super::store::{Agent, Record, Tasks};
use super::{Recurring, Tracker, clock};
use crate::github::PullRequest;
use crate::inkling::Inkling;
use crate::theme::Palette;

pub const MIN_WIDTH: f32 = 260.0;
pub const DEFAULT_WIDTH: f32 = 380.0;
pub const MAX_WIDTH: f32 = 720.0;

const VALUE_SIZE: f32 = 18.0;
const TEXT_SIZE: f32 = 12.0;
const SMALL_SIZE: f32 = 11.0;
const HOURS_HEIGHT: f32 = 34.0;
/// Work rows shown before the rest fold away.
const WORK_ROWS: usize = 5;
/// Entries listed in an open group before the rest are counted instead.
const GROUP_ROWS: usize = 40;

/// Which day is shown, and what was worked out for it.
#[derive(Default)]
pub struct PanelState {
    /// A past day; `None` follows today.
    day: Option<i64>,
    cache: Option<Cached>,
    /// Entries opened to their full text.
    expanded: HashSet<u64>,
    /// The task being renamed, and the name as typed so far.
    renaming: Option<(u32, String)>,
    /// Each day's summary, as far as it has got.
    reports: HashMap<i64, ReportState>,
}

enum ReportState {
    /// No report on disk as of this [`report::saved_version`].
    Missing(u64),
    Running(report::Running),
    Ready(Report),
    Failed(String),
}

struct Cached {
    day: i64,
    version: u64,
    view: DayView,
    recurring: Vec<Recurring>,
}

#[derive(Default)]
struct DayView {
    active: u64,
    in_camux: u64,
    /// Active seconds in each local hour.
    hours: [u64; 24],
    /// What the active time went on; most time first.
    work: Vec<WorkRow>,
    /// Timeline entries by what they were about; most recent group first.
    groups: Vec<Group>,
    messages: usize,
    recaps: usize,
}

struct WorkRow {
    label: String,
    link: Option<String>,
    seconds: u64,
    /// The task this row stands for, when the time was sorted into one.
    task: Option<u32>,
}

struct Group {
    label: String,
    link: Option<String>,
    /// Time of the newest entry.
    last: i64,
    messages: usize,
    recaps: usize,
    /// Newest first.
    entries: Vec<Entry>,
}

struct Entry {
    /// Identifies the entry across rebuilds, for remembering it is open.
    key: u64,
    at: i64,
    kind: Kind,
    label: String,
    link: Option<String>,
    text: String,
}

impl Entry {
    fn new(at: i64, kind: Kind, work: Option<&super::store::Work>, text: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        (at, text).hash(&mut hasher);
        Self {
            key: hasher.finish(),
            at,
            kind,
            label: work.map(|work| work.label()).unwrap_or_else(|| "Other".to_owned()),
            link: work.and_then(|work| work.pr.as_ref()).map(|pr| pr.url.clone()),
            text: text.to_owned(),
        }
    }
}

enum Kind {
    Recap { title: String },
    Message(Agent),
}

impl DayView {
    fn build(records: &[Record], tasks: &Tasks) -> Self {
        let mut view = Self::default();
        let mut timeline = Vec::new();
        // When each pane's session moved to which task, oldest first.
        let mut moves: HashMap<u32, Vec<(i64, u32)>> = HashMap::new();
        for record in records {
            if let Record::Task { at, pane, task } = record {
                moves.entry(*pane).or_default().push((*at, *task));
            }
        }
        for list in moves.values_mut() {
            list.sort_by_key(|(at, _)| *at);
        }
        // The task a pane was on during the minute starting at `start`. Time
        // before a session was first sorted counts toward its first task.
        let task_at = |pane: u32, start: i64| {
            let list = moves.get(&pane)?;
            let id = list
                .iter()
                .rev()
                .find(|(at, _)| *at < start + 60)
                .or(list.first())?
                .1;
            tasks.resolve(id)
        };
        for record in records {
            match record {
                Record::Active {
                    start,
                    seconds,
                    app,
                    work,
                    pane,
                } => {
                    let seconds = u64::from(*seconds);
                    view.active += seconds;
                    view.hours[clock::hour(*start)] += seconds;
                    if app == "camux" {
                        view.in_camux += seconds;
                    }
                    // A task when the session has one; otherwise where the
                    // time was spent.
                    let task = pane.and_then(|pane| task_at(pane, *start));
                    let (label, link) = match (task, work) {
                        (Some(task), _) => (task.name.clone(), None),
                        (None, Some(work)) => {
                            (work.label(), work.pr.as_ref().map(|pr| pr.url.clone()))
                        }
                        (None, None) if app == "camux" => ("camux".to_owned(), None),
                        (None, None) => (app.clone(), None),
                    };
                    let task = task.map(|task| task.id);
                    match view
                        .work
                        .iter_mut()
                        .find(|row| row.task == task && row.label == label)
                    {
                        Some(row) => row.seconds += seconds,
                        None => view.work.push(WorkRow {
                            label,
                            link,
                            seconds,
                            task,
                        }),
                    }
                }
                Record::Task { .. } => {}
                Record::Recap {
                    at,
                    title,
                    work,
                    summary,
                    ..
                } => {
                    view.recaps += 1;
                    let kind = Kind::Recap {
                        title: title.clone(),
                    };
                    timeline.push(Entry::new(*at, kind, work.as_ref(), summary));
                }
                Record::Message {
                    at,
                    agent,
                    work,
                    text,
                    ..
                } => {
                    view.messages += 1;
                    timeline.push(Entry::new(*at, Kind::Message(*agent), Some(work), text));
                }
            }
        }
        view.work.sort_by_key(|row| std::cmp::Reverse(row.seconds));
        timeline.sort_by_key(|entry: &Entry| std::cmp::Reverse(entry.at));
        for entry in timeline {
            let group = match view.groups.iter_mut().find(|group| group.label == entry.label) {
                Some(group) => group,
                None => {
                    view.groups.push(Group {
                        label: entry.label.clone(),
                        link: entry.link.clone(),
                        last: entry.at,
                        messages: 0,
                        recaps: 0,
                        entries: Vec::new(),
                    });
                    view.groups.last_mut().expect("just added")
                }
            };
            match entry.kind {
                Kind::Message(_) => group.messages += 1,
                Kind::Recap { .. } => group.recaps += 1,
            }
            group.entries.push(entry);
        }
        view
    }
}

/// `tracker` is `None` when tracking is off. Returns a pull request the
/// user clicked, to show in the GitHub menu.
pub fn show(
    ui: &mut Ui,
    tracker: Option<&Tracker>,
    inkling: Option<&Inkling>,
    state: &mut PanelState,
) -> Option<PullRequest> {
    let palette = Palette::for_ui(ui);
    ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
    ui.spacing_mut().interact_size.y = 14.0;

    let Some(tracker) = tracker else {
        small(ui, &palette, "Tracking is off");
        return None;
    };
    let today = tracker.today();
    let day = state.day.filter(|day| *day < today).unwrap_or(today);

    ui.horizontal(|ui| {
        if ui.small_button("<").on_hover_text("Previous day").clicked() {
            state.day = Some(clock::shift_day(day, -1));
        }
        let title = if day == today {
            "Today".to_owned()
        } else {
            clock::day_title(day)
        };
        text(ui, &palette, &title);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if day < today {
                if ui.small_button(">").on_hover_text("Next day").clicked() {
                    let next = clock::shift_day(day, 1);
                    state.day = (next < today).then_some(next);
                }
                if ui.small_button("Today").clicked() {
                    state.day = None;
                }
            }
        });
    });

    let version = tracker.version();
    let stale = state.cache.as_ref().is_none_or(|cached| {
        cached.day != day || (day == today && cached.version != version)
    });
    if stale {
        state.cache = Some(Cached {
            day,
            version,
            view: DayView::build(&tracker.records(day), &tracker.tasks()),
            recurring: tracker.recurring(),
        });
    }
    let Some(cached) = &state.cache else {
        return None;
    };
    let view = &cached.view;

    ui.separator();
    header(ui, &palette, "Active", |ui| {
        small(ui, &palette, &format!("{} in camux", clock::duration(view.in_camux)));
    });
    value(ui, &palette, &clock::duration(view.active));
    hours(ui, &palette, &view.hours);

    ui.separator();
    let opened = day_summary(ui, &palette, tracker, inkling, &mut state.reports, day, view);

    ui.separator();
    // Tasks come first and in their own list. Sorted by time alone they
    // would sit under the folders that still hold the day's unsorted time.
    let (tasks, other): (Vec<&WorkRow>, Vec<&WorkRow>) =
        view.work.iter().partition(|row| row.task.is_some());
    let task_seconds: u64 = tasks.iter().map(|row| row.seconds).sum();
    header(ui, &palette, "Tasks", |ui| {
        small(ui, &palette, &clock::duration(task_seconds));
    });
    if tasks.is_empty() {
        small(ui, &palette, "No time sorted into a task yet");
    }
    work_rows(ui, &palette, &tasks, "tasks", tracker, &mut state.renaming);

    ui.separator();
    header(ui, &palette, "Other time", |_| {});
    if other.is_empty() {
        small(ui, &palette, "No activity recorded");
    }
    work_rows(ui, &palette, &other, "other", tracker, &mut state.renaming);

    ui.separator();
    header(ui, &palette, "Timeline", |ui| {
        small(
            ui,
            &palette,
            &format!("{} messages · {} recaps", view.messages, view.recaps),
        );
    });
    if view.groups.is_empty() {
        small(ui, &palette, "Nothing yet");
    }
    for group in &view.groups {
        let id = Id::unique(("tracker-group", day, &group.label));
        fold(
            ui,
            id,
            |ui| group_header(ui, &palette, group),
            |ui| {
                for entry in group.entries.iter().take(GROUP_ROWS) {
                    timeline_entry(ui, &palette, entry, &mut state.expanded);
                }
                if group.entries.len() > GROUP_ROWS {
                    small(
                        ui,
                        &palette,
                        &format!("{} earlier entries", group.entries.len() - GROUP_ROWS),
                    );
                }
            },
        );
    }

    ui.separator();
    let recurring = &cached.recurring;
    fold(
        ui,
        Id::unique("tracker-recurring"),
        |ui| {
            text(ui, &palette, "Recurring requests");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                small(ui, &palette, &format!("{} · last 14 days", recurring.len()));
            });
        },
        |ui| {
            if recurring.is_empty() {
                small(ui, &palette, "None yet");
            }
            for recurring in recurring {
                ui.horizontal(|ui| {
                    small_value(ui, &palette, &format!("{}×", recurring.count));
                    let text = RichText::new(&recurring.example)
                        .size(TEXT_SIZE)
                        .color(palette.text);
                    ui.add(Label::new(text).truncate()).on_hover_text(format!(
                        "{}\nLast sent {} {}",
                        recurring.example,
                        clock::day_title(recurring.last),
                        clock::clock_time(recurring.last)
                    ));
                });
            }
        },
    );
    opened
}

/// The day's summary by the on-device model, or the button to write it.
fn day_summary(
    ui: &mut Ui,
    palette: &Palette,
    tracker: &Tracker,
    inkling: Option<&Inkling>,
    reports: &mut HashMap<i64, ReportState>,
    day: i64,
    view: &DayView,
) -> Option<PullRequest> {
    let load = || {
        let version = report::saved_version();
        report::load(&tracker.directory, day)
            .map_or(ReportState::Missing(version), ReportState::Ready)
    };
    let state = reports.entry(day).or_insert_with(load);
    // A report saved since, by the background pass, replaces "missing".
    if let ReportState::Missing(version) = state
        && *version != report::saved_version()
    {
        *state = load();
    }
    if let ReportState::Running(running) = state {
        match running.result.try_recv() {
            Ok(Ok(report)) => *state = ReportState::Ready(report),
            Ok(Err(error)) => *state = ReportState::Failed(error),
            Err(mpsc::TryRecvError::Disconnected) => {
                *state = ReportState::Failed("The summary stopped unexpectedly.".to_owned());
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    let mut start = false;
    let mut opened = None;
    let running = matches!(state, ReportState::Running(_));
    header(ui, palette, "Day summary", |ui| {
        if running {
            ui.add(egui::Spinner::new().size(11.0).color(palette.good));
            return;
        }
        let label = match state {
            ReportState::Missing(_) => "Summarize",
            _ => "Regenerate",
        };
        let button = ui
            .add_enabled(inkling.is_some(), egui::Button::new(RichText::new(label).size(SMALL_SIZE)))
            .on_hover_text("Write a summary of this day with the on-device model")
            .on_disabled_hover_text("The on-device model is off");
        start = button.clicked();
    });

    match &*state {
        ReportState::Missing(_) if report::backfilling() == Some(day) => {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(11.0).color(palette.text_secondary));
                small(ui, palette, "Being summarized in the background…");
            });
        }
        ReportState::Missing(_) if inkling.is_some() && day < tracker.today() => small(
            ui,
            palette,
            "Queued to be summarized in the background, after other work for the model. Summarize to do it now.",
        ),
        ReportState::Missing(_) => small(
            ui,
            palette,
            "Completed pull requests and the day's top technical and user impact, written on this Mac from the day's activity and GitHub.",
        ),
        ReportState::Running(running) => {
            let progress = running.progress.lock().unwrap().clone();
            small(ui, palette, &progress);
        }
        ReportState::Failed(error) => {
            ui.label(RichText::new(error).size(SMALL_SIZE).color(palette.critical));
        }
        ReportState::Ready(report) => opened = show_report(ui, palette, report, day),
    }

    if start && let Some(inkling) = inkling {
        let input = report_input(day, view);
        *state = ReportState::Running(report::start(
            ui.ctx(),
            inkling.clone(),
            tracker.directory.clone(),
            input,
        ));
    }
    opened
}

fn show_report(ui: &mut Ui, palette: &Palette, report: &Report, day: i64) -> Option<PullRequest> {
    let mut opened = None;
    if !report.overview.is_empty() {
        ui.label(wrapped(ui, &report.overview, palette.text));
    }

    ui.add_space(4.0);
    header(ui, palette, "Completed pull requests", |ui| {
        small_value(ui, palette, &report.completed.len().to_string());
    });
    if report.completed.is_empty() {
        small(ui, palette, "None merged this day");
    }
    for line in &report.completed {
        if pull_request_row(ui, palette, line) {
            opened = PullRequest::in_text(&line.url).next();
        }
        if !line.outcome.is_empty() {
            ui.indent(("outcome", &line.url), |ui| {
                ui.label(wrapped(ui, &line.outcome, palette.text_secondary));
            });
        }
    }
    if !report.in_progress.is_empty() {
        fold(
            ui,
            Id::unique(("tracker-in-progress", day)),
            |ui| {
                text(ui, palette, "In progress");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    small_value(ui, palette, &report.in_progress.len().to_string());
                });
            },
            |ui| {
                for line in &report.in_progress {
                    if pull_request_row(ui, palette, line) {
                        opened = PullRequest::in_text(&line.url).next();
                    }
                }
            },
        );
    }

    for (title, impacts) in [
        ("Technical impact", &report.technical),
        ("User impact", &report.user),
    ] {
        ui.add_space(4.0);
        text(ui, palette, title);
        if impacts.is_empty() {
            small(ui, palette, "Nothing stood out");
        }
        for (index, impact) in impacts.iter().enumerate() {
            ui.horizontal_top(|ui| {
                small_value(ui, palette, &format!("{}.", index + 1));
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(&impact.title)
                            .size(TEXT_SIZE)
                            .strong()
                            .color(palette.text),
                    );
                    if !impact.detail.is_empty() {
                        ui.label(wrapped(ui, &impact.detail, palette.text_secondary));
                    }
                    if !impact.pull_requests.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            for url in &impact.pull_requests {
                                let Some(pr) = PullRequest::in_text(url).next() else {
                                    continue;
                                };
                                let chip = RichText::new(format!("#{}", pr.number))
                                    .size(SMALL_SIZE)
                                    .color(palette.accent);
                                if ui
                                    .add(Label::new(chip).sense(Sense::click()))
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .on_hover_text(format!("Open in the GitHub menu\n{url}"))
                                    .clicked()
                                {
                                    opened = Some(pr);
                                }
                            }
                        });
                    }
                });
            });
        }
    }

    for note in &report.notes {
        ui.label(RichText::new(note).size(SMALL_SIZE).color(palette.warning));
    }
    small(
        ui,
        palette,
        &format!(
            "Written {} {} by the on-device model",
            clock::day_title(report.generated_at),
            clock::clock_time(report.generated_at)
        ),
    );
    opened
}

/// `#12 Title   +40 −3`; true when clicked.
fn pull_request_row(ui: &mut Ui, palette: &Palette, line: &report::PullRequestLine) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new(format!("−{}", line.deletions))
                    .size(SMALL_SIZE)
                    .color(palette.critical),
            );
            ui.label(
                RichText::new(format!("+{}", line.additions))
                    .size(SMALL_SIZE)
                    .color(palette.good),
            );
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let label = RichText::new(format!("#{} {}", line.number, line.title))
                    .size(TEXT_SIZE)
                    .color(palette.text);
                clicked = ui
                    .add(Label::new(label).truncate().sense(Sense::click()))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!(
                        "{} #{} {}\nOpen in the GitHub menu",
                        line.repository, line.number, line.title
                    ))
                    .clicked();
            });
        });
    });
    clicked
}

/// What the background pass writes `day`'s report from, or `None` when
/// the day has no messages or recaps to summarize.
pub(super) fn backfill_input(directory: &std::path::Path, day: i64) -> Option<report::Input> {
    let records = super::store::load_day(directory, day);
    let worth = records
        .iter()
        .any(|record| matches!(record, Record::Message { .. } | Record::Recap { .. }));
    if !worth {
        return None;
    }
    let view = DayView::build(&records, &Tasks::load(directory));
    Some(report_input(day, &view))
}

/// What the report is written from.
fn report_input(day: i64, view: &DayView) -> report::Input {
    let mut linked: Vec<PullRequest> = Vec::new();
    let mut link = |text: &str| {
        for pr in PullRequest::in_text(text) {
            if !linked.contains(&pr) {
                linked.push(pr);
            }
        }
    };
    let areas = view
        .groups
        .iter()
        .map(|group| {
            if let Some(url) = &group.link {
                link(url);
            }
            let lines = group
                .entries
                .iter()
                .rev()
                .map(|entry| {
                    if let Some(url) = &entry.link {
                        link(url);
                    }
                    link(&entry.text);
                    let who = match &entry.kind {
                        Kind::Message(agent) => format!("Asked {}", agent.name()),
                        Kind::Recap { .. } => "Recap".to_owned(),
                    };
                    format!("{} {who}: {}", clock::clock_time(entry.at), entry.text)
                })
                .collect();
            report::Area {
                label: group.label.clone(),
                lines,
            }
        })
        .collect();
    for row in &view.work {
        if let Some(url) = &row.link {
            link(url);
        }
    }
    report::Input {
        day,
        active: view.active,
        time: view
            .work
            .iter()
            .filter(|row| row.seconds >= 60)
            .map(|row| (row.label.clone(), row.seconds))
            .collect(),
        areas,
        linked,
    }
}

/// A row with a chevron that shows or hides `body`, closed at first. The
/// body is not laid out while closed. Open or closed is remembered.
fn fold(ui: &mut Ui, id: Id, header: impl FnOnce(&mut Ui), body: impl FnOnce(&mut Ui)) {
    fold_open(ui, id, false, header, body);
}

/// [`fold`], open the first time it is shown if `default_open`.
pub fn fold_open(
    ui: &mut Ui,
    id: Id,
    default_open: bool,
    header: impl FnOnce(&mut Ui),
    body: impl FnOnce(&mut Ui),
) {
    let palette = Palette::for_ui(ui);
    let mut open = ui
        .data_mut(|data| data.get_persisted::<bool>(id))
        .unwrap_or(default_open);
    let row = ui
        .horizontal(|ui| {
            ui.set_width(ui.available_width());
            let (icon, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            chevron(ui, icon, open, palette.text_secondary);
            header(ui);
        })
        .response;
    // Added after the row's contents so the whole row takes the click.
    let response = ui
        .interact(row.rect, id.with("row"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.clicked() {
        open = !open;
        ui.data_mut(|data| data.insert_persisted(id, open));
    }
    if open {
        ui.indent(id.with("body"), |ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            body(ui);
        });
    }
}

/// A small triangle pointing right when closed and down when open.
fn chevron(ui: &Ui, rect: Rect, open: bool, color: Color32) {
    let center = rect.center();
    let half = 3.5;
    let points = if open {
        vec![
            pos2(center.x - half, center.y - half * 0.6),
            pos2(center.x + half, center.y - half * 0.6),
            pos2(center.x, center.y + half * 0.8),
        ]
    } else {
        vec![
            pos2(center.x - half * 0.6, center.y - half),
            pos2(center.x + half * 0.8, center.y),
            pos2(center.x - half * 0.6, center.y + half),
        ]
    };
    ui.painter()
        .add(egui::Shape::convex_polygon(points, color, egui::Stroke::NONE));
}

/// One line: what the group is about, then how much is in it and when.
fn group_header(ui: &mut Ui, palette: &Palette, group: &Group) {
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let mut counts = Vec::new();
        if group.messages > 0 {
            counts.push(format!("{} msg", group.messages));
        }
        if group.recaps > 0 {
            counts.push(format!("{} recap", group.recaps));
        }
        small(
            ui,
            palette,
            &format!("{}  {}", counts.join(" · "), clock::clock_time(group.last)),
        );
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let text = RichText::new(&group.label).size(TEXT_SIZE).color(palette.text);
            let response = ui.add(Label::new(text).truncate());
            match &group.link {
                Some(link) => response.on_hover_text(format!("{}\n{link}", group.label)),
                None => response.on_hover_text(&group.label),
            };
        });
    });
}

/// Active time in each hour of the day, as columns.
fn hours(ui: &mut Ui, palette: &Palette, hours: &[u64; 24]) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, HOURS_HEIGHT), Sense::hover());
    let gap = 2.0;
    let column = ((rect.width() - gap * 23.0) / 24.0).max(1.0);
    let painter = ui.painter();
    for (hour, &seconds) in hours.iter().enumerate() {
        let left = rect.left() + hour as f32 * (column + gap);
        let track = Rect::from_min_max(pos2(left, rect.top()), pos2(left + column, rect.bottom()));
        painter.rect_filled(track, 1, palette.grid);
        let fraction = (seconds as f32 / 3600.0).clamp(0.0, 1.0);
        if fraction > 0.0 {
            let top = rect.bottom() - (rect.height() * fraction).max(1.0);
            let bar = Rect::from_min_max(pos2(left, top), pos2(left + column, rect.bottom()));
            painter.rect_filled(bar, 1, palette.series[0]);
        }
        ui.interact(track, ui.scope_id().with(("hour", hour)), Sense::hover())
            .on_hover_text(format!(
                "{}  {}",
                clock::hour_label(hour),
                clock::duration(seconds)
            ));
    }
    // Hour marks under the columns.
    let (marks, _) = ui.allocate_exact_size(vec2(width, SMALL_SIZE + 2.0), Sense::hover());
    for hour in [0, 6, 12, 18] {
        let x = marks.left() + hour as f32 * (column + gap);
        ui.painter().text(
            pos2(x, marks.top()),
            egui::Align2::LEFT_TOP,
            clock::hour_label(hour),
            egui::FontId::proportional(SMALL_SIZE - 1.0),
            palette.text_secondary,
        );
    }
}

/// A list of rows, the longest first, with those past [`WORK_ROWS`] folded
/// away. Bars are scaled to the longest row of this list.
fn work_rows(
    ui: &mut Ui,
    palette: &Palette,
    rows: &[&WorkRow],
    name: &str,
    tracker: &Tracker,
    renaming: &mut Option<(u32, String)>,
) {
    let most = rows.first().map_or(1, |row| row.seconds.max(1));
    for row in rows.iter().take(WORK_ROWS) {
        work_row(ui, palette, row, most, tracker, renaming);
    }
    if rows.len() > WORK_ROWS {
        let rest = &rows[WORK_ROWS..];
        let total: u64 = rest.iter().map(|row| row.seconds).sum();
        fold(
            ui,
            Id::unique(("tracker-work-rest", name)),
            |ui| {
                small(
                    ui,
                    palette,
                    &format!("{} more · {}", rest.len(), clock::duration(total)),
                );
            },
            |ui| {
                for row in rest {
                    work_row(ui, palette, row, most, tracker, renaming);
                }
            },
        );
    }
}

/// One line of time spent. A task's name can be clicked to rename it;
/// giving it another task's name folds the two together.
fn work_row(
    ui: &mut Ui,
    palette: &Palette,
    row: &WorkRow,
    most: u64,
    tracker: &Tracker,
    renaming: &mut Option<(u32, String)>,
) {
    let (label, seconds) = (row.label.as_str(), row.seconds);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            small_value(ui, palette, &clock::duration(seconds));
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let text = RichText::new(label).size(SMALL_SIZE).color(palette.text);
                match (row.task, row.link.as_deref()) {
                    (Some(task), _) => match renaming {
                        Some((editing, name)) if *editing == task => {
                            let field = ui.add(
                                egui::TextEdit::singleline(name)
                                    .font(egui::FontId::proportional(SMALL_SIZE))
                                    .desired_width(f32::INFINITY),
                            );
                            if field.lost_focus() {
                                if ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                                    tracker.rename_task(task, name.clone());
                                }
                                *renaming = None;
                            } else if !field.has_focus() {
                                field.request_focus();
                            }
                        }
                        _ => {
                            let response = ui
                                .add(Label::new(text).truncate().sense(Sense::click()))
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(format!(
                                    "{label}\nClick to rename. Use another task's name to merge the two."
                                ));
                            if response.clicked() {
                                *renaming = Some((task, label.to_owned()));
                            }
                        }
                    },
                    (None, Some(link)) => {
                        let response = ui
                            .add(Label::new(text.underline()).truncate().sense(Sense::click()))
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(format!("{label}\nOpen {link}"));
                        if response.clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(link));
                        }
                    }
                    (None, None) => {
                        ui.add(Label::new(text).truncate()).on_hover_text(label);
                    }
                }
            });
        });
    });
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 3.0), Sense::hover());
    ui.painter().rect_filled(bar, 1, palette.grid);
    let fraction = seconds as f32 / most as f32;
    let filled = Rect::from_min_size(bar.min, vec2(bar.width() * fraction, bar.height()));
    ui.painter().rect_filled(filled, 1, palette.series[0]);
}

/// One line: kind, time and the start of the text. Clicking it shows the
/// whole text below, and clicking again hides it.
fn timeline_entry(ui: &mut Ui, palette: &Palette, entry: &Entry, expanded: &mut HashSet<u64>) {
    let (color, who) = match &entry.kind {
        Kind::Message(agent) => (palette.series[1], agent.name().to_owned()),
        Kind::Recap { .. } => (palette.series[0], "Recap".to_owned()),
    };
    let open = expanded.contains(&entry.key);
    let response = ui
        .horizontal(|ui| {
            let (swatch, _) = ui.allocate_exact_size(vec2(6.0, 6.0), Sense::hover());
            ui.painter().rect_filled(swatch, 1, color);
            small(ui, palette, &clock::clock_time(entry.at));
            small(ui, palette, &who);
            if !open {
                // Only the first line; the rest of a long message is not laid out.
                let line = entry.text.lines().next().unwrap_or_default();
                let text = RichText::new(line).size(TEXT_SIZE).color(palette.text);
                ui.add(Label::new(text).truncate().selectable(false));
            }
        })
        .response
        .interact(Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.clicked() {
        if open {
            expanded.remove(&entry.key);
        } else {
            expanded.insert(entry.key);
        }
    }
    if open {
        if let Kind::Recap { title } = &entry.kind
            && !title.is_empty()
        {
            small(ui, palette, title);
        }
        let color = match entry.kind {
            Kind::Message(_) => palette.text,
            Kind::Recap { .. } => palette.text_secondary,
        };
        ui.add(Label::new(wrapped(ui, &entry.text, color)));
    }
}

/// Text that wraps to the available width.
fn wrapped(ui: &Ui, text: &str, color: Color32) -> LayoutJob {
    LayoutJob::simple(
        text.to_owned(),
        egui::FontId::proportional(TEXT_SIZE),
        color,
        ui.available_width(),
    )
}

fn header(ui: &mut Ui, palette: &Palette, title: &str, trailing: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        text(ui, palette, title);
        ui.with_layout(Layout::right_to_left(Align::Center), trailing);
    });
}

fn value(ui: &mut Ui, palette: &Palette, content: &str) {
    ui.label(RichText::new(content).size(VALUE_SIZE).color(palette.text));
}

fn text(ui: &mut Ui, palette: &Palette, content: &str) {
    ui.label(RichText::new(content).size(TEXT_SIZE).color(palette.text));
}

fn small(ui: &mut Ui, palette: &Palette, content: &str) {
    ui.label(
        RichText::new(content)
            .size(SMALL_SIZE)
            .color(palette.text_secondary),
    );
}

fn small_value(ui: &mut Ui, palette: &Palette, content: &str) {
    ui.label(RichText::new(content).size(SMALL_SIZE).color(palette.text));
}
