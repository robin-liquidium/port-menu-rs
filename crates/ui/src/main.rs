mod theme;
mod views;

use crate::theme::status_bar_attributed_title;
use crate::views::{build_popover_content, copy_to_pasteboard, open_url_in_browser};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSControlStateValueOff, NSControlStateValueOn,
    NSEvent, NSEventMask, NSEventType, NSMenu, NSMenuItem, NSPopover, NSPopoverBehavior,
    NSPopoverDelegate, NSStatusBar, NSStatusItem, NSVariableStatusItemLength, NSView,
    NSViewController,
};
use objc2_core_foundation::{CGPoint, CGRect};
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSRectEdge, NSString};
use port_menu_core::ipc::{UiToWatcher, WatcherToUi};
use port_menu_core::model::{APP_VERSION, ActivePort, RefreshInterval};
use std::cell::RefCell;
use std::ffi::c_void;
use std::io::{self, BufRead, Write};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
    fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
}

#[derive(Default, Clone)]
struct SharedState {
    entries: Vec<ActivePort>,
    last_error: Option<String>,
    refresh_interval_secs: u64,
    launch_at_login: bool,
    diagnostics_text: String,
    shutdown: bool,
}

static STATE: OnceLock<Mutex<SharedState>> = OnceLock::new();
static STDOUT_LOCK: OnceLock<Mutex<io::Stdout>> = OnceLock::new();
static CONTROLLER_PTR: Mutex<usize> = Mutex::new(0);

fn shared_state() -> &'static Mutex<SharedState> {
    STATE.get_or_init(|| {
        Mutex::new(SharedState {
            refresh_interval_secs: RefreshInterval::default().secs(),
            ..Default::default()
        })
    })
}

fn send_to_watcher(cmd: &UiToWatcher) {
    let lock = STDOUT_LOCK.get_or_init(|| Mutex::new(io::stdout()));
    if let Ok(mut out) = lock.lock()
        && let Ok(mut line) = serde_json::to_string(cmd)
    {
        line.push('\n');
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }
}

extern "C" fn main_thread_apply_state(_ctx: *mut c_void) {
    let ptr = *CONTROLLER_PTR.lock().unwrap();
    if ptr == 0 {
        return;
    }
    let controller = unsafe { &*(ptr as *const AppController) };
    controller.apply_latest_state();
}

fn schedule_ui_refresh() {
    unsafe {
        dispatch_async_f(
            &_dispatch_main_q as *const c_void,
            std::ptr::null_mut(),
            main_thread_apply_state,
        );
    }
}

const TRANSIENT_CLOSE_BOUNCE_WINDOW: Duration = Duration::from_millis(250);

#[derive(Default, Debug, Clone, Copy)]
struct PopoverToggleGuard {
    last_close_at: Option<Instant>,
    last_close_event_number: Option<isize>,
    last_close_on_status_button: bool,
}

impl PopoverToggleGuard {
    fn record_will_close(
        &mut self,
        now: Instant,
        left_mouse_down_event_number: Option<isize>,
        pointer_in_status_button: bool,
        is_escape_dismiss: bool,
    ) {
        self.last_close_at = Some(now);
        self.last_close_event_number = left_mouse_down_event_number;
        self.last_close_on_status_button = pointer_in_status_button && !is_escape_dismiss;
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    fn should_suppress_reopen(
        &mut self,
        now: Instant,
        current_left_mouse_down_event_number: Option<isize>,
    ) -> bool {
        let should_suppress = match (
            self.last_close_event_number,
            current_left_mouse_down_event_number,
        ) {
            // When both the close and toggle action observed a LeftMouseDown event,
            // suppress only if they are literally the same click.
            (Some(closed), Some(current)) => closed == current,
            // Fallback for transient closes triggered without a LeftMouseDown currentEvent
            // (e.g., global monitor or resign-key notification while clicking the status button).
            _ => {
                self.last_close_on_status_button
                    && self.last_close_at.is_some_and(|closed_at| {
                        now.saturating_duration_since(closed_at) < TRANSIENT_CLOSE_BOUNCE_WINDOW
                    })
            }
        };

        if should_suppress {
            self.clear();
            return true;
        }
        false
    }
}

fn point_in_rect(point: CGPoint, rect: CGRect) -> bool {
    point.x >= rect.origin.x
        && point.x <= rect.origin.x + rect.size.width
        && point.y >= rect.origin.y
        && point.y <= rect.origin.y + rect.size.height
}

struct ControllerIvars {
    status_item: RefCell<Option<Retained<NSStatusItem>>>,
    popover: RefCell<Option<Retained<NSPopover>>>,
    rendered_entries: RefCell<Vec<ActivePort>>,
    rendered_error: RefCell<Option<String>>,
    toggle_guard: RefCell<PopoverToggleGuard>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PMAppController"]
    #[ivars = ControllerIvars]
    struct AppController;

