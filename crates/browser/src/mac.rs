//! The parts of WKWebView and AppKit that wry does not wrap.

use std::cell::RefCell;
use std::ptr::NonNull;
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{ClassType, MainThreadMarker, sel};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSApplication, NSColor, NSEvent, NSEventMask, NSEventModifierFlags, NSView, NSWindow,
};
use objc2_foundation::{NSData, NSObjectProtocol};
use objc2_web_kit::WKWebView;
use wry::WebViewExtMacOS as _;

use crate::{Command, Style};

fn web_view(webview: &wry::WebView) -> Retained<WKWebView> {
    Retained::into_super(webview.webview())
}

/// Light or dark appearance (what pages see as `prefers-color-scheme`) and
/// the color shown past the edges of a page.
pub fn apply_style(webview: &wry::WebView, style: &Style) {
    let view = web_view(webview);
    // SAFETY: the appearance names are AppKit constants.
    let name = unsafe {
        if style.dark {
            NSAppearanceNameDarkAqua
        } else {
            NSAppearanceNameAqua
        }
    };
    let appearance = NSAppearance::appearanceNamed(name);
    view.setAppearance(appearance.as_deref());
    let surface = style.surface;
    let color = NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(surface.r()) / 255.0,
        f64::from(surface.g()) / 255.0,
        f64::from(surface.b()) / 255.0,
        1.0,
    );
    // SAFETY: plain property setter on a live view, on the main thread.
    unsafe { view.setUnderPageBackgroundColor(Some(&color)) };
}

/// The page's back/forward list, scroll position and form contents, in the
/// opaque form WebKit restores them from.
pub fn interaction_state(webview: &wry::WebView) -> Option<Vec<u8>> {
    let view = web_view(webview);
    // SAFETY: property getter on a live view, on the main thread.
    let state = unsafe { view.interactionState() }?;
    let data = state.downcast::<NSData>().ok()?;
    Some(data.to_vec())
}

pub fn restore_interaction_state(webview: &wry::WebView, bytes: &[u8]) {
    let view = web_view(webview);
    let data = NSData::with_bytes(bytes);
    let object: &AnyObject = &data;
    // SAFETY: the value came from `interactionState` in an earlier run;
    // WebKit ignores data it cannot read.
    unsafe { view.setInteractionState(Some(object)) };
}

/// Whether the page (or something inside it) has the keyboard.
pub fn has_keyboard(webview: &wry::WebView) -> bool {
    let view = web_view(webview);
    let Some(window) = view.window() else {
        return false;
    };
    responder_is_inside(window.firstResponder(), &view)
}

fn responder_is_inside(
    responder: Option<Retained<objc2_app_kit::NSResponder>>,
    view: &WKWebView,
) -> bool {
    let Some(responder) = responder else {
        return false;
    };
    let Ok(responder) = responder.downcast::<NSView>() else {
        return false;
    };
    let page: &NSView = view;
    responder.isDescendantOf(page)
}

/// Whether the keyboard is with a web page: the first responder is a
/// WKWebView or a view inside one. Camux has no other web views.
fn page_has_keyboard(window: &NSWindow) -> bool {
    let Some(responder) = window.firstResponder() else {
        return false;
    };
    let Ok(mut view) = responder.downcast::<NSView>() else {
        return false;
    };
    loop {
        if view.isKindOfClass(WKWebView::class()) {
            return true;
        }
        // SAFETY: plain getter on a live view, on the main thread.
        match unsafe { view.superview() } {
            Some(parent) => view = parent,
            None => return false,
        }
    }
}

/// An editing command sent to whatever has the keyboard, as the Edit menu
/// would. camux has no Edit menu, so without this a page never sees them.
#[derive(Clone, Copy)]
enum Edit {
    Copy,
    Cut,
    Paste,
    SelectAll,
    Undo,
    Redo,
}

