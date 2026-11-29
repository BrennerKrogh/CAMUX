//! A pull request's conversation: comments, reviews and review threads, in
//! the order they were written, each body rendered as Markdown.

use eframe::egui::{self, Align, Layout, RichText, Sense, Ui};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};

use super::{cli, diff, markdown};
use crate::theme::Palette;
use crate::tracker::clock;

/// Lines of the commented code shown above a review thread.
const HUNK_CONTEXT: usize = 4;

/// Fills in every body's Markdown once, after loading.
pub fn prepare(conversation: &mut cli::Conversation, repo: &str) {
    for comment in &mut conversation.comments {
        comment.markdown = markdown::prepare(&comment.body, repo);
    }
    for review in &mut conversation.reviews {
        review.markdown = markdown::prepare(&review.body, repo);
    }
    for thread in &mut conversation.threads {
        for comment in &mut thread.comments {
            comment.markdown = markdown::prepare(&comment.body, repo);
        }
    }
}

/// Comments, reviews and threads counted the way GitHub counts them.
pub fn count(conversation: &cli::Conversation) -> usize {
    conversation.comments.len()
        + conversation
            .reviews
            .iter()
            .filter(|review| !review.body.trim().is_empty())
            .count()
        + conversation
            .threads
            .iter()
            .map(|thread| thread.comments.len())
            .sum::<usize>()
}

enum Item<'a> {
    Comment(&'a cli::Comment),
    Review(&'a cli::Review),
    Thread(&'a cli::Thread),
}

impl Item<'_> {
    fn time(&self) -> i64 {
        let at = match self {
            Item::Comment(comment) => Some(comment.created_at.as_str()),
            Item::Review(review) => review.submitted_at.as_deref(),
            Item::Thread(thread) => thread.comments.first().map(|c| c.created_at.as_str()),
        };
        at.and_then(clock::parse_iso).unwrap_or(i64::MAX)
    }
}

/// Everything in the conversation, oldest first.
pub fn show_timeline(
    ui: &mut Ui,
    conversation: &cli::Conversation,
    cache: &mut CommonMarkCache,
    id: egui::Id,
) {
    let palette = Palette::for_ui(ui);
    let mut items: Vec<Item> = conversation
        .comments
        .iter()
        .map(Item::Comment)
        .chain(
            conversation
                .reviews
                .iter()
                .filter(|review| review.state != "PENDING")
                .map(Item::Review),
        )
        .chain(conversation.threads.iter().map(Item::Thread))
        .collect();
    items.sort_by_key(Item::time);
    if items.is_empty() {
        ui.label(RichText::new("No comments yet.").color(palette.text_secondary));
        return;
    }
    let now = clock::now();
    for (index, item) in items.iter().enumerate() {
        let id = id.with(index);
        match item {
            Item::Comment(comment) => {
                card(ui, &palette, |ui| {
                    comment_body(ui, &palette, comment, "commented", cache, now, id);
                });
            }
            Item::Review(review) => show_review(ui, &palette, review, cache, now, id),
            Item::Thread(thread) => show_thread(ui, thread, cache, true, id),
        }
        ui.add_space(6.0);
    }
}

fn show_review(
    ui: &mut Ui,
    palette: &Palette,
    review: &cli::Review,
    cache: &mut CommonMarkCache,
    now: i64,
    id: egui::Id,
) {
    let (action, color) = match review.state.as_str() {
        "APPROVED" => ("approved these changes", palette.good),
        "CHANGES_REQUESTED" => ("requested changes", palette.critical),
        "DISMISSED" => ("left a review, since dismissed", palette.text_secondary),
        _ => ("reviewed", palette.text_secondary),
    };
    let author = review
        .author
        .as_ref()
        .map_or("ghost", |author| author.login.as_str());
    if review.body.trim().is_empty() {
        // A review with no summary: one line, as GitHub shows it.
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("●").color(color));
            ui.label(RichText::new(author).strong().color(palette.text));
            ui.label(RichText::new(action).color(color));
            if let Some(age) = review.submitted_at.as_deref().and_then(|at| super::age(at, now)) {
                ui.label(RichText::new(age).color(palette.text_secondary));
            }
        });
        return;
    }
    card(ui, palette, |ui| {
        header(
            ui,
            palette,
            author,
            RichText::new(action).color(color),
            review.submitted_at.as_deref(),
            &review.url,
            now,
        );
        body(ui, palette, &review.markdown, cache, id);
    });
}

