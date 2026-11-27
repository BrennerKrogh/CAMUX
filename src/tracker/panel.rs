//! The tracker menu: one day's active time, what it went on, and a timeline
//! of recaps and messages.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use eframe::egui::{
    self, Align, Color32, Id, Label, Layout, Rect, RichText, Sense, Ui, pos2, text::LayoutJob,
    vec2,
};

use super::store::{Agent, Record};
use super::{Recurring, Tracker, clock};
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
    /// Label, link, seconds; most time first.
    work: Vec<(String, Option<String>, u64)>,
    /// Timeline entries by what they were about; most recent group first.
    groups: Vec<Group>,
    messages: usize,
    recaps: usize,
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
    fn build(records: &[Record]) -> Self {
        let mut view = Self::default();
        let mut timeline = Vec::new();
        for record in records {
            match record {
                Record::Active {
                    start,
                    seconds,
                    app,
                    work,
                } => {
                    let seconds = u64::from(*seconds);
                    view.active += seconds;
                    view.hours[clock::hour(*start)] += seconds;
                    let (label, link) = match work {
                        Some(work) => (work.label(), work.pr.as_ref().map(|pr| pr.url.clone())),
                        None if app == "camux" => ("camux".to_owned(), None),
                        None => (app.clone(), None),
                    };
                    if app == "camux" {
                        view.in_camux += seconds;
                    }
                    match view.work.iter_mut().find(|(existing, _, _)| *existing == label) {
                        Some((_, _, total)) => *total += seconds,
                        None => view.work.push((label, link, seconds)),
                    }
                }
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
        view.work.sort_by_key(|entry| std::cmp::Reverse(entry.2));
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

/// `tracker` is `None` when tracking is off.
pub fn show(ui: &mut Ui, tracker: Option<&Tracker>, state: &mut PanelState) {
    let palette = Palette::for_ui(ui);
    ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
    ui.spacing_mut().interact_size.y = 14.0;

    let Some(tracker) = tracker else {
        small(ui, &palette, "Tracking is off");
        return;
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
            view: DayView::build(&tracker.records(day)),
            recurring: tracker.recurring(),
        });
    }
    let Some(cached) = &state.cache else {
        return;
    };
    let view = &cached.view;

    ui.separator();
    header(ui, &palette, "Active", |ui| {
        small(ui, &palette, &format!("{} in camux", clock::duration(view.in_camux)));
    });
    value(ui, &palette, &clock::duration(view.active));
    hours(ui, &palette, &view.hours);

    ui.separator();
    header(ui, &palette, "Worked on", |_| {});
    if view.work.is_empty() {
        small(ui, &palette, "No activity recorded");
    }
    let most = view.work.first().map_or(1, |(_, _, seconds)| (*seconds).max(1));
    for (label, link, seconds) in view.work.iter().take(WORK_ROWS) {
        work_row(ui, &palette, label, link.as_deref(), *seconds, most);
    }
    if view.work.len() > WORK_ROWS {
        let rest = &view.work[WORK_ROWS..];
        let total: u64 = rest.iter().map(|(_, _, seconds)| seconds).sum();
        fold(
            ui,
            Id::unique("tracker-work-rest"),
            |ui| {
                small(
                    ui,
                    &palette,
                    &format!("{} more · {}", rest.len(), clock::duration(total)),
                );
            },
            |ui| {
                for (label, link, seconds) in rest {
                    work_row(ui, &palette, label, link.as_deref(), *seconds, most);
                }
            },
        );
    }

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
            .on_hover_text(format!("{hour:02}:00  {}", clock::duration(seconds)));
    }
    // Hour marks under the columns.
    let (marks, _) = ui.allocate_exact_size(vec2(width, SMALL_SIZE + 2.0), Sense::hover());
    for hour in [0, 6, 12, 18] {
        let x = marks.left() + hour as f32 * (column + gap);
        ui.painter().text(
            pos2(x, marks.top()),
            egui::Align2::LEFT_TOP,
            format!("{hour:02}"),
            egui::FontId::proportional(SMALL_SIZE - 1.0),
            palette.text_secondary,
        );
    }
}

fn work_row(ui: &mut Ui, palette: &Palette, label: &str, link: Option<&str>, seconds: u64, most: u64) {
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            small_value(ui, palette, &clock::duration(seconds));
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let text = RichText::new(label).size(SMALL_SIZE).color(palette.text);
                match link {
                    Some(link) => {
                        let response = ui
                            .add(Label::new(text.underline()).truncate().sense(Sense::click()))
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(format!("{label}\nOpen {link}"));
                        if response.clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(link));
                        }
                    }
                    None => {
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
