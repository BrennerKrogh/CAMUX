//! Terminal sessions: a program running in a pseudo-terminal, the emulator
//! that tracks its screen, and the widget that draws it.

mod box_drawing;
mod colors;
mod keys;
pub mod view;

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty;
use eframe::egui;

use crate::theme::Palette;

/// What to run in a session.
#[derive(Clone, Debug, Default)]
pub struct Launch {
    /// Program to run. `None` runs the user's login shell.
    pub program: Option<String>,
    pub args: Vec<String>,
    /// Starting directory. `None` uses the home directory.
    pub working_directory: Option<PathBuf>,
}

impl Launch {
    /// The user's login shell in their home directory.
    pub fn login_shell() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn command(program: &str, args: &[&str]) -> Self {
        Self {
            program: Some(program.to_owned()),
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
            working_directory: None,
        }
    }
}

/// How a session's program ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    /// `None` if the program was ended by a signal.
    pub code: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GridSize {
    columns: usize,
    lines: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

/// Receives events from the emulator, on its I/O thread.
#[derive(Clone)]
struct Listener {
    ctx: egui::Context,
    events: Sender<Event>,
    /// Set once the I/O thread exists.
    pty: Arc<OnceLock<EventLoopSender>>,
    started: Instant,
    /// When the program last wrote to the terminal, in milliseconds after
    /// `started`.
    last_output: Arc<AtomicU64>,
    /// When the current run of output began: the first write after a quiet
    /// spell of [`BURST_GAP`].
    burst_start: Arc<AtomicU64>,
    /// The terminal is not on screen, so its output need not be drawn at
    /// once.
    hidden: Arc<AtomicBool>,
}

/// How long output of a terminal that is not on screen may wait before the
/// app looks at it.
const HIDDEN_WAKE: Duration = Duration::from_millis(500);

/// Output separated by less than this belongs to one run of activity.
const BURST_GAP: Duration = Duration::from_secs(4);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            // Replies to queries from the program go straight back to it, so
            // they are not held up until the next frame.
            Event::PtyWrite(text) => {
                if let Some(pty) = self.pty.get() {
                    let _ = pty.send(Msg::Input(text.into_bytes().into()));
                }
            }
            Event::Wakeup => {
                let now = self.started.elapsed().as_millis() as u64;
                let last = self.last_output.swap(now, Ordering::AcqRel);
                if now.saturating_sub(last) > BURST_GAP.as_millis() as u64 {
                    self.burst_start.store(now, Ordering::Release);
                }
                // Nothing to draw: wake only often enough to keep up with
                // what the program is doing.
                if self.hidden.load(Ordering::Relaxed) {
                    self.ctx.request_repaint_after(HIDDEN_WAKE);
                    return;
                }
            }
            other => {
                let _ = self.events.send(other);
            }
        }
        self.ctx.request_repaint();
    }
}

pub struct Session {
    term: Arc<FairMutex<Term<Listener>>>,
    pty: EventLoopSender,
    /// Our own handle on the pseudo-terminal, for asking what runs in it.
    pty_file: File,
    started: Instant,
    last_output: Arc<AtomicU64>,
    burst_start: Arc<AtomicU64>,
    hidden: Arc<AtomicBool>,
    /// When the user last typed or clicked here, in milliseconds after
    /// `started`; 0 if never.
    last_input: u64,
    events: Receiver<Event>,
    size: GridSize,
    cell_size: (u16, u16),
    /// Title set by the program, if any.
    title: Option<String>,
    /// Name shown when the program has not set a title.
    name: String,
    exit: Option<Exit>,
    /// Scroll distance not yet amounting to a whole line.
    scroll_remainder: f32,
    /// The focus state last sent to the program, if it wants to know.
    reported_focus: Option<bool>,
    wants_focus: bool,
}