    unsafe impl NSObjectProtocol for AppController {}

    unsafe impl NSPopoverDelegate for AppController {
        #[unsafe(method(popoverWillClose:))]
        fn popover_will_close(&self, _notification: &NSNotification) {
            let current_event = NSApplication::sharedApplication(self.mtm()).currentEvent();
            let left_mouse_down_event_number = current_event
                .as_deref()
                .filter(|ev| ev.r#type() == NSEventType::LeftMouseDown)
                .map(|ev| ev.eventNumber());
            let is_escape_dismiss = current_event
                .as_deref()
                .is_some_and(|ev| ev.r#type() == NSEventType::KeyDown && ev.keyCode() == 53);
            let pointer_in_status_button = self.is_mouse_inside_status_button();

            self.ivars().toggle_guard.borrow_mut().record_will_close(
                Instant::now(),
                left_mouse_down_event_number,
                pointer_in_status_button,
                is_escape_dismiss,
            );
        }

        #[unsafe(method(popoverDidClose:))]
        fn popover_did_close(&self, _notification: &NSNotification) {
            // Release popover view hierarchy immediately on close so idle memory stays minimal.
            if let Some(ref pop) = *self.ivars().popover.borrow() {
                if pop.isShown() {
                    return;
                }
                pop.setContentViewController(None);
            }
            self.ivars().rendered_entries.borrow_mut().clear();
            *self.ivars().rendered_error.borrow_mut() = None;
            unsafe {
                malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
            }
        }
    }

    impl AppController {
        #[unsafe(method(togglePopover:))]
        fn toggle_popover(&self, _sender: Option<&AnyObject>) {
            let pop_opt = self.ivars().popover.borrow().clone();
            let Some(popover) = pop_opt else { return };

            if popover.isShown() {
                unsafe { popover.performClose(None) };
                self.ivars().toggle_guard.borrow_mut().clear();
                return;
            }

            let current_event_number = self.current_left_mouse_down_event_number();
            if self
                .ivars()
                .toggle_guard
                .borrow_mut()
                .should_suppress_reopen(Instant::now(), current_event_number)
            {
                return;
            }

            self.ivars().toggle_guard.borrow_mut().clear();
            self.rebuild_popover_contents(&popover);

            if let Some(ref item) = *self.ivars().status_item.borrow()
                && let Some(button) = item.button(self.mtm())
            {
                let app = NSApplication::sharedApplication(self.mtm());
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
                popover.showRelativeToRect_ofView_preferredEdge(
                    button.bounds(),
                    &button,
                    NSRectEdge::MinY,
                );
            }
        }

        #[unsafe(method(actionKillAll:))]
        fn action_kill_all(&self, _sender: Option<&AnyObject>) {
            send_to_watcher(&UiToWatcher::KillAll);
            if let Some(ref pop) = *self.ivars().popover.borrow() {
                unsafe { pop.performClose(None) };
            }
        }

        #[unsafe(method(actionQuit:))]
        fn action_quit(&self, _sender: Option<&AnyObject>) {
            send_to_watcher(&UiToWatcher::Quit);
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }

        #[unsafe(method(actionRefresh:))]
        fn action_refresh(&self, _sender: Option<&AnyObject>) {
            send_to_watcher(&UiToWatcher::Refresh);
        }

        #[unsafe(method(actionToggleLaunchAtLogin:))]
        fn action_toggle_launch_at_login(&self, _sender: Option<&AnyObject>) {
            let next = {
                let mut st = shared_state().lock().unwrap();
                st.launch_at_login = !st.launch_at_login;
                st.launch_at_login
            };
            send_to_watcher(&UiToWatcher::SetLaunchAtLogin { enabled: next });
        }

        #[unsafe(method(actionSetInterval:))]
        fn action_set_interval(&self, sender: Option<&AnyObject>) {
            let Some(obj) = sender else { return };
            let secs: isize = unsafe { msg_send![obj, tag] };
            if secs > 0 {
                let secs = secs as u64;
                shared_state().lock().unwrap().refresh_interval_secs = secs;
                send_to_watcher(&UiToWatcher::SetRefreshInterval { secs });
            }
        }

        #[unsafe(method(actionCopyDiagnostics:))]
        fn action_copy_diagnostics(&self, _sender: Option<&AnyObject>) {
            let text = shared_state().lock().unwrap().diagnostics_text.clone();
            if !text.is_empty() {
                copy_to_pasteboard(&text);
            }
        }

        #[unsafe(method(actionSettings:))]
        fn action_settings(&self, sender: Option<&AnyObject>) {
            let mtm = self.mtm();
            let state = shared_state().lock().unwrap().clone();
            let menu = NSMenu::new(mtm);
            menu.setAutoenablesItems(false);

            let ver = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str(&format!("Port Menu {APP_VERSION}")),
                    None,
                    &NSString::from_str(""),
                )
            };
            ver.setEnabled(false);
            menu.addItem(&ver);

            menu.addItem(&NSMenuItem::separatorItem(mtm));

            let login = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str("Launch at Login"),
                    Some(sel!(actionToggleLaunchAtLogin:)),
                    &NSString::from_str(""),
                )
            };
            unsafe { login.setTarget(Some(self)) };
            login.setState(if state.launch_at_login {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
            menu.addItem(&login);

            let interval_parent = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str("Refresh Interval"),
                    None,
                    &NSString::from_str(""),
                )
            };
            let interval_menu = NSMenu::new(mtm);
            for iv in RefreshInterval::ALL {
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        mtm.alloc(),
                        &NSString::from_str(iv.label()),
                        Some(sel!(actionSetInterval:)),
                        &NSString::from_str(""),
                    )
                };
                unsafe { item.setTarget(Some(self)) };
                item.setTag(iv.secs() as isize);
                item.setState(if state.refresh_interval_secs == iv.secs() {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                interval_menu.addItem(&item);
            }
            interval_parent.setSubmenu(Some(&interval_menu));
            menu.addItem(&interval_parent);

            let refresh = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str("Refresh Now"),
                    Some(sel!(actionRefresh:)),
                    &NSString::from_str(""),
                )
            };
            unsafe { refresh.setTarget(Some(self)) };
            menu.addItem(&refresh);

            menu.addItem(&NSMenuItem::separatorItem(mtm));

            let diag = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str("Copy Diagnostics"),
                    Some(sel!(actionCopyDiagnostics:)),
                    &NSString::from_str(""),
                )
            };
            unsafe { diag.setTarget(Some(self)) };
            menu.addItem(&diag);

            let quit = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str("Quit Port Menu"),
                    Some(sel!(actionQuit:)),
                    &NSString::from_str(""),
                )
            };
            unsafe { quit.setTarget(Some(self)) };
            menu.addItem(&quit);

            if let Some(obj) = sender
                && let Some(view) = obj.downcast_ref::<NSView>()
            {
                let bounds = view.bounds();
                menu.popUpMenuPositioningItem_atLocation_inView(
                    None,
                    CGPoint::new(0.0, bounds.size.height + 4.0),
                    Some(view),
                );
            }
        }
    }
);

