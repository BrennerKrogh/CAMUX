use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{digest, rand};
use url::Url;

pub const REDIRECT: &str = "http://localhost:42639/slack/callback";
const PORT: u16 = 42639;
const SCOPES: &str = "channels:read,channels:history,groups:read,groups:history,im:read,im:history,mpim:read,mpim:history,users:read,chat:write";

pub struct Login {
    listeners: Vec<TcpListener>,
    cancel: Receiver<()>,
    state: String,
    verifier: String,
}

pub struct Grant {
    pub code: String,
    pub verifier: String,
    browser: TcpStream,
    cancel: Receiver<()>,
}

pub fn valid_client_id(id: &str) -> bool {
    id.len() <= 64
        && id.split_once('.').is_some_and(|(left, right)| {
            [left, right]
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        })
}

fn random_value() -> Result<String, String> {
    rand::generate::<[u8; 32]>(&rand::SystemRandom::new())
        .map(|value| URL_SAFE_NO_PAD.encode(value.expose()))
        .map_err(|_| "Could not generate a Slack sign-in challenge.".to_owned())
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, verifier.as_bytes()))
}

impl Login {
    pub fn start(client_id: &str) -> Result<(Self, Sender<()>, Url), String> {
        let mut listeners = Vec::new();
        for host in ["127.0.0.1", "::1"] {
            match TcpListener::bind((host, PORT)) {
                Ok(listener) => {
                    listener.set_nonblocking(true).map_err(listener_error)?;
                    listeners.push(listener);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AddrNotAvailable => (),
                Err(error) => return Err(listener_error(error)),
            }
        }
        if listeners.is_empty() {
            return Err("Could not listen for Slack sign-in on localhost.".to_owned());
        }

        let (cancel, cancellation) = mpsc::channel();
        let login = Self {
            listeners,
            cancel: cancellation,
            state: random_value()?,
            verifier: random_value()?,
        };
        let mut url = Url::parse("https://slack.com/oauth/v2/authorize").unwrap();
        url.query_pairs_mut().extend_pairs([
            ("client_id", client_id),
            ("scope", ""),
            ("user_scope", SCOPES),
            ("redirect_uri", REDIRECT),
            ("state", &login.state),
            ("code_challenge", &challenge(&login.verifier)),
            ("code_challenge_method", "S256"),
        ]);
        Ok((login, cancel, url))
    }

    pub fn wait(self) -> Result<Option<Grant>, String> {
        let deadline = Instant::now() + Duration::from_secs(300);
        while Instant::now() < deadline {
            if self.cancel.try_recv() != Err(TryRecvError::Empty) {
                return Ok(None);
            }
            for listener in &self.listeners {
                let mut browser = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
                    Err(error) => return Err(listener_error(error)),
                };
                if browser.set_nonblocking(false).is_err()
                    || browser
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .is_err()
                    || browser
                        .set_write_timeout(Some(Duration::from_secs(2)))
                        .is_err()
                {
                    continue;
                }
                let mut line = String::new();
                let read = BufReader::new((&mut browser).take(8192)).read_line(&mut line);
                match read.ok().and_then(|_| callback(&line, &self.state)) {
                    Some(Ok(code)) => {
                        if self.cancel.try_recv() != Err(TryRecvError::Empty) {
                            respond(
                                &mut browser,
                                "400 Bad Request",
                                "Sign-in was canceled. Return to CAMUX.",
                            );
                            return Ok(None);
                        }
                        return Ok(Some(Grant {
                            code,
                            verifier: self.verifier,
                            browser,
                            cancel: self.cancel,
                        }));
                    }
                    Some(Err(())) => {
                        respond(
                            &mut browser,
                            "400 Bad Request",
                            "Slack authorization was declined. Return to CAMUX.",
                        );
                        return Err(
                            "Slack authorization was declined or blocked by your workspace."
                                .to_owned(),
                        );
                    }
                    None => respond(
                        &mut browser,
                        "400 Bad Request",
                        "This request does not match a CAMUX sign-in.",
                    ),
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err("Slack sign-in timed out. Try connecting again.".to_owned())
    }
}

impl Grant {
    pub fn canceled(&self) -> bool {
        self.cancel.try_recv() != Err(TryRecvError::Empty)
    }

    pub fn finish(mut self, message: &str) {
        respond(&mut self.browser, "200 OK", message);
    }
}

fn listener_error(error: std::io::Error) -> String {
    format!("Could not open Slack's sign-in callback on port {PORT} ({error}).")
}

fn callback(line: &str, expected_state: &str) -> Option<Result<String, ()>> {
    let mut request = line.split_whitespace();
    if request.next()? != "GET" {
        return None;
    }
    let (path, query) = request.next()?.split_once('?')?;
    if path != "/slack/callback" {
        return None;
    }
    let mut state = None;
    let mut code = None;
    let mut denied = false;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "state" if state.is_none() => state = Some(value),
            "code" if code.is_none() => code = Some(value),
            "state" | "code" => return None,
            "error" => denied = true,
            _ => (),
        }
    }
    if state.as_deref()? != expected_state {
        return None;
    }
    if denied {
        return Some(Err(()));
    }
    code.filter(|code| !code.is_empty())
        .map(|code| Ok(code.into_owned()))
}

fn respond(stream: &mut TcpStream, status: &str, message: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{message}",
        message.len(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_the_callback_for_this_login() {
        for query in [
            "code=abc",
            "code=abc&state=wrong",
            "code=abc&state=nonce&state=nonce",
        ] {
            assert_eq!(
                callback(&format!("GET /slack/callback?{query} HTTP/1.1"), "nonce"),
                None
            );
        }
        assert_eq!(
            callback("GET /other?code=abc&state=nonce HTTP/1.1", "nonce"),
            None
        );
        assert_eq!(
            callback(
                "GET /slack/callback?error=access_denied&state=nonce HTTP/1.1",
                "nonce"
            ),
            Some(Err(()))
        );
        assert_eq!(
            callback(
                "GET /slack/callback?code=123%2Eabc&state=nonce HTTP/1.1",
                "nonce"
            ),
            Some(Ok("123.abc".to_owned()))
        );
    }

    #[test]
    fn pkce_uses_a_url_safe_sha256_challenge() {
        assert_eq!(
            challenge("secretpassword"),
            "ldMBaaWcQYtSATMV_IG8mf3wp7A6EW80arYoSW80ntU"
        );
    }

    #[test]
    fn setup_manifest_matches_the_desktop_login() {
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("../../integrations/slack/manifest.json")).unwrap();
        let oauth = &manifest["oauth_config"];
        assert_eq!(oauth["redirect_urls"], serde_json::json!([REDIRECT]));
        assert_eq!(oauth["pkce_enabled"], true);
        assert_eq!(
            oauth["scopes"]["user"],
            serde_json::json!(SCOPES.split(',').collect::<Vec<_>>())
        );
    }
}