impl Session {
    /// Starts `launch` in a new pseudo-terminal. `ctx` is repainted whenever
    /// the program produces output.
    pub fn spawn(ctx: &egui::Context, launch: &Launch) -> io::Result<Self> {
        let size = GridSize {
            columns: 80,
            lines: 24,
        };
        let cell_size = (8, 16);

        let (events_tx, events) = mpsc::channel();
        let started = Instant::now();
        let last_output = Arc::new(AtomicU64::new(0));
        let burst_start = Arc::new(AtomicU64::new(0));
        let hidden = Arc::new(AtomicBool::new(false));
        let listener = Listener {
            ctx: ctx.clone(),
            events: events_tx,
            pty: Arc::new(OnceLock::new()),
            started,
            last_output: Arc::clone(&last_output),
            burst_start: Arc::clone(&burst_start),
            hidden: Arc::clone(&hidden),
        };
        let term = Term::new(Config::default(), &size, listener.clone());
        let term = Arc::new(FairMutex::new(term));

        let env = HashMap::from([
            ("TERM".to_owned(), "xterm-256color".to_owned()),
            ("COLORTERM".to_owned(), "truecolor".to_owned()),
            ("TERM_PROGRAM".to_owned(), "camux".to_owned()),
        ]);
        let options = tty::Options {
            shell: launch
                .program
                .clone()
                .map(|program| tty::Shell::new(program, launch.args.clone())),
            working_directory: launch.working_directory.clone().or_else(std::env::home_dir),
            drain_on_exit: true,
            env,
        };
        let pty = tty::new(&options, window_size(size, cell_size), 0)?;
        let pty_file = pty.file().try_clone()?;
        let event_loop = EventLoop::new(
            Arc::clone(&term),
            listener.clone(),
            pty,
            options.drain_on_exit,
            false,
        )?;
        let pty = event_loop.channel();
        let _ = listener.pty.set(pty.clone());
        // The thread ends when the program exits or the session is dropped.
        event_loop.spawn();

        let name = launch
            .program
            .as_deref()
            .map(|program| program.rsplit('/').next().unwrap_or(program).to_owned())
            .unwrap_or_else(|| "shell".to_owned());

        Ok(Self {
            term,
            pty,
            pty_file,
            started,
            last_output,
            burst_start,
            hidden,
            last_input: 0,
            events,
            size,
            cell_size,
            title: None,
            name,
            exit: None,
            scroll_remainder: 0.0,
            reported_focus: None,
            wants_focus: true,
        })
    }