fn send_edit(edit: Edit) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let action = match edit {
        Edit::Copy => sel!(copy:),
        Edit::Cut => sel!(cut:),
        Edit::Paste => sel!(paste:),
        Edit::SelectAll => sel!(selectAll:),
        Edit::Undo => sel!(undo:),
        Edit::Redo => sel!(redo:),
    };
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: a standard responder action with no sender, sent on the main
    // thread to the first responder.
    unsafe { app.sendAction_to_from(action, None, None) };
}

/// What a Command key press means while a page has the keyboard.
enum Press {
    Edit(Edit),
    Browser(Command),
    Camux(char),
}

fn classify(ch: char, shift: bool, camux_keys: &[char]) -> Option<Press> {
    let press = match (ch, shift) {
        ('c', false) => Press::Edit(Edit::Copy),
        ('x', false) => Press::Edit(Edit::Cut),
        ('v', false) => Press::Edit(Edit::Paste),
        ('a', false) => Press::Edit(Edit::SelectAll),
        ('z', false) => Press::Edit(Edit::Undo),
        ('z', true) => Press::Edit(Edit::Redo),
        (ch, false) => match Command::for_key(ch) {
            Some(command) => Press::Browser(command),
            None if camux_keys.contains(&ch) => Press::Camux(ch),
            None => return None,
        },
        ('[' | '{', true) => Press::Browser(Command::PreviousTab),
        (']' | '}', true) => Press::Browser(Command::NextTab),
        ('=' | '+', true) => Press::Browser(Command::ZoomIn),
        _ => return None,
    };
    Some(press)
}

/// While a page has the keyboard, AppKit sends key presses to it and egui
/// never sees them. This looks at Command key presses first: browser
/// shortcuts and editing commands are handled for the page, camux shortcuts
/// are queued for the app, and everything else goes on as usual.
pub struct KeyMonitor {
    token: Retained<AnyObject>,
    // Keeps the handler alive for as long as AppKit may call it.
    _handler: RcBlock<dyn Fn(NonNull<NSEvent>) -> *mut NSEvent>,
}

impl KeyMonitor {
    pub fn install(
        camux_keys: Vec<char>,
        caught: Rc<RefCell<Vec<char>>>,
        commands: Rc<RefCell<Vec<Command>>>,
        on_catch: impl Fn() + 'static,
    ) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let handler = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: AppKit passes a valid event for the duration of the call.
            let event_ref = unsafe { event.as_ref() };
            let flags = event_ref.modifierFlags();
            let command = flags.contains(NSEventModifierFlags::Command)
                && !flags.intersects(NSEventModifierFlags::Control | NSEventModifierFlags::Option);
            if !command {
                return event.as_ptr();
            }
            let in_page = event_ref
                .window(mtm)
                .is_some_and(|window| page_has_keyboard(&window));
            if !in_page {
                return event.as_ptr();
            }
            let Some(ch) = event_ref
                .charactersIgnoringModifiers()
                .and_then(|text| text.to_string().chars().next())
                .map(|ch| ch.to_ascii_lowercase())
            else {
                return event.as_ptr();
            };
            let shift = flags.contains(NSEventModifierFlags::Shift);
            match classify(ch, shift, &camux_keys) {
                None => return event.as_ptr(),
                Some(Press::Edit(edit)) => send_edit(edit),
                Some(Press::Browser(command)) => {
                    if let Ok(mut commands) = commands.try_borrow_mut() {
                        commands.push(command);
                    }
                    on_catch();
                }
                Some(Press::Camux(ch)) => {
                    if let Ok(mut caught) = caught.try_borrow_mut() {
                        caught.push(ch);
                    }
                    on_catch();
                }
            }
            std::ptr::null_mut()
        });
        // SAFETY: the handler returns the event it was given or null.
        let token = unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler)
        }?;
        Some(Self {
            token,
            _handler: handler,
        })
    }
}

impl Drop for KeyMonitor {
    fn drop(&mut self) {
        // SAFETY: the token came from `addLocalMonitorForEventsMatchingMask`.
        unsafe { NSEvent::removeMonitor(&self.token) };
    }
}
