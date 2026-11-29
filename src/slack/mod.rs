//! Native Slack reading and thread replies for the active terminal session.

mod api;
mod avatars;
mod keychain;
mod oauth;
mod panel;

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{self, Button, RichText, ScrollArea, TextEdit, Ui};
use serde::{Deserialize, Serialize};

use crate::theme::Palette;
use crate::workspace::{SessionKey, Workspace};

use self::api::{
    Account, Activity, Channel, Client, ConversationList, Latest, Message, Page, compare_ts,
};

const CLIENT_ID_KEY: &str = "slack_client_id";
const READ_POSITIONS_KEY: &str = "slack_read_positions";
const ACTIVITY_INTERVAL: Duration = Duration::from_secs(3);
const CONVERSATION_INTERVAL: Duration = Duration::from_secs(30);

/// Slack IDs stored with a terminal session. Conversation contents stay in memory.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct Pin {
    team: String,
    channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread: Option<String>,
}

impl Pin {
    fn channel(team: &str, channel: &str) -> Self {
        Self {
            team: team.to_owned(),
            channel: channel.to_owned(),
            thread: None,
        }
    }

    pub fn thread(team: &str, channel: &str, ts: &str) -> Self {
        let mut pin = Self::channel(team, channel);
        pin.thread = Some(ts.to_owned());
        pin
    }
}

type Draft = (Option<SessionKey>, Pin);

enum Command {
    Restore(String),
    Connect(String, oauth::Login),
    Channels,
    Activity(String, bool),
    History(Pin, String),
    Post(Draft, String),
}

enum Update {
    Account(Result<Option<Account>, String>),
    Channels(Result<ConversationList, String>),
    Activity(String, Option<Activity>),
    History(Pin, bool, Result<Page, String>),
    Posted(Draft, String, Result<Option<Message>, String>),
}

impl Command {
    fn run(self, client: &mut Client) -> Update {
        match self {
            Self::Restore(id) => Update::Account(client.restore(id)),
            Self::Connect(id, login) => Update::Account(client.connect(id, login)),
            Self::Channels => Update::Channels(client.channels()),
            Self::Activity(id, with_read_state) => {
                let result = client.activity(&id, with_read_state);
                Update::Activity(id, result.ok())
            }
            Self::History(pin, cursor) => {
                let page = client.messages(&pin, &cursor);
                Update::History(pin, !cursor.is_empty(), page)
            }
            Self::Post(draft, text) => {
                let result = client.post(&draft.1, text.clone());
                Update::Posted(draft, text, result)
            }
        }
    }
}

struct Worker {
    send: Sender<Command>,
    updates: Receiver<Update>,
    busy: bool,
    polling: bool,
}

