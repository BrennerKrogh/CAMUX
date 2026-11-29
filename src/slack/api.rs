use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{Pin, keychain, oauth};

const API: &str = "https://slack.com/api";

#[derive(Clone, Deserialize, Serialize)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub user_id: String,
}

#[derive(Deserialize, Serialize)]
struct Credentials {
    account: Account,
    access: String,
    refresh: Option<String>,
    expires_at: Option<u64>,
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    token_type: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

impl Credentials {
    fn set_token(&mut self, token: Token) -> Result<(), String> {
        if token.access_token.is_empty() || token.token_type.as_deref().is_some_and(|t| t != "user")
        {
            return Err("Slack did not return a user token. Check the app's user scopes.".into());
        }
        self.access = token.access_token;
        self.refresh = token.refresh_token;
        self.expires_at = token
            .expires_in
            .map(|seconds| now().saturating_add(seconds));
        Ok(())
    }

    fn save(&self, client_id: &str) -> Result<(), String> {
        let bytes = serde_json::to_vec(self).map_err(|_| "Could not encode Slack credentials.")?;
        keychain::save(client_id, &bytes)
    }
}

#[derive(Deserialize)]
pub struct Channel {
    pub id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    is_im: bool,
    #[serde(default)]
    is_mpim: bool,
    user: Option<String>,
    purpose: Option<Value>,
    #[serde(flatten)]
    pub activity: Activity,
    #[serde(skip)]
    profile: Option<Profile>,
}

impl Channel {
    pub fn is_dm(&self) -> bool {
        self.is_im || self.is_mpim
    }

    pub fn label(&self) -> String {
        if !self.is_dm() {
            return format!("# {}", self.name);
        }
        if let Some(profile) = &self.profile {
            return profile.name.clone();
        }
        if self.is_mpim {
            if let Some(members) = self
                .purpose
                .as_ref()
                .and_then(|purpose| purpose["value"].as_str())
                .and_then(|text| text.strip_prefix("Group messaging with: "))
            {
                return members.replace('@', "");
            }
            let name = self.name.strip_prefix("mpdm-").unwrap_or(&self.name);
            let name = name
                .rsplit_once('-')
                .filter(|(_, suffix)| suffix.bytes().all(|b| b.is_ascii_digit()))
                .map_or(name, |(people, _)| people);
            return if name.is_empty() {
                "Group message".to_owned()
            } else {
                name.replace("--", ", ")
            };
        }
        self.user
            .clone()
            .unwrap_or_else(|| "Direct message".to_owned())
    }

    pub fn photo(&self) -> Option<&str> {
        self.profile.as_ref()?.photo.as_deref()
    }
}

pub struct ConversationList {
    pub channels: Vec<Channel>,
    pub dm_error: Option<String>,
}

#[derive(Default, Deserialize)]
pub struct Activity {
    pub latest: Option<Latest>,
    pub last_read: Option<String>,
    unread_count_display: Option<usize>,
    unread_count: Option<usize>,
}

#[derive(Deserialize)]
pub struct Latest {
    pub ts: String,
}

impl Activity {
    pub fn slack_unread(&self) -> Option<bool> {
        self.unread_count_display
            .or(self.unread_count)
            .map(|count| count > 0)
            .or_else(|| {
                Some(compare_ts(&self.latest.as_ref()?.ts, self.last_read.as_deref()?).is_gt())
            })
    }
}

pub fn compare_ts(left: &str, right: &str) -> std::cmp::Ordering {
    let seconds = |ts: &str| {
        ts.split('.')
            .next()
            .and_then(|value| value.parse::<u64>().ok())
    };
    seconds(left)
        .cmp(&seconds(right))
        .then_with(|| left.cmp(right))
}

#[derive(Clone)]
struct Profile {
    name: String,
    photo: Option<String>,
}

impl Profile {
    fn from_user(user: &Value) -> Option<Self> {
        let name = [
            "/profile/display_name",
            "/profile/real_name",
            "/real_name",
            "/name",
            "/id",
        ]
        .into_iter()
        .find_map(|field| {
            user.pointer(field)?
                .as_str()
                .filter(|name| !name.is_empty())
        })?;
        Some(Self {
            name: name.to_owned(),
            photo: user
                .pointer("/profile/image_48")
                .and_then(Value::as_str)
                .and_then(slack_photo),
        })
    }
}

fn slack_photo(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    let host = url.host_str()?;
    (url.scheme() == "https" && (host == "slack-edge.com" || host.ends_with(".slack-edge.com")))
        .then(|| url.into())
}

#[derive(Default, Deserialize)]
struct Metadata {
    #[serde(default)]
    next_cursor: String,
}

#[derive(Deserialize)]
struct ChannelList {
    channels: Vec<Channel>,
    #[serde(default)]
    response_metadata: Metadata,
}

#[derive(Deserialize)]
struct UserList {
    members: Vec<Value>,
    #[serde(default)]
    response_metadata: Metadata,
}

#[derive(Default, Deserialize)]
pub struct Page {
    pub messages: Vec<Message>,
    #[serde(default)]
    response_metadata: Metadata,
}

impl Page {
    pub fn cursor(&self) -> Option<&str> {
        let cursor = &self.response_metadata.next_cursor;
        (!cursor.is_empty()).then_some(cursor)
    }