impl AppController {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(ControllerIvars {
            status_item: RefCell::new(None),
            popover: RefCell::new(None),
            rendered_entries: RefCell::new(Vec::new()),
            rendered_error: RefCell::new(None),
            toggle_guard: RefCell::new(PopoverToggleGuard::default()),
        });
        let controller: Retained<Self> = unsafe { msg_send![super(this), init] };

        let status_item = NSStatusBar::systemStatusBar()
            .statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = status_item.button(mtm) {
            unsafe {
                button.setTarget(Some(&*controller));
                button.setAction(Some(sel!(togglePopover:)));
            }
            button.sendActionOn(NSEventMask::LeftMouseDown);
        }
        *controller.ivars().status_item.borrow_mut() = Some(status_item);

        let popover = NSPopover::new(mtm);
        popover.setBehavior(NSPopoverBehavior::Transient);
        popover.setAnimates(true);
        let proto: &objc2::runtime::ProtocolObject<dyn NSPopoverDelegate> =
            objc2::runtime::ProtocolObject::from_ref(&*controller);
        popover.setDelegate(Some(proto));
        *controller.ivars().popover.borrow_mut() = Some(popover);

        controller
    }

    fn current_left_mouse_down_event_number(&self) -> Option<isize> {
        NSApplication::sharedApplication(self.mtm())
            .currentEvent()
            .filter(|ev| ev.r#type() == NSEventType::LeftMouseDown)
            .map(|ev| ev.eventNumber())
    }

    fn is_mouse_inside_status_button(&self) -> bool {
        let Some(ref item) = *self.ivars().status_item.borrow() else {
            return false;
        };
        let Some(button) = item.button(self.mtm()) else {
            return false;
        };
        let Some(window) = button.window() else {
            return false;
        };
        let rect_in_window = button.convertRect_toView(button.bounds(), None);
        let rect_on_screen = window.convertRectToScreen(rect_in_window);
        point_in_rect(NSEvent::mouseLocation(), rect_on_screen)
    }

    fn apply_latest_state(&self) {
        let mtm = self.mtm();
        let state = shared_state().lock().unwrap().clone();
        if state.shutdown {
            NSApplication::sharedApplication(mtm).terminate(None);
            return;
        }

        if let Some(ref item) = *self.ivars().status_item.borrow()
            && let Some(button) = item.button(mtm)
        {
            let is_err = state.last_error.is_some() && state.entries.is_empty();
            let title = status_bar_attributed_title(state.entries.len(), is_err);
            button.setAttributedTitle(&title);
        }

        let pop_opt = self.ivars().popover.borrow().clone();
        if let Some(popover) = pop_opt
            && popover.isShown()
        {
            let entries_changed = *self.ivars().rendered_entries.borrow() != state.entries;
            let error_changed = *self.ivars().rendered_error.borrow() != state.last_error;
            if entries_changed || error_changed {
                self.rebuild_popover_contents(&popover);
            }
        }
    }

    fn rebuild_popover_contents(&self, popover: &NSPopover) {
        let mtm = self.mtm();
        let state = shared_state().lock().unwrap().clone();

        let content = build_popover_content(
            mtm,
            self,
            &state.entries,
            state.last_error.as_deref(),
            || {
                Box::new(|pid, port| {
                    send_to_watcher(&UiToWatcher::Kill { pid, port });
                    // Optimistic UI update for instant feedback
                    {
                        let mut st = shared_state().lock().unwrap();
                        st.entries.retain(|e| e.port != port);
                    }
                    schedule_ui_refresh();
                })
            },
            || {
                Box::new(|url| {
                    open_url_in_browser(&url);
                    let ptr = *CONTROLLER_PTR.lock().unwrap();
                    if ptr != 0 {
                        let ctrl = unsafe { &*(ptr as *const AppController) };
                        if let Some(ref pop) = *ctrl.ivars().popover.borrow() {
                            unsafe { pop.performClose(None) };
                        }
                    }
                })
            },
        );

        let vc = NSViewController::new(mtm);
        vc.setView(&content.view);
        popover.setContentSize(content.size);
        popover.setContentViewController(Some(&vc));
        *self.ivars().rendered_entries.borrow_mut() = state.entries;
        *self.ivars().rendered_error.borrow_mut() = state.last_error;
    }
}