impl Worker {
    fn start(ctx: egui::Context) -> Self {
        let (send, receive) = mpsc::channel::<Command>();
        let (publish, updates) = mpsc::channel();
        std::thread::spawn(move || {
            let mut client = Client::new();
            for command in receive {
                if publish.send(command.run(&mut client)).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        Self {
            send,
            updates,
            busy: false,
            polling: false,
        }
    }
}

#[derive(Default)]
struct Feed {
    page: Option<Page>,
    error: Option<String>,
    height: f32,
    scroll_offset: Option<f32>,
    prepended: bool,
    at_bottom: bool,
    jump_to_bottom: bool,
    refresh: bool,
}

pub struct Slack {
    client_id: String,
    restore: bool,
    worker: Option<Worker>,
    cancel_login: Option<Sender<()>>,
    account: Option<Account>,
    error: Option<String>,
    channels: Option<Vec<Channel>>,
    channel_error: Option<String>,
    dm_error: Option<String>,
    channel_filter: String,
    active_session: Option<SessionKey>,
    selected: Option<Pin>,
    session_selections: HashMap<SessionKey, Pin>,
    feeds: HashMap<Pin, Feed>,
    drafts: HashMap<Draft, String>,
    post_error: Option<(Draft, String)>,
    read_positions: HashMap<String, HashMap<String, String>>,
    checked: HashMap<String, Instant>,
    next_activity: Instant,
}

impl Slack {
    pub fn new(storage: Option<&dyn eframe::Storage>) -> Self {
        let client_id = storage
            .and_then(|storage| storage.get_string(CLIENT_ID_KEY))
            .filter(|id| oauth::valid_client_id(id))
            .unwrap_or_default();
        Self {
            restore: !client_id.is_empty(),
            client_id,
            worker: None,
            cancel_login: None,
            account: None,
            error: None,
            channels: None,
            channel_error: None,
            dm_error: None,
            channel_filter: String::new(),
            active_session: None,
            selected: None,
            session_selections: HashMap::new(),
            feeds: HashMap::new(),
            drafts: HashMap::new(),
            post_error: None,
            read_positions: storage
                .and_then(|storage| storage.get_string(READ_POSITIONS_KEY))
                .and_then(|value| serde_json::from_str(&value).ok())
                .unwrap_or_default(),
            checked: HashMap::new(),
            next_activity: Instant::now() + ACTIVITY_INTERVAL,
        }
    }

    pub fn save(&self, storage: &mut dyn eframe::Storage) {
        if oauth::valid_client_id(self.client_id.trim()) {
            storage.set_string(CLIENT_ID_KEY, self.client_id.trim().to_owned());
        }
        if let Ok(positions) = serde_json::to_string(&self.read_positions) {
            storage.set_string(READ_POSITIONS_KEY, positions);
        }
    }

    fn busy(&self) -> bool {
        self.worker.as_ref().is_some_and(|worker| worker.busy)
    }

    fn send(&mut self, ctx: &egui::Context, command: Command) -> bool {
        let worker = self
            .worker
            .get_or_insert_with(|| Worker::start(ctx.clone()));
        if worker.busy {
            return false;
        }
        if worker.send.send(command).is_err() {
            self.worker_failed();
            return false;
        }
        worker.busy = true;
        true
    }

    fn worker_failed(&mut self) {
        self.worker = None;
        self.cancel_login = None;
        self.account = None;
        self.clear_conversations();
        self.error =
            Some("The Slack connection stopped. Reopen the panel to restore it.".to_owned());
        self.restore = oauth::valid_client_id(&self.client_id);
    }

    fn clear_conversations(&mut self) {
        self.channels = None;
        self.channel_error = None;
        self.dm_error = None;
        self.channel_filter.clear();
        self.active_session = None;
        self.selected = None;
        self.session_selections.clear();
        self.feeds.clear();
        self.drafts.clear();
        self.post_error = None;
        self.checked.clear();
    }

    pub fn tick(&mut self) {
        let Some(worker) = &mut self.worker else {
            return;
        };
        let update = match worker.updates.try_recv() {
            Ok(update) => update,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.worker_failed();
                return;
            }
        };
        if matches!(&update, Update::Activity(..)) {
            worker.polling = false;
        } else {
            worker.busy = false;
        }
        match update {
            Update::Account(result) => {
                self.cancel_login = None;
                match result {
                    Ok(Some(account)) => {
                        if self
                            .account
                            .as_ref()
                            .is_some_and(|previous| account_key(previous) != account_key(&account))
                        {
                            self.clear_conversations();
                        }
                        self.channels = None;
                        self.channel_error = None;
                        self.dm_error = None;
                        self.account = Some(account);
                        self.error = None;
                    }
                    Ok(None) => (),
                    Err(error) => self.error = Some(error),
                }
            }
            Update::Channels(result) => match result {
                Ok(list) => {
                    self.dm_error = list.dm_error;
                    self.channels = Some(list.channels);
                    self.channel_error = None;
                }
                Err(error) => self.channel_error = Some(error),
            },
            Update::Activity(id, Some(activity)) => self.update_activity(&id, activity),
            Update::Activity(_, None) => (),
            Update::History(pin, more, result) => {
                let thread = pin.thread.is_some();
                if pin.thread.is_none()
                    && !more
                    && let Ok(page) = &result
                    && let Some(message) = page.messages.last()
                    && let Some(channel) = self
                        .channels
                        .iter_mut()
                        .flatten()
                        .find(|channel| channel.id == pin.channel)
                    && channel
                        .activity
                        .latest
                        .as_ref()
                        .is_none_or(|latest| compare_ts(&message.ts, &latest.ts).is_gt())
                {
                    channel.activity.latest = Some(Latest {
                        ts: message.ts.clone(),
                    });
                }
                let feed = self.feeds.entry(pin).or_default();
                match result {
                    Ok(mut page) => {
                        page.sort();
                        if let Some(existing) = feed.page.as_mut().filter(|_| more) {
                            existing.append(page);
                            feed.prepended = true;
                        } else if let Some(existing) = feed.page.as_mut().filter(|_| !thread) {
                            existing.refresh(page);
                        } else {
                            feed.page = Some(page);
                        }
                        feed.error = None;
                    }
                    Err(error) => feed.error = Some(error),
                }
            }
            Update::Posted(draft, text, result) => match result {
                Ok(message) => {
                    self.post_error = None;
                    if self.drafts.get(&draft) == Some(&text) {
                        self.drafts.remove(&draft);
                    }
                    if let Some(feed) = self
                        .feeds
                        .get_mut(&draft.1)
                        .filter(|feed| feed.page.is_some())
                        && let Some(message) = message
                    {
                        if let Some(page) = &mut feed.page {
                            page.add_message(message);
                        }
                        feed.jump_to_bottom = true;
                    } else {
                        self.feeds.remove(&draft.1);
                    }
                }
                Err(error) => self.post_error = Some((draft, error)),
            },
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, workspace: &mut Workspace) {
        if std::mem::take(&mut self.restore) {
            self.send(ui.ctx(), Command::Restore(self.client_id.clone()));
        }
        let palette = Palette::for_ui(ui);
        if let Some(account) = self.account.clone() {
            self.connected(ui, &palette, workspace, &account);
            return;
        }
        ScrollArea::vertical()
            .id_salt("slack-panel")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("Slack");
                    if self.busy() {
                        ui.spinner();
                    }
                });
                if let Some(error) = &self.error {
                    status(ui, &palette, error);
                }
                self.connect(ui, &palette);
            });
    }

    fn connect(&mut self, ui: &mut Ui, palette: &Palette) {
        if self.busy() {
            if self.cancel_login.is_some() {
                status(
                    ui,
                    palette,
                    "Finish connecting in your browser, then return to CAMUX.",
                );
                if ui.button("Cancel sign-in").clicked() {
                    self.cancel_login = None;
                }
            } else {
                status(ui, palette, "Checking the Slack connection…");
            }
            return;
        }

        status(
            ui,
            palette,
            "Enter the Client ID from your workspace’s CAMUX Slack app.",
        );
        ui.add(
            TextEdit::singleline(&mut self.client_id)
                .hint_text("Slack Client ID")
                .char_limit(80),
        );
        ui.horizontal_wrapped(|ui| {
            let id = self.client_id.trim();
            if ui
                .add_enabled(oauth::valid_client_id(id), Button::new("Connect Slack"))
                .clicked()
            {
                self.start_login(ui.ctx());
            }
            ui.hyperlink_to("Slack app settings", "https://api.slack.com/apps");
        });
        ui.collapsing("Workspace setup", |ui| {
            status(ui, palette, "Create a Slack app from integrations/slack/manifest.json in the CAMUX repository. Your workspace may require app approval.");
            ui.label("OAuth redirect URL");
            if ui.button(oauth::REDIRECT).on_hover_text("Copy redirect URL").clicked() {
                ui.ctx().copy_text(oauth::REDIRECT.to_owned());
            }
        });
    }

    fn start_login(&mut self, ctx: &egui::Context) {
        let id = self.client_id.trim();
        match oauth::Login::start(id) {
            Ok((login, cancel, url)) => {
                self.error = None;
                self.client_id = id.to_owned();
                if self.send(ctx, Command::Connect(self.client_id.clone(), login)) {
                    self.cancel_login = Some(cancel);
                    ctx.open_url(egui::OpenUrl::new_tab(url));
                }
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn follow_session(&mut self, session: Option<SessionKey>, pins: &[Pin], team: &str) {
        if session == self.active_session {
            return;
        }
        if let Some(previous) = self.active_session
            && let Some(selected) = &self.selected
        {
            self.session_selections.insert(previous, selected.clone());
        }
        self.active_session = session;
        // Remember each terminal's last conversation. On the first visit,
        // prefer a session pin and keep the current chat if there is no pin.
        if let Some(selected) = session
            .and_then(|session| self.session_selections.get(&session))
            .or_else(|| pins.iter().find(|pin| pin.team == team))
        {
            self.selected = Some(selected.clone());
        }
    }

    fn channel(&self, id: &str) -> Option<&Channel> {
        self.channels
            .iter()
            .flatten()
            .find(|channel| channel.id == id)
    }

    fn seen(&self, account: &Account, channel: &str) -> Option<&str> {
        self.read_positions
            .get(&account_key(account))?
            .get(channel)
            .map(String::as_str)
    }

    fn mark_seen(&mut self, account: &Account, channel: &str, ts: &str) -> bool {
        let positions = self.read_positions.entry(account_key(account)).or_default();
        if positions
            .get(channel)
            .is_none_or(|seen| compare_ts(ts, seen).is_gt())
        {
            positions.insert(channel.to_owned(), ts.to_owned());
            true
        } else {
            false
        }
    }

    fn poll_activity(&mut self, ctx: &egui::Context, visible: &[String]) {
        if visible.is_empty()
            || self
                .worker
                .as_ref()
                .is_none_or(|worker| worker.busy || worker.polling)
        {
            return;
        }
        let now = Instant::now();
        if let Some(wait) = self.next_activity.checked_duration_since(now) {
            ctx.request_repaint_after(wait);
            return;
        }
        let next = visible.iter().min_by_key(|id| self.checked.get(*id));
        let Some(id) = next else { return };
        if let Some(checked) = self.checked.get(id)
            && let Some(wait) = (*checked + CONVERSATION_INTERVAL).checked_duration_since(now)
        {
            ctx.request_repaint_after(wait);
            return;
        }
        let Some(channel) = self.channel(id) else {
            return;
        };
        let include_read_state = channel.is_dm() || channel.activity.slack_unread().is_some();
        let worker = self.worker.as_mut().unwrap();
        if worker
            .send
            .send(Command::Activity(id.clone(), include_read_state))
            .is_ok()
        {
            worker.polling = true;
            self.next_activity = now + ACTIVITY_INTERVAL;
            self.checked.insert(id.clone(), now);
        } else {
            self.worker_failed();
        }
    }

    fn update_activity(&mut self, id: &str, mut activity: Activity) {
        let Some(account) = self.account.clone() else {
            return;
        };
        let Some(channel) = self
            .channels
            .iter_mut()
            .flatten()
            .find(|channel| channel.id == id)
        else {
            return;
        };
        if let Some(previous) = &channel.activity.latest
            && activity
                .latest
                .as_ref()
                .is_none_or(|latest| compare_ts(&latest.ts, &previous.ts).is_lt())
        {
            activity.latest = Some(Latest {
                ts: previous.ts.clone(),
            });
        }
        let latest = activity.latest.as_ref().map(|latest| latest.ts.clone());
        let has_slack_state = activity.slack_unread().is_some();
        channel.activity = activity;
        let Some(latest) = latest else { return };
        if !has_slack_state && self.seen(&account, id).is_none() {
            // The first observation establishes a baseline when Slack omits
            // the account's read cursor for a channel.
            self.mark_seen(&account, id, &latest);
        }
        let pin = Pin::channel(&account.id, id);
        if let Some(feed) = self.feeds.get_mut(&pin)
            && feed.page.as_ref().is_some_and(|page| {
                page.messages
                    .last()
                    .is_none_or(|message| compare_ts(&latest, &message.ts).is_gt())
            })
        {
            feed.refresh = true;
        }
    }
}

fn account_key(account: &Account) -> String {
    format!("{}/{}", account.id, account.user_id)
}

fn unread(activity: &Activity, seen: Option<&str>) -> bool {
    if let Some(latest) = &activity.latest {
        if seen.is_some_and(|ts| compare_ts(&latest.ts, ts).is_le()) {
            return false;
        }
        return activity.slack_unread().unwrap_or(seen.is_some());
    }
    activity.slack_unread().unwrap_or(false)
}

fn status(ui: &mut Ui, palette: &Palette, text: &str) {
    ui.label(RichText::new(text).color(palette.text_secondary));
}

fn timestamp(ts: &str) -> Option<i64> {
    ts.split('.').next()?.parse().ok()
}

fn message_text(mut text: &str) -> String {
    let mut rendered = String::with_capacity(text.len());
    while let Some((before, rest)) = text.split_once('<') {
        rendered.push_str(before);
        let Some((reference, after)) = rest.split_once('>') else {
            rendered.push('<');
            text = rest;
            break;
        };
        let (target, label) = reference.split_once('|').unwrap_or((reference, reference));
        match target.as_bytes().first() {
            Some(b'#' | b'!' | b'@') => {
                if target.starts_with('#') && target != label {
                    rendered.push('#');
                }
                rendered.push_str(label.strip_prefix('!').unwrap_or(label));
            }
            _ if target.starts_with("https://")
                || target.starts_with("http://")
                || target.starts_with("mailto:") =>
            {
                rendered.push_str(label.strip_prefix("mailto:").unwrap_or(label));
            }
            _ => {
                rendered.push('<');
                rendered.push_str(reference);
                rendered.push('>');
            }
        }
        text = after;
    }
    rendered.push_str(text);
    rendered
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::Launch;
    use egui_kittest::{Harness, kittest::Queryable as _};
    use serde_json::json;

    #[test]
    fn switching_terminals_keeps_or_restores_the_conversation() {
        let ctx = egui::Context::default();
        let session = || {
            let mut workspace = Workspace::new(Launch::command("/bin/cat", &[]), None, None);
            workspace.start(&ctx);
            workspace.active_slack_session().unwrap().0
        };
        let (first, second, pinned) = (session(), session(), session());
        let team = "T123";
        let channel = Pin::channel(team, "C123");
        let direct = Pin::channel(team, "D456");
        let pin = Pin::thread(team, "C789", "1795712400.000002");
        let mut slack = Slack::new(None);
        slack.follow_session(Some(first), &[], team);
        slack.selected = Some(channel.clone());

        slack.follow_session(Some(second), &[], team);
        assert_eq!(slack.selected.as_ref(), Some(&channel));
        slack.selected = Some(direct.clone());
        slack.follow_session(Some(first), &[], team);
        assert_eq!(slack.selected.as_ref(), Some(&channel));
        slack.follow_session(Some(pinned), std::slice::from_ref(&pin), team);
        assert_eq!(slack.selected.as_ref(), Some(&pin));
        slack.follow_session(Some(second), &[], team);
        assert_eq!(slack.selected.as_ref(), Some(&direct));
        slack.follow_session(None, &[], team);
        assert_eq!(slack.selected.as_ref(), Some(&direct));
    }

    #[test]
    fn unread_uses_slack_state_and_the_last_message_seen_in_camux() {
        let activity: Activity = serde_json::from_value(json!({
            "latest": {"ts": "1795712400.000002"}, "unread_count_display": 1
        }))
        .unwrap();
        assert!(unread(&activity, None));
        assert!(!unread(&activity, Some("1795712400.000002")));
        let activity: Activity = serde_json::from_value(json!({
            "latest": {"ts": "1795712400.000002"}
        }))
        .unwrap();
        assert!(!unread(&activity, None));
        assert!(unread(&activity, Some("1795712400.000001")));
    }

    #[test]
    fn opens_a_thread_and_sends_only_an_explicit_reply() {
        let (send, commands) = mpsc::channel();
        let (publish, updates) = mpsc::channel();
        let mut slack = Slack::new(None);
        slack.restore = false;
        slack.next_activity = Instant::now() + Duration::from_secs(3600);
        slack.worker = Some(Worker {
            send,
            updates,
            busy: false,
            polling: false,
        });
        slack.account = Some(
            serde_json::from_value(json!({
                "id": "T123", "name": "Engineering", "user_id": "U123"
            }))
            .unwrap(),
        );
        slack.channels = Some(
            serde_json::from_value(json!([
                { "id": "C123", "name": "camux" },
                { "id": "D456", "is_im": true, "user": "U456" }
            ]))
            .unwrap(),
        );
        slack.selected = Some(Pin::channel("T123", "C123"));
        let workspace = Workspace::new(Launch::default(), None, None);
        let mut harness = Harness::builder()
            .with_size(egui::vec2(430.0, 520.0))
            .build_ui_state(
                |ui, (slack, workspace)| {
                    slack.tick();
                    slack.ui(ui, workspace);
                },
                (slack, workspace),
            );
        let channel = Pin::channel("T123", "C123");
        let Command::History(requested, cursor) = commands.try_recv().unwrap() else {
            panic!("expected channel history")
        };
        assert_eq!(requested, channel);
        assert!(cursor.is_empty());
        let root = json!({"ts": "1795712400.000001", "text": "Review the CAMUX release", "reply_count": 1});
        let page = serde_json::from_value(json!({"messages": [
            {"ts": "1795712401.000001", "text": "Latest channel message"}, root.clone()
        ]}))
        .unwrap();
        publish
            .send(Update::History(channel.clone(), false, Ok(page)))
            .unwrap();
        harness.run();
        let channels = harness.get_by_label("Channels").rect();
        let dms = harness.get_by_label("Direct messages").rect();
        let older = harness.get_by_label("Review the CAMUX release").rect();
        let latest = harness.get_by_label("Latest channel message").rect();
        assert!(channels.top() < dms.top() && dms.left() < latest.left());
        assert!(older.top() < latest.top());
        assert!(harness.get_by_label("Send message").rect().top() > latest.top());

        harness.get_by_label("1 reply").click();
        harness.run_steps(3);
        let Command::History(thread, _) = commands.try_recv().unwrap() else {
            panic!("expected thread history")
        };
        assert_eq!(thread, Pin::thread("T123", "C123", "1795712400.000001"));
        let thread_page = serde_json::from_value(json!({"messages": [root]})).unwrap();
        publish
            .send(Update::History(thread.clone(), false, Ok(thread_page)))
            .unwrap();
        harness.run();
        let draft = (None, thread);
        let text = "Ready to review.".to_owned();
        harness
            .state_mut()
            .0
            .drafts
            .insert(draft.clone(), text.clone());
        harness.run();
        assert!(matches!(commands.try_recv(), Err(TryRecvError::Empty)));
        harness.get_by_label("Send reply").click();
        harness.run_steps(3);
        let Command::Post(to, sent) = commands.try_recv().unwrap() else {
            panic!("expected a reply")
        };
        assert_eq!(to, draft);
        assert_eq!(sent, text);
        publish
            .send(Update::Posted(to, sent, Err("Try again.".into())))
            .unwrap();
        harness.run();
        harness.get_by_label("Try again.");
        assert_eq!(harness.state().0.drafts.get(&draft), Some(&text));

        harness.get_by_label("Send reply").click();
        harness.run_steps(3);
        let Command::Post(to, sent) = commands.try_recv().unwrap() else {
            panic!("expected the retry")
        };
        let posted = serde_json::from_value(json!({
            "ts": "1795712401.000001", "text": sent
        }))
        .unwrap();
        publish
            .send(Update::Posted(to, sent, Ok(Some(posted))))
            .unwrap();
        harness.run();
        harness.get_by_label(&text);
        assert!(
            harness
                .state()
                .0
                .drafts
                .get(&draft)
                .is_none_or(String::is_empty)
        );

        harness.get_by_label("Back to conversation").click();
        harness.run();
        let channel_draft = (None, channel);
        let text = "Top-level channel message";
        harness
            .state_mut()
            .0
            .drafts
            .insert(channel_draft.clone(), text.to_owned());
        harness.run();
        harness.get_by_label("Send message").click();
        harness.run_steps(3);
        let Command::Post(to, sent) = commands.try_recv().unwrap() else {
            panic!("expected a channel message")
        };
        assert_eq!(to, channel_draft);
        assert_eq!(sent, text);
    }
}