    pub fn append(&mut self, mut page: Self) {
        self.response_metadata = page.response_metadata;
        self.messages.append(&mut page.messages);
        self.sort();
        self.messages.dedup_by(|a, b| a.ts == b.ts);
    }

    pub fn sort(&mut self) {
        self.messages.sort_by(|a, b| compare_ts(&a.ts, &b.ts));
    }

    pub fn refresh(&mut self, mut page: Self) {
        // A refreshed latest page can overlap previously loaded history. Keep
        // the older rows and their pagination cursor when the pages connect.
        if let Some(first) = page.messages.first().map(|message| message.ts.clone())
            && self.messages.iter().any(|message| message.ts == first)
        {
            let older = self
                .messages
                .drain(..)
                .take_while(|message| compare_ts(&message.ts, &first).is_lt());
            page.messages.splice(..0, older);
            page.response_metadata = std::mem::take(&mut self.response_metadata);
        }
        *self = page;
    }

    pub fn add_message(&mut self, reply: Message) {
        if !self.messages.iter().any(|message| message.ts == reply.ts) {
            self.messages.push(reply);
            self.sort();
        }
    }
}

#[derive(Deserialize)]
pub struct Message {
    pub ts: String,
    pub thread_ts: Option<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub reply_count: usize,
    pub subtype: Option<String>,
    user: Option<String>,
    username: Option<String>,
    bot_profile: Option<Value>,
    #[serde(skip)]
    display_name: Option<String>,
    #[serde(skip)]
    pub photo: Option<String>,
}

impl Message {
    pub fn author(&self) -> &str {
        self.display_name
            .as_deref()
            .or(self.username.as_deref())
            .or(self.user.as_deref())
            .unwrap_or("Slack")
    }
}

pub struct Client {
    agent: ureq::Agent,
    credentials: Option<(String, Credentials)>,
    unsaved_refresh: bool,
    blocked: HashMap<&'static str, Instant>,
    profiles: HashMap<String, Profile>,
    directory_loaded: bool,
}

impl Client {
    pub fn new() -> Self {
        Self {
            agent: ureq::Agent::config_builder()
                .http_status_as_error(false)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(12)))
                .build()
                .into(),
            credentials: None,
            unsaved_refresh: false,
            blocked: HashMap::new(),
            profiles: HashMap::new(),
            directory_loaded: false,
        }
    }

    pub fn restore(&mut self, client_id: String) -> Result<Option<Account>, String> {
        let Some(bytes) = keychain::load(&client_id)? else {
            return Ok(None);
        };
        let credentials: Credentials = serde_json::from_slice(&bytes)
            .map_err(|_| "Slack's saved credentials are invalid. Connect Slack again.")?;
        let account = credentials.account.clone();
        self.credentials = Some((client_id, credentials));
        Ok(Some(account))
    }

    pub fn connect(
        &mut self,
        client_id: String,
        login: oauth::Login,
    ) -> Result<Option<Account>, String> {
        let Some(grant) = login.wait()? else {
            return Ok(None);
        };
        let result = self.exchange(&client_id, &grant.code, &grant.verifier);
        if grant.canceled() {
            grant.finish("Sign-in was canceled. Return to CAMUX.");
            return Ok(None);
        }
        let result = result.and_then(|credentials| {
            credentials.save(&client_id)?;
            Ok(credentials)
        });
        grant.finish(if result.is_ok() {
            "Slack is connected. You can close this tab and return to CAMUX."
        } else {
            "Slack could not connect. Return to CAMUX for details."
        });
        let credentials = result?;
        let account = credentials.account.clone();
        self.credentials = Some((client_id, credentials));
        self.unsaved_refresh = false;
        self.profiles.clear();
        self.directory_loaded = false;
        Ok(Some(account))
    }

    fn exchange(
        &mut self,
        client_id: &str,
        code: &str,
        verifier: &str,
    ) -> Result<Credentials, String> {
        let response = self.oauth(&[
            ("client_id", client_id),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", oauth::REDIRECT),
        ])?;
        initial_credentials(response)
    }

    fn token(&mut self) -> Result<String, String> {
        let (client_id, credentials) = self.credentials.as_ref().ok_or("Connect Slack first.")?;
        if self.unsaved_refresh {
            credentials.save(client_id)?;
            self.unsaved_refresh = false;
        }
        if credentials
            .expires_at
            .is_none_or(|expiry| expiry > now().saturating_add(60))
        {
            return Ok(credentials.access.clone());
        }
        let refresh = credentials.refresh.clone().ok_or(
            "Slack authorization expired. Use Connection → Update permissions to sign in again.",
        )?;
        let client_id = client_id.clone();
        let response = self.oauth(&[
            ("client_id", &client_id),
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh),
        ])?;
        let token = response
            .get("authed_user")
            .filter(|user| user.get("access_token").is_some());
        let token = parse(token.cloned().unwrap_or(response))?;
        let (_, credentials) = self.credentials.as_mut().ok_or("Connect Slack first.")?;
        credentials.set_token(token)?;
        self.unsaved_refresh = true;
        credentials.save(&client_id)?;
        self.unsaved_refresh = false;
        Ok(credentials.access.clone())
    }

    pub fn channels(&mut self) -> Result<ConversationList, String> {
        let token = self.token()?;
        let mut channels = self.list_channels(&token, "public_channel,private_channel")?;
        let dm_error = match self.list_channels(&token, "im,mpim") {
            Ok(mut dms) => {
                if dms.iter().any(|dm| dm.user.is_some()) && !self.directory_loaded {
                    self.directory_loaded = self.load_profiles(&token).is_ok();
                }
                for dm in &mut dms {
                    dm.profile = dm
                        .user
                        .as_ref()
                        .and_then(|id| self.profiles.get(id))
                        .cloned();
                }
                channels.extend(dms);
                None
            }
            Err(error) => Some(error),
        };
        channels.sort_by_cached_key(|channel| channel.label().to_lowercase());
        Ok(ConversationList { channels, dm_error })
    }

    fn list_channels(&mut self, token: &str, types: &str) -> Result<Vec<Channel>, String> {
        let mut channels = Vec::new();
        let mut cursor = String::new();
        loop {
            let list: ChannelList = self.get(
                "users.conversations",
                token,
                &[
                    ("types", types),
                    ("exclude_archived", "true"),
                    ("limit", "200"),
                    ("cursor", &cursor),
                ],
            )?;
            channels.extend(list.channels);
            let next = list.response_metadata.next_cursor;
            if next.is_empty() || next == cursor {
                break;
            }
            cursor = next;
        }
        Ok(channels)
    }

    fn load_profiles(&mut self, token: &str) -> Result<(), String> {
        let mut cursor = String::new();
        loop {
            let users: UserList = self.get(
                "users.list",
                token,
                &[("limit", "200"), ("cursor", &cursor)],
            )?;
            for user in users.members {
                if let Some((id, profile)) = user["id"].as_str().zip(Profile::from_user(&user)) {
                    self.profiles.insert(id.to_owned(), profile);
                }
            }
            let next = users.response_metadata.next_cursor;
            if next.is_empty() || next == cursor {
                return Ok(());
            }
            cursor = next;
        }
    }

    pub fn activity(&mut self, id: &str, with_read_state: bool) -> Result<Activity, String> {
        let token = self.token()?;
        let mut activity: Activity = if with_read_state {
            let value: Value = self.get("conversations.info", &token, &[("channel", id)])?;
            parse(value.get("channel").cloned().unwrap_or_default())?
        } else {
            Activity::default()
        };
        if activity.latest.is_none() {
            let page: Page = self.get(
                "conversations.history",
                &token,
                &[("channel", id), ("limit", "1")],
            )?;
            activity.latest = page
                .messages
                .into_iter()
                .next()
                .map(|message| Latest { ts: message.ts });
        }
        Ok(activity)
    }

    pub fn messages(&mut self, pin: &Pin, cursor: &str) -> Result<Page, String> {
        let token = self.token()?;
        let mut args = vec![("channel", pin.channel.as_str()), ("limit", "15")];
        if !cursor.is_empty() {
            args.push(("cursor", cursor));
        }
        let method = if let Some(ts) = &pin.thread {
            args.push(("ts", ts));
            "conversations.replies"
        } else {
            "conversations.history"
        };
        let mut page: Page = self.get(method, &token, &args)?;
        page.sort();
        self.resolve_authors(&token, &mut page.messages);
        Ok(page)
    }

    pub fn post(&mut self, pin: &Pin, text: String) -> Result<Option<Message>, String> {
        let token = self.token()?;
        let method = "chat.postMessage";
        self.check_rate(method)?;
        let mut payload = json!({
            "channel": pin.channel,
            "text": text,
            "mrkdwn": false,
            "unfurl_links": false,
            "unfurl_media": false,
        });
        if let Some(ts) = &pin.thread {
            payload["thread_ts"] = json!(ts);
        }
        let response = self
            .agent
            .post(format!("{API}/{method}"))
            .header("Authorization", format!("Bearer {token}"))
            .send_json(payload)
            .map_err(
                |_| "Slack did not confirm the message. Refresh the conversation before retrying.",
            )?;
        let value = self.response(method, response)?;
        let mut message = value
            .get("message")
            .cloned()
            .and_then(|message| parse::<Message>(message).ok());
        if let Some(message) = &mut message {
            self.resolve_authors(&token, std::slice::from_mut(message));
            message.display_name = Some("You".to_owned());
        }
        Ok(message)
    }

    fn resolve_authors(&mut self, token: &str, messages: &mut [Message]) {
        let user_id = self
            .credentials
            .as_ref()
            .map(|(_, credentials)| credentials.account.user_id.clone());
        let mut lookup = true;
        for message in messages {
            let Some(id) = &message.user else {
                if let Some(bot) = &message.bot_profile {
                    message.display_name = bot["name"].as_str().map(str::to_owned);
                    message.photo = bot
                        .pointer("/icons/image_48")
                        .and_then(Value::as_str)
                        .and_then(slack_photo);
                }
                continue;
            };
            if lookup && !self.profiles.contains_key(id) {
                match self.get::<Value>("users.info", token, &[("user", id)]) {
                    Ok(info) => {
                        if let Some(profile) = Profile::from_user(&info["user"]) {
                            self.profiles.insert(id.clone(), profile);
                        }
                    }
                    Err(_) => lookup = false,
                }
            }
            let profile = self.profiles.get(id);
            message.photo = profile.and_then(|profile| profile.photo.clone());
            message.display_name = if user_id.as_ref() == Some(id) {
                Some("You".to_owned())
            } else {
                profile.map(|profile| profile.name.clone())
            };
        }
    }

    fn get<T: DeserializeOwned>(
        &mut self,
        method: &'static str,
        token: &str,
        args: &[(&str, &str)],
    ) -> Result<T, String> {
        self.check_rate(method)?;
        let response = self
            .agent
            .get(format!("{API}/{method}"))
            .header("Authorization", format!("Bearer {token}"))
            .query_pairs(args.iter().copied())
            .call()
            .map_err(|_| "Could not reach Slack. Check your connection and try again.")?;
        parse(self.response(method, response)?)
    }

    fn oauth(&mut self, args: &[(&str, &str)]) -> Result<Value, String> {
        let method = "oauth.v2.access";
        self.check_rate(method)?;
        let response = self
            .agent
            .post(format!("{API}/{method}"))
            .send_form(args.iter().copied())
            .map_err(|_| "Could not reach Slack to authorize CAMUX.")?;
        self.response(method, response)
    }

    fn response(
        &mut self,
        method: &'static str,
        mut response: ureq::http::Response<ureq::Body>,
    ) -> Result<Value, String> {
        let status = response.status();
        if status.as_u16() == 429 {
            let seconds = response
                .headers()
                .get("Retry-After")
                .and_then(|header| header.to_str().ok())
                .and_then(|header| header.parse::<u64>().ok())
                .unwrap_or(60);
            self.blocked.insert(
                method,
                Instant::now() + Duration::from_secs(seconds.clamp(1, 86_400)),
            );
            return self.check_rate(method).map(|()| Value::Null);
        }
        let failed = || {
            if method == "chat.postMessage" {
                "Slack did not confirm the message. Refresh the conversation before retrying."
                    .to_owned()
            } else {
                format!("Slack did not return a valid response ({status}).")
            }
        };
        if status.is_server_error() {
            return Err(failed());
        }
        let value: Value = response.body_mut().read_json().map_err(|_| failed())?;
        match value["ok"].as_bool() {
            Some(true) if status.is_success() => Ok(value),
            Some(false) => Err(slack_error(
                value["error"].as_str().unwrap_or("unknown_error"),
            )),
            _ => Err(failed()),
        }
    }

    fn check_rate(&self, method: &str) -> Result<(), String> {
        if let Some(until) = self.blocked.get(method)
            && let Some(wait) = until.checked_duration_since(Instant::now())
        {
            return Err(format!(
                "Slack is rate limiting this action. Try again in {}s.",
                wait.as_secs() + 1
            ));
        }
        Ok(())
    }
}