    /// The program's own title if it set one, otherwise its name.
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }

    /// `Some` once the program has ended.
    pub fn exit(&self) -> Option<Exit> {
        self.exit
    }

    /// The visible screen as plain text, one line per row.
    #[cfg(test)]
    pub fn screen_text(&self) -> String {
        use alacritty_terminal::index::{Column, Line};

        let term = self.term.lock();
        let start = Point::new(Line(0), Column(0));
        let end = Point::new(
            Line(self.size.lines as i32 - 1),
            Column(self.size.columns - 1),
        );
        term.bounds_to_string(start, end)
    }

    /// A value that changes every time the program writes to the terminal.
    pub fn output_stamp(&self) -> u64 {
        self.last_output.load(Ordering::Acquire)
    }

    /// When the latest run of output began and ended, in milliseconds after
    /// the session started.
    pub fn last_burst(&self) -> (u64, u64) {
        (
            self.burst_start.load(Ordering::Acquire),
            self.output_stamp(),
        )
    }

    /// When the user last typed or clicked in this terminal, in milliseconds
    /// after the session started; 0 if they never have.
    pub fn input_stamp(&self) -> u64 {
        self.last_input
    }

    /// Records that the user has just typed or clicked here.
    pub fn note_interaction(&mut self) {
        self.last_input = (self.started.elapsed().as_millis() as u64).max(1);
    }

    /// How long the terminal has gone without new output.
    pub fn idle_for(&self) -> Duration {
        self.started
            .elapsed()
            .saturating_sub(Duration::from_millis(self.output_stamp()))
    }

    /// The last `max_lines` lines of the session as plain text: the screen,
    /// preceded by as much scrolled-off output as fits.
    pub fn recent_text(&self, max_lines: usize) -> String {
        use alacritty_terminal::index::{Column, Line};

        let term = self.term.lock();
        let history = term.grid().history_size() as i32;
        let screen = self.size.lines as i32;
        let first = (screen - max_lines as i32).max(-history);
        let text = term.bounds_to_string(
            Point::new(Line(first), Column(0)),
            Point::new(Line(screen - 1), Column(self.size.columns - 1)),
        );
        text.trim_end().to_owned()
    }

    /// The process currently in the foreground of the terminal: the shell at
    /// a prompt, or the program it is running.
    pub fn foreground_pid(&self) -> Option<u32> {
        // SAFETY: the descriptor is open for as long as `pty_file` lives.
        let group = unsafe { libc::tcgetpgrp(self.pty_file.as_raw_fd()) };
        u32::try_from(group).ok().filter(|&group| group > 0)
    }

    pub fn started_at(&self) -> Instant {
        self.started
    }

    /// Sends bytes to the program as if typed.
    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let _ = self.pty.send(Msg::Input(bytes.into()));
    }

    /// Types `text` as a paste: bracketed if the program asked for that, so
    /// it is taken as text and not as keys.
    pub fn paste(&self, text: &str) {
        self.write(keys::paste_bytes(text, self.mode()));
    }

    /// Handles what the emulator reported since the last call. Call once per
    /// frame.
    pub fn poll(&mut self, ctx: &egui::Context, palette: &Palette) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Title(title) => self.title = Some(title),
                Event::ResetTitle => self.title = None,
                Event::ChildExit(status) => {
                    self.exit = Some(Exit {
                        code: status.code(),
                    });
                }
                Event::Exit => {
                    self.exit.get_or_insert(Exit { code: None });
                }
                Event::ClipboardStore(_, text) => ctx.copy_text(text),
                // Programs ask for colors to find out whether the theme is
                // light or dark.
                Event::ColorRequest(index, format) => {
                    let color = {
                        let term = self.term.lock();
                        colors::by_index(index, term.colors(), palette)
                    };
                    self.write(format(color).into_bytes());
                }
                Event::TextAreaSizeRequest(format) => {
                    let size = window_size(self.size, self.cell_size);
                    self.write(format(size).into_bytes());
                }
                _ => {}
            }
        }
    }

    fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    /// Input from the user: sent to the program, and the view returns to the
    /// live screen with nothing selected.
    fn type_bytes(&mut self, bytes: Vec<u8>) {
        self.note_interaction();
        {
            let mut term = self.term.lock();
            term.scroll_display(Scroll::Bottom);
            term.selection = None;
        }
        self.write(bytes);
    }

    fn resize(&mut self, columns: usize, lines: usize, cell_size: (u16, u16)) {
        let size = GridSize { columns, lines };
        if size == self.size && cell_size == self.cell_size {
            return;
        }
        self.size = size;
        self.cell_size = cell_size;
        self.term.lock().resize(size);
        let _ = self.pty.send(Msg::Resize(window_size(size, cell_size)));
    }

    /// Scrolls by a possibly fractional number of lines; positive is toward
    /// older output. `cell` is the column and row under the pointer, both
    /// counted from zero.
    fn scroll_lines(&mut self, lines: f32, cell: (usize, usize)) {
        self.scroll_remainder += lines;
        let whole = self.scroll_remainder.trunc();
        if whole == 0.0 {
            return;
        }
        self.scroll_remainder -= whole;
        let whole = whole as i32;

        let mode = self.mode();
        if mode.intersects(TermMode::MOUSE_MODE) {
            // The program asked for mouse events and scrolls itself: Claude
            // Code and Codex in full-screen mode do this.
            let report = keys::wheel_bytes(whole > 0, cell, mode);
            self.write(report.repeat(whole.unsigned_abs() as usize));
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            // Other full-screen programs have no history; they expect arrow
            // keys.
            let key = if whole > 0 {
                egui::Key::ArrowUp
            } else {
                egui::Key::ArrowDown
            };
            if let Some(bytes) = keys::key_bytes(key, egui::Modifiers::NONE, mode) {
                self.write(bytes.repeat(whole.unsigned_abs() as usize));
            }
        } else {
            self.term.lock().scroll_display(Scroll::Delta(whole));
        }
    }

    fn scroll(&mut self, scroll: Scroll) {
        self.term.lock().scroll_display(scroll);
    }

    fn start_selection(&mut self, kind: SelectionType, point: Point, side: Side) {
        self.term.lock().selection = Some(Selection::new(kind, point, side));
    }

    fn extend_selection(&mut self, point: Point, side: Side) {
        if let Some(selection) = self.term.lock().selection.as_mut() {
            selection.update(point, side);
        }
    }

    fn clear_selection(&mut self) {
        self.term.lock().selection = None;
    }

    fn selection_text(&self) -> Option<String> {
        self.term
            .lock()
            .selection_to_string()
            .filter(|text| !text.is_empty())
    }

    /// Tells the program whether its terminal has keyboard focus, if it
    /// asked to be told and the answer has changed.
    fn report_focus(&mut self, focused: bool) {
        if self.reported_focus == Some(focused) {
            return;
        }
        if self.mode().contains(TermMode::FOCUS_IN_OUT) {
            self.write(if focused {
                &b"\x1b[I"[..]
            } else {
                &b"\x1b[O"[..]
            });
            self.reported_focus = Some(focused);
        } else {
            // Not wanted now; report afresh if the program asks later.
            self.reported_focus = None;
        }
    }

    /// Says whether the terminal is off screen, in a workspace that is not
    /// showing. A hidden terminal keeps running; it loses keyboard focus and
    /// its output no longer redraws the window straight away.
    pub fn set_hidden(&mut self, hidden: bool) {
        self.hidden.store(hidden, Ordering::Relaxed);
        if hidden {
            self.report_focus(false);
        }
    }

    /// Gives this session's terminal keyboard focus the next time it is shown.
    pub fn focus(&mut self) {
        self.wants_focus = true;
    }

    /// Withdraws a pending request for keyboard focus.
    pub fn cancel_focus(&mut self) {
        self.wants_focus = false;
    }

    /// True once after the session starts and after each [`Self::focus`].
    fn take_focus_request(&mut self) -> bool {
        std::mem::take(&mut self.wants_focus)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Ends the I/O thread, which hangs up on the program.
        let _ = self.pty.send(Msg::Shutdown);
    }
}

