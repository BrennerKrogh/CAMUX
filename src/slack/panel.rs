use eframe::egui::{
    self, Align, Button, CollapsingHeader, Frame, Layout, RichText, ScrollArea, TextEdit, Ui, vec2,
};

use crate::theme::Palette;
use crate::tracker::clock;
use crate::workspace::Workspace;

use super::avatars;
use super::{
    Account, Channel, Command, Message, Page, Pin, Slack, message_text, status, timestamp, unread,
};

impl Slack {
    pub(super) fn connected(
        &mut self,
        ui: &mut Ui,
        palette: &Palette,
        workspace: &mut Workspace,
        account: &Account,
    ) {
        let (session, pins) = workspace
            .active_slack_session()
            .map_or((None, &[][..]), |(session, pins)| (Some(session), pins));
        self.follow_session(session, pins, &account.id);
        let pins = pins.to_vec();
        if self.channels.is_none() && self.channel_error.is_none() {
            self.send(ui.ctx(), Command::Channels);
        }

        ui.horizontal(|ui| {
            ui.heading("Slack");
            ui.add(
                egui::Label::new(RichText::new(&account.name).color(palette.text_secondary))
                    .truncate(),
            );
            if self.busy() {
                ui.spinner();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.menu_button("Connection", |ui| {
                    if ui
                        .add_enabled(!self.busy(), Button::new("Reload conversations"))
                        .clicked()
                    {
                        self.send(ui.ctx(), Command::Channels);
                        ui.close();
                    }
                    if ui
                        .add_enabled(!self.busy(), Button::new("Update permissions"))
                        .clicked()
                    {
                        self.start_login(ui.ctx());
                        ui.close();
                    }
                });
            });
        });
        if let Some(error) = &self.error {
            status(ui, palette, error);
        }
        if self.cancel_login.is_some() {
            ui.horizontal_wrapped(|ui| {
                status(
                    ui,
                    palette,
                    "Approve the updated permissions in your browser.",
                );
                if ui.small_button("Cancel sign-in").clicked() {
                    self.cancel_login = None;
                }
            });
        }
        ui.add_space(4.0);