fn initial_credentials(value: Value) -> Result<Credentials, String> {
    let user = value
        .get("authed_user")
        .ok_or("Slack did not authorize a user account.")?;
    let required = |field| {
        value
            .pointer(field)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    };
    let id = required("/team/id").ok_or("Select a Slack workspace when connecting CAMUX.")?;
    let mut credentials = Credentials {
        account: Account {
            id: id.to_owned(),
            name: required("/team/name")
                .unwrap_or("Slack workspace")
                .to_owned(),
            user_id: required("/authed_user/id")
                .ok_or("Slack did not identify the authorized user.")?
                .to_owned(),
        },
        access: String::new(),
        refresh: None,
        expires_at: None,
    };
    let token = if user.get("access_token").is_some() {
        user.clone()
    } else {
        value
    };
    credentials.set_token(parse(token)?)?;
    Ok(credentials)
}

fn parse<T: DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|_| "Slack returned an unexpected response.".to_owned())
}

fn slack_error(code: &str) -> String {
    match code {
        "invalid_auth"
        | "token_expired"
        | "token_revoked"
        | "invalid_refresh_token"
        | "invalid_grant" => {
            "Slack authorization expired or was revoked. Use Connection → Update permissions."
                .into()
        }
        "missing_scope" => {
            "The Slack app is missing permissions. Check the CAMUX manifest and reconnect.".into()
        }
        "channel_not_found" | "not_in_channel" | "thread_not_found" => {
            "This conversation is unavailable to the connected Slack account.".into()
        }
        "internal_error" | "fatal_error" => {
            "Slack reported an internal error. Refresh the conversation before retrying.".into()
        }
        other
            if other.len() < 80
                && other
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'_') =>
        {
            format!("Slack could not complete the request ({other}).")
        }
        _ => "Slack could not complete the request.".into(),
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_the_authorizing_users_token() {
        let credentials = initial_credentials(json!({
            "team": { "id": "T123", "name": "Engineering" },
            "token_type": "bot",
            "access_token": "bot-token",
            "authed_user": {
                "id": "U123", "token_type": "user", "access_token": "user-token",
                "refresh_token": "rotation-token", "expires_in": 43_200
            }
        }))
        .unwrap();
        assert_eq!(credentials.account.id, "T123");
        assert_eq!(credentials.account.user_id, "U123");
        assert_eq!(credentials.access, "user-token");
        assert_eq!(credentials.refresh.as_deref(), Some("rotation-token"));
        assert!(credentials.expires_at.unwrap() > now());
    }

    #[test]
    fn reads_slack_profile_photos() {
        let profile = Profile::from_user(&json!({
            "real_name": "Pat Kim",
            "profile": {"display_name": "Pat", "image_48": "https://avatars.slack-edge.com/pat.jpg"}
        }))
        .unwrap();
        assert_eq!(profile.name, "Pat");
        assert_eq!(
            profile.photo.as_deref(),
            Some("https://avatars.slack-edge.com/pat.jpg")
        );
        assert!(slack_photo("https://slack-edge.com.example/pat.jpg").is_none());
    }
}