fn spawn_stdin_reader() {
    std::thread::Builder::new()
        .name("ipc-in".into())
        .stack_size(128 * 1024)
        .spawn(|| {
            let stdin = io::stdin();
            let mut reader = io::BufReader::new(stdin.lock());
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        shared_state().lock().unwrap().shutdown = true;
                        schedule_ui_refresh();
                        break;
                    }
                    Ok(_) => {
                        if let Ok(msg) = serde_json::from_str::<WatcherToUi>(&line) {
                            match msg {
                                WatcherToUi::State {
                                    entries,
                                    last_error,
                                    refresh_interval_secs,
                                    launch_at_login,
                                    diagnostics_text,
                                    ..
                                } => {
                                    let mut st = shared_state().lock().unwrap();
                                    st.entries = entries;
                                    st.last_error = last_error;
                                    st.refresh_interval_secs = refresh_interval_secs;
                                    st.launch_at_login = launch_at_login;
                                    st.diagnostics_text = diagnostics_text;
                                    drop(st);
                                    schedule_ui_refresh();
                                }
                                WatcherToUi::Shutdown => {
                                    shared_state().lock().unwrap().shutdown = true;
                                    schedule_ui_refresh();
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        })
        .expect("spawn stdin reader");
}

fn main() {
    let mtm = MainThreadMarker::new().expect("must run on main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let controller = AppController::new(mtm);
    *CONTROLLER_PTR.lock().unwrap() = (&*controller as *const AppController) as usize;

    spawn_stdin_reader();
    controller.apply_latest_state();

    app.run();

    *CONTROLLER_PTR.lock().unwrap() = 0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_foundation::CGSize;

    #[test]
    fn suppresses_reopen_for_same_left_mouse_down_event() {
        let mut guard = PopoverToggleGuard::default();
        let t0 = Instant::now();
        guard.record_will_close(t0, Some(42), true, false);

        assert!(guard.should_suppress_reopen(t0 + Duration::from_millis(1), Some(42)));
        // Consumed once; a subsequent click immediately reopens.
        assert!(!guard.should_suppress_reopen(t0 + Duration::from_millis(2), Some(43)));
    }

    #[test]
    fn suppresses_reopen_when_transient_close_lacked_event_number_on_status_button() {
        let mut guard = PopoverToggleGuard::default();
        let t0 = Instant::now();
        guard.record_will_close(t0, None, true, false);

        assert!(guard.should_suppress_reopen(t0 + Duration::from_millis(20), Some(99)));
        assert!(!guard.should_suppress_reopen(t0 + Duration::from_millis(40), Some(100)));
    }

    #[test]
    fn allows_reopen_after_bounce_window_expires() {
        let mut guard = PopoverToggleGuard::default();
        let t0 = Instant::now();
        guard.record_will_close(t0, None, true, false);

        assert!(!guard.should_suppress_reopen(
            t0 + TRANSIENT_CLOSE_BOUNCE_WINDOW + Duration::from_millis(1),
            Some(99),
        ));
    }

    #[test]
    fn does_not_suppress_reopen_after_outside_click_or_escape() {
        let mut guard = PopoverToggleGuard::default();
        let t0 = Instant::now();

        // Outside click: pointer not on status button, different click event.
        guard.record_will_close(t0, Some(10), false, false);
        assert!(!guard.should_suppress_reopen(t0 + Duration::from_millis(50), Some(11)));

        // Escape dismiss while pointer happens to rest over the status button.
        guard.record_will_close(t0, None, true, true);
        assert!(!guard.should_suppress_reopen(t0 + Duration::from_millis(50), Some(12)));
    }

    #[test]
    fn does_not_suppress_distinct_click_event_even_within_bounce_window() {
        let mut guard = PopoverToggleGuard::default();
        let t0 = Instant::now();
        guard.record_will_close(t0, Some(42), true, false);

        assert!(!guard.should_suppress_reopen(t0 + Duration::from_millis(20), Some(43)));
    }

    #[test]
    fn point_in_rect_matches_exact_bounds() {
        let rect = CGRect::new(CGPoint::new(100.0, 900.0), CGSize::new(36.0, 22.0));
        assert!(point_in_rect(CGPoint::new(118.0, 911.0), rect));
        assert!(point_in_rect(CGPoint::new(100.0, 900.0), rect));
        assert!(point_in_rect(CGPoint::new(136.0, 922.0), rect));
        assert!(!point_in_rect(CGPoint::new(99.9, 900.0), rect));
        assert!(!point_in_rect(CGPoint::new(136.1, 911.0), rect));
    }
}