        let panel = ui.available_size_before_wrap();
        let sidebar_width = (panel.x * 0.30).clamp(116.0, 220.0).min(panel.x * 0.45);
        let mut visible = Vec::new();
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                vec2(sidebar_width, panel.y),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_max_width(sidebar_width);
                    Frame::new()
                        .fill(palette.plane)
                        .inner_margin(6)
                        .corner_radius(6)
                        .show(ui, |ui| {
                            ui.set_min_size(ui.available_size_before_wrap());
                            visible = self.sidebar(ui, palette, account, &pins);
                        });
                },
            );
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), panel.y),
                Layout::top_down(Align::Min),
                |ui| {
                    let Some(pin) = self.selected.clone() else {
                        status(ui, palette, "Select a channel or direct message.");
                        return;
                    };
                    let is_pinned = pins.contains(&pin);
                    self.chat(ui, palette, workspace, account, &pin, is_pinned);
                },
            );
        });
        if let Some(pin) = &self.selected
            && !visible.contains(&pin.channel)
        {
            visible.push(pin.channel.clone());
        }
        self.poll_activity(ui.ctx(), &visible);
    }

    fn sidebar(
        &mut self,
        ui: &mut Ui,
        palette: &Palette,
        account: &Account,
        pins: &[Pin],
    ) -> Vec<String> {
        ui.add(
            TextEdit::singleline(&mut self.channel_filter)
                .hint_text("Filter conversations")
                .desired_width(ui.available_width()),
        );
        ui.add_space(4.0);
        let mut visible = Vec::new();
        let mut selected = None;
        let filter = self
            .channel_filter
            .trim()
            .trim_start_matches('#')
            .trim()
            .to_lowercase();
        ScrollArea::vertical()
            .id_salt("slack-sidebar")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if pins.iter().any(|pin| pin.team == account.id) {
                    CollapsingHeader::new("Session pins")
                        .default_open(true)
                        .show(ui, |ui| {
                            for pin in pins.iter().filter(|pin| pin.team == account.id) {
                                let title = self.channel_label(&pin.channel);
                                let title = match pin.thread.as_deref().and_then(timestamp) {
                                    Some(at) => format!("{title} · {}", clock::day_title(at)),
                                    None => title,
                                };
                                let button = destination(
                                    ui,
                                    palette,
                                    &title,
                                    None,
                                    false,
                                    self.selected.as_ref() == Some(pin),
                                );
                                if button.clicked() {
                                    selected = Some(pin.clone());
                                }
                            }
                        });
                    ui.add_space(6.0);
                }
                if let Some(error) = &self.channel_error {
                    status(ui, palette, error);
                }
                for (label, show_dms) in [("Channels", false), ("Direct messages", true)] {
                    CollapsingHeader::new(label)
                        .default_open(true)
                        .show(ui, |ui| {
                            let mut listed = false;
                            for channel in self
                                .channels
                                .iter()
                                .flatten()
                                .filter(|channel| channel.is_dm() == show_dms)
                            {
                                let name = channel.label();
                                if !name.to_lowercase().contains(&filter) {
                                    continue;
                                }
                                listed = true;
                                let is_unread =
                                    unread(&channel.activity, self.seen(account, &channel.id));
                                let active = self
                                    .selected
                                    .as_ref()
                                    .is_some_and(|pin| pin.channel == channel.id);
                                let button = destination(
                                    ui,
                                    palette,
                                    &name,
                                    show_dms.then(|| channel.photo()).flatten(),
                                    is_unread,
                                    active,
                                );
                                if ui.is_rect_visible(button.rect) {
                                    visible.push(channel.id.clone());
                                }
                                if button.clicked() {
                                    selected = Some(Pin::channel(&account.id, &channel.id));
                                }
                            }
                            if show_dms && let Some(error) = &self.dm_error {
                                status(ui, palette, error);
                            } else if !listed && self.channels.is_some() {
                                status(
                                    ui,
                                    palette,
                                    if filter.is_empty() {
                                        "None yet"
                                    } else {
                                        "No matches"
                                    },
                                );
                            }
                        });
                    ui.add_space(5.0);
                }
            });
        if let Some(pin) = selected {
            self.selected = Some(pin);
        }
        visible
    }

    fn channel_label(&self, id: &str) -> String {
        self.channel(id)
            .map_or_else(|| id.to_owned(), Channel::label)
    }

    fn chat(
        &mut self,
        ui: &mut Ui,
        palette: &Palette,
        workspace: &mut Workspace,
        account: &Account,
        pin: &Pin,
        pinned: bool,
    ) {
        let thread = pin.thread.is_some();
        let dm = self.channel(&pin.channel).is_some_and(Channel::is_dm);
        let label = self.channel_label(&pin.channel);
        let title = if thread {
            format!("Thread · {label}")
        } else {
            label
        };
        ui.add(egui::Label::new(RichText::new(title).strong().size(16.0)).truncate());
        ui.horizontal_wrapped(|ui| {
            if thread && ui.small_button("Back to conversation").clicked() {
                self.selected = Some(Pin::channel(&pin.team, &pin.channel));
            }
            if ui
                .add_enabled(!self.busy(), Button::new("Refresh").small())
                .clicked()
            {
                self.send(ui.ctx(), Command::History(pin.clone(), String::new()));
            }
            let label = if pinned {
                "Unpin"
            } else if thread {
                "Pin thread"
            } else if dm {
                "Pin DM"
            } else {
                "Pin channel"
            };
            if ui
                .add_enabled(self.active_session.is_some(), Button::new(label).small())
                .on_disabled_hover_text("Open a terminal session to pin this conversation")
                .clicked()
            {
                workspace.toggle_slack_pin(pin.clone());
            }
        });
        ui.separator();
        if self.selected.as_ref() != Some(pin) {
            return;
        }
        let should_refresh = self
            .feeds
            .get(pin)
            .is_none_or(|feed| feed.refresh && feed.at_bottom);
        if should_refresh
            && self.send(ui.ctx(), Command::History(pin.clone(), String::new()))
            && let Some(feed) = self.feeds.get_mut(pin)
        {
            feed.refresh = false;
        }
        self.conversation(ui, palette, account, pin);
    }

    fn conversation(&mut self, ui: &mut Ui, palette: &Palette, account: &Account, pin: &Pin) {
        let busy = self.busy();
        if let Some((failed, error)) = &self.post_error
            && failed.0 == self.active_session
            && &failed.1 == pin
        {
            status(ui, palette, error);
        }
        let Some(feed) = self.feeds.get_mut(pin) else {
            status(ui, palette, "Loading conversation…");
            return;
        };
        if let Some(error) = &feed.error {
            status(ui, palette, error);
        }
        let Some(page) = &feed.page else { return };
        let thread = pin.thread.is_some();
        let room = (ui.available_height() - 88.0).max(0.0);
        let mut scroll = ScrollArea::vertical()
            .id_salt(("slack-history", pin))
            .max_height(room)
            .min_scrolled_height(0.0)
            .auto_shrink([false, false])
            .stick_to_bottom(true);
        if let Some(offset) = feed.scroll_offset.take() {
            scroll = scroll.vertical_scroll_offset(offset);
        }
        let output = scroll.show(ui, |ui| {
            let load_label = if thread {
                "Load more replies"
            } else {
                "Load older messages"
            };
            let cursor = page
                .cursor()
                .filter(|_| !thread && ui.add_enabled(!busy, Button::new(load_label)).clicked());
            let thread_opened = messages(ui, palette, pin, page);
            let cursor = cursor.or_else(|| {
                page.cursor()
                    .filter(|_| thread && ui.add_enabled(!busy, Button::new(load_label)).clicked())
            });
            if feed.jump_to_bottom {
                ui.scroll_to_cursor(Some(Align::BOTTOM));
            }
            (thread_opened, cursor.map(str::to_owned))
        });
        feed.jump_to_bottom = false;
        let mut offset = output.state.clamped_offset().y;
        if std::mem::take(&mut feed.prepended) && !thread && !feed.at_bottom {
            offset += (output.content_size.y - feed.height).max(0.0);
            feed.scroll_offset = Some(offset);
            ui.ctx().request_repaint();
        }
        feed.height = output.content_size.y;
        feed.at_bottom = offset + output.inner_rect.height() >= output.content_size.y - 4.0;
        let recent = (feed.at_bottom && !thread && ui.input(|input| input.focused))
            .then(|| page.messages.last().map(|message| message.ts.clone()))
            .flatten();
        let (thread_opened, cursor) = output.inner;
        if let Some(ts) = recent
            && self.mark_seen(account, &pin.channel, &ts)
        {
            ui.ctx().request_repaint();
        }
        if let Some(target) = thread_opened {
            self.selected = Some(target);
            ui.ctx().request_repaint();
            return;
        }
        if let Some(cursor) = cursor {
            self.send(ui.ctx(), Command::History(pin.clone(), cursor));
        }
        self.composer(ui, pin);
    }

    fn composer(&mut self, ui: &mut Ui, pin: &Pin) {
        let draft = (self.active_session, pin.clone());
        let busy = self.busy();
        let text = self.drafts.entry(draft.clone()).or_default();
        let thread = pin.thread.is_some();
        ui.separator();
        ScrollArea::vertical()
            .id_salt(("slack-composer", &draft))
            .max_height(48.0)
            .min_scrolled_height(0.0)
            .show(ui, |ui| {
                ui.add(
                    TextEdit::multiline(text)
                        .hint_text(if thread {
                            "Reply to this thread"
                        } else {
                            "Write a message"
                        })
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .char_limit(4000),
                );
            });
        let send = ui
            .with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled(
                    !busy && !text.trim().is_empty(),
                    Button::new(if thread { "Send reply" } else { "Send message" }),
                )
                .clicked()
            })
            .inner;
        if send {
            let text = text.clone();
            self.post_error = None;
            self.send(ui.ctx(), Command::Post(draft, text));
        }
    }
}