/// A review thread: where it is, the code it is about (when `with_code`),
/// and its comments. Resolved threads start folded, as on GitHub.
pub fn show_thread(
    ui: &mut Ui,
    thread: &cli::Thread,
    cache: &mut CommonMarkCache,
    with_code: bool,
    id: egui::Id,
) {
    let palette = Palette::for_ui(ui);
    let now = clock::now();
    let open_id = id.with("open");
    let open = ui
        .data(|data| data.get_temp::<bool>(open_id))
        .unwrap_or(!thread.is_resolved);
    card(ui, &palette, |ui| {
        let line = thread.line.or(thread.original_line);
        let location = match line {
            Some(line) => format!("{}:{line}", thread.path),
            None => thread.path.clone(),
        };
        let header = ui.horizontal(|ui| {
            let arrow = if open { "⏷" } else { "⏵" };
            ui.label(RichText::new(arrow).color(palette.text_secondary));
            if with_code {
                ui.add(
                    egui::Label::new(RichText::new(&location).monospace().color(palette.text))
                        .truncate()
                        .selectable(false),
                );
            } else {
                let people = thread.comments.len();
                let noun = if people == 1 { "comment" } else { "comments" };
                ui.label(
                    RichText::new(format!("{people} {noun}"))
                        .strong()
                        .color(palette.text),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if thread.is_resolved {
                    badge(ui, "Resolved", palette.good);
                }
                if thread.is_outdated {
                    badge(ui, "Outdated", palette.warning);
                }
            });
        });
        let toggle = header.response.interact(Sense::click());
        if toggle.clicked() {
            ui.data_mut(|data| data.insert_temp(open_id, !open));
        }
        if !open {
            return;
        }
        if with_code
            && let Some(hunk) = thread.comments.first().and_then(|c| c.diff_hunk.as_deref())
        {
            let rows = diff::parse(hunk);
            let skip = rows.len().saturating_sub(HUNK_CONTEXT);
            ui.add_space(4.0);
            diff::show(ui, &rows[skip..], id.with("code"));
        }
        for (index, comment) in thread.comments.iter().enumerate() {
            ui.add_space(6.0);
            if index > 0 {
                let (line, _) =
                    ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
                ui.painter().rect_filled(line, 0, palette.grid);
                ui.add_space(6.0);
            }
            comment_body(ui, &palette, comment, "", cache, now, id.with(index));
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn comment_body(
    ui: &mut Ui,
    palette: &Palette,
    comment: &cli::Comment,
    action: &str,
    cache: &mut CommonMarkCache,
    now: i64,
    id: egui::Id,
) {
    let author = comment
        .author
        .as_ref()
        .map_or("ghost", |author| author.login.as_str());
    header(
        ui,
        palette,
        author,
        RichText::new(action).color(palette.text_secondary),
        Some(&comment.created_at),
        &comment.url,
        now,
    );
    body(ui, palette, &comment.markdown, cache, id);
}

fn header(
    ui: &mut Ui,
    palette: &Palette,
    author: &str,
    action: RichText,
    at: Option<&str>,
    url: &str,
    now: i64,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(author).strong().color(palette.text));
        if !action.text().is_empty() {
            ui.label(action);
        }
        if let Some(age) = at.and_then(|at| super::age(at, now)) {
            ui.label(RichText::new(age).color(palette.text_secondary));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.hyperlink_to(RichText::new("↗").color(palette.text_secondary), url)
                .on_hover_text("Open on GitHub");
        });
    });
}

fn body(ui: &mut Ui, palette: &Palette, markdown: &str, cache: &mut CommonMarkCache, id: egui::Id) {
    if markdown.trim().is_empty() {
        return;
    }
    ui.add_space(4.0);
    let width = ui.available_width().max(1.0) as usize;
    ui.push_id(id, |ui| {
        // The viewer draws bullets and bold text in the "strong" text color,
        // which these themes use for text on the accent color.
        ui.visuals_mut().widgets.active.fg_stroke.color = palette.text;
        CommonMarkViewer::new()
            .max_image_width(Some(width))
            .show(ui, cache, markdown);
    });
}

fn card(ui: &mut Ui, palette: &Palette, content: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, palette.baseline))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui);
        });
}

fn badge(ui: &mut Ui, text: &str, color: egui::Color32) {
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, color))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(6, 0))
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().color(color));
        });
}