fn window_size(size: GridSize, cell_size: (u16, u16)) -> WindowSize {
    WindowSize {
        num_lines: size.lines as u16,
        num_cols: size.columns as u16,
        cell_width: cell_size.0,
        cell_height: cell_size.1,
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::theme::Theme;

    /// Polls `session` until `done` holds, failing after five seconds.
    fn wait_for(session: &mut Session, what: &str, done: impl Fn(&Session) -> bool) {
        let ctx = egui::Context::default();
        let palette = Theme::default().palette();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            session.poll(&ctx, &palette);
            if done(session) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; screen:\n{}",
                session.screen_text()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn spawn(script: &str) -> Session {
        let launch = Launch::command("/bin/sh", &["-c", script]);
        Session::spawn(&egui::Context::default(), &launch).expect("session starts")
    }

    #[test]
    fn shows_program_output() {
        let mut session = spawn("printf 'hello from the pty\\n'; sleep 5");
        wait_for(&mut session, "output", |session| {
            session.screen_text().contains("hello from the pty")
        });
    }

    #[test]
    fn typed_input_reaches_the_program() {
        let mut session = spawn("read line; echo \"got:$line\"; sleep 5");
        session.type_bytes(b"ping\r".to_vec());
        wait_for(&mut session, "the reply", |session| {
            session.screen_text().contains("got:ping")
        });
    }

    #[test]
    fn program_sees_the_resized_grid() {
        let mut session = spawn("read line; stty size; sleep 5");
        session.resize(100, 30, (8, 16));
        session.type_bytes(b"\r".to_vec());
        wait_for(&mut session, "the size", |session| {
            session.screen_text().contains("30 100")
        });
    }

    #[test]
    fn reports_the_exit_code() {
        let mut session = spawn("exit 3");
        wait_for(&mut session, "exit", |session| session.exit().is_some());
        assert_eq!(session.exit(), Some(Exit { code: Some(3) }));
    }

    #[test]
    fn interprets_escape_sequences() {
        // Clear the screen and write at row 3, column 5 (1-based).
        let mut session = spawn("printf 'junk\\033[2J\\033[3;5Hplaced'; sleep 5");
        wait_for(&mut session, "placed text", |session| {
            session.screen_text().contains("placed")
        });
        let text = session.screen_text();
        assert!(!text.contains("junk"), "{text:?}");
        assert_eq!(text.lines().nth(2), Some("    placed"));
    }

    #[test]
    fn knows_the_foreground_process() {
        let mut session = spawn("printf started; sleep 5");
        wait_for(&mut session, "the program", |session| {
            session.screen_text().contains("started")
        });
        let foreground = session.foreground_pid().expect("a program is running");
        assert_ne!(foreground, std::process::id());
    }

    #[test]
    fn a_missing_program_is_an_error() {
        let launch = Launch::command("/no/such/program", &[]);
        assert!(Session::spawn(&egui::Context::default(), &launch).is_err());
    }
}