fn destination(
    ui: &mut Ui,
    palette: &Palette,
    name: &str,
    photo: Option<&str>,
    unread: bool,
    selected: bool,
) -> egui::Response {
    let label = if unread {
        RichText::new(name).strong()
    } else {
        RichText::new(name)
    };
    let button = if let Some(image) =
        photo.and_then(|photo| avatars::image(ui, palette, photo, vec2(17.0, 17.0), 4))
    {
        Button::image_and_text(image, label)
            .selected(selected)
            .frame_when_inactive(selected)
    } else {
        Button::selectable(selected, label)
    };
    let response = ui.add(button.truncate().min_size(vec2(ui.available_width(), 24.0)));
    if unread {
        response.on_hover_text(format!("{name} · unread"))
    } else {
        response.on_hover_text(name)
    }
}

fn messages(ui: &mut Ui, palette: &Palette, pin: &Pin, page: &Page) -> Option<Pin> {
    let mut opened = None;
    let mut last_day = None;
    if page.messages.is_empty() {
        status(ui, palette, "No messages yet.");
    }
    for message in &page.messages {
        ui.push_id(&message.ts, |ui| {
            let at = timestamp(&message.ts);
            if let Some(at) = at {
                let time = crate::format::local_calendar(at);
                let day = (time.tm_year, time.tm_yday);
                if last_day.replace(day) != Some(day) {
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(clock::day_title(at))
                                .small()
                                .strong()
                                .color(palette.text_secondary),
                        );
                        ui.separator();
                    });
                }
            }
            ui.horizontal_top(|ui| {
                avatar(ui, palette, message);
                ui.vertical(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(message.author()).strong().color(palette.text));
                        if let Some(at) = at {
                            ui.label(
                                RichText::new(clock::clock_time(at))
                                    .small()
                                    .color(palette.text_secondary),
                            );
                        }
                    });
                    if !message.text.is_empty() {
                        ui.add(
                            egui::Label::new(message_text(&message.text))
                                .wrap()
                                .selectable(true),
                        );
                    }
                    if pin.thread.is_none()
                        && !matches!(
                            message.subtype.as_deref(),
                            Some("channel_join" | "channel_leave")
                        )
                    {
                        let label = match message.reply_count {
                            0 => "Open thread".to_owned(),
                            1 => "1 reply".to_owned(),
                            count => format!("{count} replies"),
                        };
                        if ui
                            .small_button(RichText::new(label).color(palette.text_secondary))
                            .clicked()
                        {
                            let root = message.thread_ts.as_deref().unwrap_or(&message.ts);
                            opened = Some(Pin::thread(&pin.team, &pin.channel, root));
                        }
                    }
                });
            });
            ui.add_space(6.0);
        });
    }
    opened
}

fn avatar(ui: &mut Ui, palette: &Palette, message: &Message) {
    let size = vec2(30.0, 30.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    if let Some(image) = message
        .photo
        .as_deref()
        .and_then(|photo| avatars::image(ui, palette, photo, size, 7))
        && matches!(
            image.load_for_size(ui.ctx(), size),
            Ok(egui::load::TexturePoll::Ready { .. })
        )
    {
        image.paint_at(ui, rect);
        return;
    }
    let initials: String = message
        .author()
        .split_whitespace()
        .take(2)
        .filter_map(|word| word.chars().next())
        .flat_map(char::to_uppercase)
        .collect();
    ui.painter().rect_filled(rect, 7, palette.grid);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initials,
        egui::FontId::proportional(11.0),
        palette.text_secondary,
    );
}
