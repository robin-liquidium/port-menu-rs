use crate::theme::{
    font_caption, font_caption_medium, font_headline, font_mono_caption, font_row_title, sf_symbol,
};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBezierPath, NSButton, NSColor, NSEvent, NSFontWeightMedium, NSImageView,
    NSLineBreakMode, NSMenu, NSMenuItem, NSPasteboard, NSPasteboardTypeString, NSScrollView,
    NSTextAlignment, NSTextField, NSTextFieldBezelStyle, NSTextFieldDelegate, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSObject, NSString, NSURL};
use port_menu_core::model::{ActivePort, format_uptime, unix_now_secs};
use std::cell::{Cell, RefCell};

pub const POPOVER_WIDTH: f64 = 340.0;
const HEADER_HEIGHT: f64 = 40.0;
const ROW_HEIGHT: f64 = 52.0;
const MAX_LIST_HEIGHT: f64 = 420.0;

pub fn copy_to_pasteboard(text: &str) {
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    let s = NSString::from_str(text);
    unsafe {
        pb.setString_forType(&s, NSPasteboardTypeString);
    }
}

pub fn open_url_in_browser(url_str: &str) {
    let s = NSString::from_str(url_str);
    if let Some(url) = NSURL::URLWithString(&s) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

// ---------------------------------------------------------------------------
// FlippedView — top-left origin container
// ---------------------------------------------------------------------------

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PMFlippedView"]
    pub struct FlippedView;

    impl FlippedView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

impl FlippedView {
    pub fn new(mtm: MainThreadMarker, frame: CGRect) -> Retained<Self> {
        unsafe { msg_send![mtm.alloc::<Self>(), initWithFrame: frame] }
    }
}

// ---------------------------------------------------------------------------
// DotView — crisp 6x6 status circle drawn via NSBezierPath (no CALayer)
// ---------------------------------------------------------------------------

pub struct DotIvars {
    is_orange: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PMDotView"]
    #[ivars = DotIvars]
    pub struct DotView;

    impl DotView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: CGRect) {
            let color = if self.ivars().is_orange.get() {
                NSColor::systemOrangeColor()
            } else {
                NSColor::systemGreenColor()
            };
            color.setFill();
            let path = NSBezierPath::bezierPathWithOvalInRect(self.bounds());
            path.fill();
        }
    }
);

impl DotView {
    pub fn new(mtm: MainThreadMarker, frame: CGRect, is_orange: bool) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(DotIvars {
            is_orange: Cell::new(is_orange),
        });
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
}

// ---------------------------------------------------------------------------
// DividerView — 1pt hairline separator
// ---------------------------------------------------------------------------

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PMDividerView"]
    pub struct DividerView;

    impl DividerView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: CGRect) {
            NSColor::separatorColor().setFill();
            NSBezierPath::fillRect(self.bounds());
        }
    }
);

impl DividerView {
    pub fn new(mtm: MainThreadMarker, frame: CGRect) -> Retained<Self> {
        unsafe { msg_send![mtm.alloc::<Self>(), initWithFrame: frame] }
    }
}

// ---------------------------------------------------------------------------
// PillButton — capsule hover button with optional destructive red style
// ---------------------------------------------------------------------------

pub struct PillButtonIvars {
    hovered: Cell<bool>,
    destructive: Cell<bool>,
    subtle_fill: Cell<bool>,
    hover_area: RefCell<Option<Retained<NSTrackingArea>>>,
}

define_class!(
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[name = "PMPillButton"]
    #[ivars = PillButtonIvars]
    pub struct PillButton;

    impl PillButton {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: CGRect) {
            let hovered = self.ivars().hovered.get();
            let destructive = self.ivars().destructive.get();
            let subtle = self.ivars().subtle_fill.get();

            let fill = if destructive {
                if hovered {
                    Some(NSColor::systemRedColor().colorWithAlphaComponent(0.15))
                } else {
                    None
                }
            } else if hovered {
                Some(NSColor::labelColor().colorWithAlphaComponent(0.11))
            } else if subtle {
                Some(NSColor::labelColor().colorWithAlphaComponent(0.06))
            } else {
                None
            };

            if let Some(color) = fill {
                let bounds = self.bounds();
                let r = bounds.size.height / 2.0;
                color.setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, r, r).fill();
            }

            let _: () = unsafe { msg_send![super(self), drawRect: dirty] };
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.ivars().hovered.set(true);
            self.update_tint();
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hovered.set(false);
            self.update_tint();
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            // Only remove our own hover tracking area so AppKit's NSToolTipManager stays intact.
            if let Some(prev) = self.ivars().hover_area.borrow_mut().take() {
                self.removeTrackingArea(&prev);
            }
            let opts = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::ActiveAlways
                | NSTrackingAreaOptions::InVisibleRect;
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    self.bounds(),
                    opts,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
            *self.ivars().hover_area.borrow_mut() = Some(area);
        }
    }
);

impl PillButton {
    pub fn new_text(
        mtm: MainThreadMarker,
        title: &str,
        frame: CGRect,
        destructive: bool,
        subtle_fill: bool,
    ) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(PillButtonIvars {
            hovered: Cell::new(false),
            destructive: Cell::new(destructive),
            subtle_fill: Cell::new(subtle_fill),
            hover_area: RefCell::new(None),
        });
        let btn: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        btn.setBordered(false);
        btn.setTitle(&NSString::from_str(title));
        btn.setFont(Some(&font_caption_medium()));
        btn.update_tint();
        btn
    }

    pub fn new_icon(
        mtm: MainThreadMarker,
        symbol: &str,
        tooltip: &str,
        frame: CGRect,
    ) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(PillButtonIvars {
            hovered: Cell::new(false),
            destructive: Cell::new(false),
            subtle_fill: Cell::new(false),
            hover_area: RefCell::new(None),
        });
        let btn: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        btn.setBordered(false);
        btn.setTitle(&NSString::from_str(""));
        if let Some(img) = sf_symbol(symbol, 11.5, unsafe { NSFontWeightMedium }) {
            btn.setImage(Some(&img));
        }
        btn.setToolTip(Some(&NSString::from_str(tooltip)));
        btn.update_tint();
        btn
    }

    fn update_tint(&self) {
        let color = if self.ivars().destructive.get() {
            if self.ivars().hovered.get() {
                NSColor::systemRedColor()
            } else {
                NSColor::secondaryLabelColor()
            }
        } else if self.ivars().subtle_fill.get() {
            NSColor::labelColor()
        } else {
            NSColor::secondaryLabelColor()
        };
        self.setContentTintColor(Some(&color));
        // Style attributed title with centered alignment so text centers cleanly in the capsule pill.
        let title = self.title();
        if title.length() > 0 {
            use objc2_app_kit::{
                NSFontAttributeName, NSForegroundColorAttributeName, NSMutableParagraphStyle,
                NSParagraphStyleAttributeName,
            };
            use objc2_foundation::{NSAttributedString, NSDictionary};
            let font = font_caption_medium();
            let para = NSMutableParagraphStyle::new();
            para.setAlignment(NSTextAlignment::Center);
            let keys: &[&NSString] = unsafe {
                &[
                    NSFontAttributeName,
                    NSForegroundColorAttributeName,
                    NSParagraphStyleAttributeName,
                ]
            };
            let vals: &[&AnyObject] = &[&*font, &*color, &*para];
            let attrs = NSDictionary::from_slices(keys, vals);
            let attr_title = unsafe {
                NSAttributedString::initWithString_attributes(
                    NSAttributedString::alloc(),
                    &title,
                    Some(&attrs),
                )
            };
            self.setAttributedTitle(&attr_title);
        }
    }
}

// ---------------------------------------------------------------------------
// PortRowView — interactive port row with hover action pills + context menu
// ---------------------------------------------------------------------------

type KillCallback = Box<dyn Fn(i32, u16)>;
type OpenCallback = Box<dyn Fn(String)>;
type HideCallback = Box<dyn Fn(ActivePort)>;

const TITLE_WIDTH_IDLE: f64 = 296.0;
const TITLE_WIDTH_HOVER: f64 = 156.0;

pub struct PortRowIvars {
    entry: ActivePort,
    title_label: RefCell<Option<Retained<NSTextField>>>,
    actions_container: RefCell<Option<Retained<NSView>>>,
    hover_area: RefCell<Option<Retained<NSTrackingArea>>>,
    on_kill: RefCell<Option<KillCallback>>,
    on_open: RefCell<Option<OpenCallback>>,
    on_hide: RefCell<Option<HideCallback>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PMPortRowView"]
    #[ivars = PortRowIvars]
    pub struct PortRowView;

    impl PortRowView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            if let Some(ref lbl) = *self.ivars().title_label.borrow() {
                let mut f = lbl.frame();
                f.size.width = TITLE_WIDTH_HOVER;
                lbl.setFrame(f);
            }
            if let Some(ref actions) = *self.ivars().actions_container.borrow() {
                actions.setHidden(false);
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            if let Some(ref actions) = *self.ivars().actions_container.borrow() {
                actions.setHidden(true);
            }
            if let Some(ref lbl) = *self.ivars().title_label.borrow() {
                let mut f = lbl.frame();
                f.size.width = TITLE_WIDTH_IDLE;
                lbl.setFrame(f);
            }
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            if let Some(prev) = self.ivars().hover_area.borrow_mut().take() {
                self.removeTrackingArea(&prev);
            }
            let opts = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::ActiveAlways
                | NSTrackingAreaOptions::InVisibleRect;
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    self.bounds(),
                    opts,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
            *self.ivars().hover_area.borrow_mut() = Some(area);
        }

        #[unsafe(method(menuForEvent:))]
        fn menu_for_event(&self, _event: &NSEvent) -> *mut NSMenu {
            let mtm = self.mtm();
            let menu = NSMenu::new(mtm);
            menu.setAutoenablesItems(false);

            let copy_url = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str("Copy URL"),
                    Some(sel!(ctxCopyUrl:)),
                    &NSString::from_str(""),
                )
            };
            unsafe { copy_url.setTarget(Some(self)) };
            menu.addItem(&copy_url);

            let copy_port = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str("Copy Port"),
                    Some(sel!(ctxCopyPort:)),
                    &NSString::from_str(""),
                )
            };
            unsafe { copy_port.setTarget(Some(self)) };
            menu.addItem(&copy_port);

            menu.addItem(&NSMenuItem::separatorItem(mtm));

            let open_item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str("Open in Browser"),
                    Some(sel!(actionOpen:)),
                    &NSString::from_str(""),
                )
            };
            unsafe { open_item.setTarget(Some(self)) };
            menu.addItem(&open_item);

            menu.addItem(&NSMenuItem::separatorItem(mtm));

            let hide_item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str("Hide…"),
                    Some(sel!(actionHide:)),
                    &NSString::from_str(""),
                )
            };
            unsafe { hide_item.setTarget(Some(self)) };
            menu.addItem(&hide_item);

            let kill_item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str("Kill Server"),
                    Some(sel!(actionKill:)),
                    &NSString::from_str(""),
                )
            };
            unsafe { kill_item.setTarget(Some(self)) };
            menu.addItem(&kill_item);

            Retained::autorelease_return(menu)
        }

        #[unsafe(method(actionHide:))]
        fn action_hide(&self, _sender: Option<&AnyObject>) {
            let entry = self.ivars().entry.clone();
            if let Some(ref cb) = *self.ivars().on_hide.borrow() {
                cb(entry);
            }
        }

        #[unsafe(method(actionKill:))]
        fn action_kill(&self, _sender: Option<&AnyObject>) {
            let entry = &self.ivars().entry;
            if let Some(ref cb) = *self.ivars().on_kill.borrow() {
                cb(entry.pid, entry.port);
            }
        }

        #[unsafe(method(actionOpen:))]
        fn action_open(&self, _sender: Option<&AnyObject>) {
            let url = self.ivars().entry.url();
            if let Some(ref cb) = *self.ivars().on_open.borrow() {
                cb(url);
            }
        }

        #[unsafe(method(ctxCopyUrl:))]
        fn ctx_copy_url(&self, _sender: Option<&AnyObject>) {
            copy_to_pasteboard(&self.ivars().entry.url());
        }

        #[unsafe(method(ctxCopyPort:))]
        fn ctx_copy_port(&self, _sender: Option<&AnyObject>) {
            copy_to_pasteboard(&self.ivars().entry.port.to_string());
        }
    }
);

impl PortRowView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        mtm: MainThreadMarker,
        entry: ActivePort,
        y: f64,
        show_top_divider: bool,
        now_secs: i64,
        on_kill: KillCallback,
        on_open: OpenCallback,
        on_hide: HideCallback,
    ) -> Retained<Self> {
        let frame = CGRect::new(CGPoint::new(0.0, y), CGSize::new(POPOVER_WIDTH, ROW_HEIGHT));
        let this = mtm.alloc::<Self>().set_ivars(PortRowIvars {
            entry: entry.clone(),
            title_label: RefCell::new(None),
            actions_container: RefCell::new(None),
            hover_area: RefCell::new(None),
            on_kill: RefCell::new(Some(on_kill)),
            on_open: RefCell::new(Some(on_open)),
            on_hide: RefCell::new(Some(on_hide)),
        });
        let row: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };

        if show_top_divider {
            let div = DividerView::new(
                mtm,
                CGRect::new(
                    CGPoint::new(16.0, 0.0),
                    CGSize::new(POPOVER_WIDTH - 32.0, 1.0),
                ),
            );
            row.addSubview(&div);
        }

        // Green dot
        let dot = DotView::new(
            mtm,
            CGRect::new(CGPoint::new(16.0, 13.0), CGSize::new(6.0, 6.0)),
            false,
        );
        row.addSubview(&dot);

        // Project name
        let title = make_label(
            mtm,
            &entry.project_name,
            CGRect::new(CGPoint::new(28.0, 7.0), CGSize::new(TITLE_WIDTH_IDLE, 18.0)),
            &font_row_title(),
            &NSColor::labelColor(),
            NSLineBreakMode::ByTruncatingTail,
        );
        row.addSubview(&title);
        *row.ivars().title_label.borrow_mut() = Some(title);

        // Hover action buttons container ("Hide" + "Kill" + "Open")
        let actions = FlippedView::new(
            mtm,
            CGRect::new(CGPoint::new(POPOVER_WIDTH - 150.0, 6.0), CGSize::new(134.0, 22.0)),
        );
        let hide_btn = PillButton::new_text(
            mtm,
            "Hide",
            CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(42.0, 20.0)),
            false,
            false,
        );
        unsafe {
            hide_btn.setTarget(Some(&*row));
            hide_btn.setAction(Some(sel!(actionHide:)));
        }
        let kill_btn = PillButton::new_text(
            mtm,
            "Kill",
            CGRect::new(CGPoint::new(46.0, 0.0), CGSize::new(38.0, 20.0)),
            true,
            false,
        );
        unsafe {
            kill_btn.setTarget(Some(&*row));
            kill_btn.setAction(Some(sel!(actionKill:)));
        }
        let open_btn = PillButton::new_text(
            mtm,
            "Open",
            CGRect::new(CGPoint::new(88.0, 0.0), CGSize::new(46.0, 20.0)),
            false,
            true,
        );
        unsafe {
            open_btn.setTarget(Some(&*row));
            open_btn.setAction(Some(sel!(actionOpen:)));
        }
        actions.addSubview(&hide_btn);
        actions.addSubview(&kill_btn);
        actions.addSubview(&open_btn);
        actions.setHidden(true);
        row.addSubview(&actions);
        *row.ivars().actions_container.borrow_mut() = Some(actions.into_super());

        // Second line: branch + :port + uptime
        let mut x = 16.0;
        let line2_y = 29.0;

        if !entry.branch.is_empty() {
            if let Some(icon) = sf_symbol("arrow.triangle.branch", 10.5, unsafe { NSFontWeightMedium }) {
                let iv = NSImageView::initWithFrame(
                    mtm.alloc(),
                    CGRect::new(CGPoint::new(x, line2_y + 1.0), CGSize::new(12.0, 12.0)),
                );
                iv.setImage(Some(&icon));
                iv.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
                row.addSubview(&iv);
                x += 15.0;
            }
            let max_branch_w = 170.0;
            let branch_lbl = make_label(
                mtm,
                &entry.branch,
                CGRect::new(CGPoint::new(x, line2_y), CGSize::new(max_branch_w, 15.0)),
                &font_caption(),
                &NSColor::secondaryLabelColor(),
                NSLineBreakMode::ByTruncatingMiddle,
            );
            branch_lbl.sizeToFit();
            let mut bf = branch_lbl.frame();
            if bf.size.width > max_branch_w {
                bf.size.width = max_branch_w;
                branch_lbl.setFrame(bf);
            }
            row.addSubview(&branch_lbl);
            x += bf.size.width + 6.0;
        }

        let port_lbl = make_label(
            mtm,
            &format!(":{}", entry.port),
            CGRect::new(CGPoint::new(x, line2_y), CGSize::new(62.0, 15.0)),
            &font_mono_caption(),
            &NSColor::tertiaryLabelColor(),
            NSLineBreakMode::ByClipping,
        );
        row.addSubview(&port_lbl);

        if let Some(start) = entry.start_time_secs {
            let up_str = format_uptime(start, now_secs);
            let up_lbl = make_label(
                mtm,
                &up_str,
                CGRect::new(
                    CGPoint::new(POPOVER_WIDTH - 86.0, line2_y),
                    CGSize::new(70.0, 15.0),
                ),
                &font_caption(),
                &NSColor::tertiaryLabelColor(),
                NSLineBreakMode::ByClipping,
            );
            up_lbl.setAlignment(NSTextAlignment::Right);
            row.addSubview(&up_lbl);
        }

        row
    }
}

fn make_label(
    mtm: MainThreadMarker,
    text: &str,
    frame: CGRect,
    font: &objc2_app_kit::NSFont,
    color: &NSColor,
    line_break: NSLineBreakMode,
) -> Retained<NSTextField> {
    let lbl = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    lbl.setFrame(frame);
    lbl.setFont(Some(font));
    lbl.setTextColor(Some(color));
    lbl.setLineBreakMode(line_break);
    lbl.setMaximumNumberOfLines(1);
    lbl
}

// ---------------------------------------------------------------------------
// Complete popover content builder (built lazily on open, released on close)
// ---------------------------------------------------------------------------

pub struct PopoverContent {
    pub view: Retained<NSView>,
    pub size: CGSize,
}

pub fn build_popover_content(
    mtm: MainThreadMarker,
    target: &NSObject,
    entries: &[ActivePort],
    last_error: Option<&str>,
    on_kill_factory: impl Fn() -> KillCallback,
    on_open_factory: impl Fn() -> OpenCallback,
    on_hide_factory: impl Fn() -> HideCallback,
) -> PopoverContent {
    let body_content_h = if last_error.is_some() && entries.is_empty() {
        118.0
    } else if entries.is_empty() {
        104.0
    } else {
        (entries.len() as f64) * ROW_HEIGHT + 6.0
    };
    let visible_body_h = body_content_h.min(MAX_LIST_HEIGHT);
    let total_h = HEADER_HEIGHT + 1.0 + visible_body_h;

    let root = FlippedView::new(
        mtm,
        CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(POPOVER_WIDTH, total_h)),
    );

    // Header title
    let title = make_label(
        mtm,
        "Port Menu",
        CGRect::new(CGPoint::new(16.0, 11.0), CGSize::new(140.0, 18.0)),
        &font_headline(),
        &NSColor::labelColor(),
        NSLineBreakMode::ByClipping,
    );
    root.addSubview(&title);

    // Header right buttons: [Kill all] [power] [ellipsis]
    let ellipsis_btn = PillButton::new_icon(
        mtm,
        "ellipsis",
        "Settings",
        CGRect::new(CGPoint::new(POPOVER_WIDTH - 40.0, 9.0), CGSize::new(24.0, 22.0)),
    );
    unsafe {
        ellipsis_btn.setTarget(Some(target));
        ellipsis_btn.setAction(Some(sel!(actionSettings:)));
    }
    root.addSubview(&ellipsis_btn);

    let quit_btn = PillButton::new_icon(
        mtm,
        "power",
        "Quit Port Menu",
        CGRect::new(CGPoint::new(POPOVER_WIDTH - 66.0, 9.0), CGSize::new(24.0, 22.0)),
    );
    unsafe {
        quit_btn.setTarget(Some(target));
        quit_btn.setAction(Some(sel!(actionQuit:)));
    }
    root.addSubview(&quit_btn);

    if !entries.is_empty() {
        let kill_all_btn = PillButton::new_text(
            mtm,
            "Kill all",
            CGRect::new(CGPoint::new(POPOVER_WIDTH - 124.0, 9.0), CGSize::new(54.0, 22.0)),
            true,
            false,
        );
        unsafe {
            kill_all_btn.setTarget(Some(target));
            kill_all_btn.setAction(Some(sel!(actionKillAll:)));
        }
        root.addSubview(&kill_all_btn);
    }

    // Header bottom divider
    let header_div = DividerView::new(
        mtm,
        CGRect::new(CGPoint::new(0.0, HEADER_HEIGHT), CGSize::new(POPOVER_WIDTH, 1.0)),
    );
    root.addSubview(&header_div);

    let body_y = HEADER_HEIGHT + 1.0;

    if let Some(err) = last_error
        && entries.is_empty()
    {
        let err_title = make_label(
            mtm,
            "Scan failed",
            CGRect::new(CGPoint::new(16.0, body_y + 20.0), CGSize::new(POPOVER_WIDTH - 32.0, 18.0)),
            &font_row_title(),
            &NSColor::systemOrangeColor(),
            NSLineBreakMode::ByClipping,
        );
        err_title.setAlignment(NSTextAlignment::Center);
        root.addSubview(&err_title);

        let err_msg = make_label(
            mtm,
            err,
            CGRect::new(CGPoint::new(20.0, body_y + 42.0), CGSize::new(POPOVER_WIDTH - 40.0, 16.0)),
            &font_caption(),
            &NSColor::secondaryLabelColor(),
            NSLineBreakMode::ByTruncatingTail,
        );
        err_msg.setAlignment(NSTextAlignment::Center);
        root.addSubview(&err_msg);

        let retry = PillButton::new_text(
            mtm,
            "Retry",
            CGRect::new(
                CGPoint::new((POPOVER_WIDTH - 64.0) / 2.0, body_y + 70.0),
                CGSize::new(64.0, 24.0),
            ),
            false,
            true,
        );
        unsafe {
            retry.setTarget(Some(target));
            retry.setAction(Some(sel!(actionRefresh:)));
        }
        root.addSubview(&retry);
    } else if entries.is_empty() {
        let empty = make_label(
            mtm,
            "No dev servers detected",
            CGRect::new(CGPoint::new(16.0, body_y + 40.0), CGSize::new(POPOVER_WIDTH - 32.0, 18.0)),
            &font_row_title(),
            &NSColor::secondaryLabelColor(),
            NSLineBreakMode::ByClipping,
        );
        empty.setAlignment(NSTextAlignment::Center);
        root.addSubview(&empty);
    } else {
        let now_secs = unix_now_secs();
        let list_doc = FlippedView::new(
            mtm,
            CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(POPOVER_WIDTH, body_content_h)),
        );
        for (idx, entry) in entries.iter().enumerate() {
            let row = PortRowView::new(
                mtm,
                entry.clone(),
                (idx as f64) * ROW_HEIGHT,
                idx > 0,
                now_secs,
                on_kill_factory(),
                on_open_factory(),
                on_hide_factory(),
            );
            list_doc.addSubview(&row);
        }

        if body_content_h > MAX_LIST_HEIGHT {
            let scroll = NSScrollView::initWithFrame(
                mtm.alloc(),
                CGRect::new(
                    CGPoint::new(0.0, body_y),
                    CGSize::new(POPOVER_WIDTH, visible_body_h),
                ),
            );
            scroll.setDrawsBackground(false);
            scroll.setHasVerticalScroller(true);
            scroll.setAutohidesScrollers(true);
            scroll.setDocumentView(Some(&list_doc));
            root.addSubview(&scroll);
        } else {
            list_doc.setFrameOrigin(CGPoint::new(0.0, body_y));
            root.addSubview(&list_doc);
        }
    }

    PopoverContent {
        view: root.into_super(),
        size: CGSize::new(POPOVER_WIDTH, total_h),
    }
}

// ---------------------------------------------------------------------------
// Inline Hide Prompt — choose custom hours or hide forever
// ---------------------------------------------------------------------------

pub struct HidePromptContent {
    pub view: Retained<NSView>,
    pub size: CGSize,
    pub hours_field: Retained<NSTextField>,
    pub error_label: Retained<NSTextField>,
}

pub fn build_hide_prompt_content(
    mtm: MainThreadMarker,
    target: &NSObject,
    field_delegate: &objc2::runtime::ProtocolObject<dyn NSTextFieldDelegate>,
    entry: &ActivePort,
) -> HidePromptContent {
    let total_h = 104.0;
    let root = FlippedView::new(
        mtm,
        CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(POPOVER_WIDTH, total_h)),
    );

    // Header
    let title = make_label(
        mtm,
        &format!("Hide {}", entry.project_name),
        CGRect::new(CGPoint::new(16.0, 11.0), CGSize::new(244.0, 18.0)),
        &font_headline(),
        &NSColor::labelColor(),
        NSLineBreakMode::ByTruncatingTail,
    );
    root.addSubview(&title);

    let cancel_btn = PillButton::new_text(
        mtm,
        "Cancel",
        CGRect::new(CGPoint::new(POPOVER_WIDTH - 68.0, 9.0), CGSize::new(52.0, 22.0)),
        false,
        false,
    );
    unsafe {
        cancel_btn.setTarget(Some(target));
        cancel_btn.setAction(Some(sel!(actionCancelHide:)));
    }
    root.addSubview(&cancel_btn);

    let header_div = DividerView::new(
        mtm,
        CGRect::new(CGPoint::new(0.0, HEADER_HEIGHT), CGSize::new(POPOVER_WIDTH, 1.0)),
    );
    root.addSubview(&header_div);

    // Single clean row: [ 2 ] hours [Hide]          [Hide Forever]
    // Use NSTextFieldDelegate (insertNewline:) instead of target/action so losing focus or
    // clicking Cancel/Hide Forever never auto-submits the default hours value.
    let row_y = HEADER_HEIGHT + 1.0 + 18.0;
    let hours_field = NSTextField::textFieldWithString(&NSString::from_str("2"), mtm);
    hours_field.setFrame(CGRect::new(CGPoint::new(16.0, row_y), CGSize::new(48.0, 24.0)));
    hours_field.setEditable(true);
    hours_field.setBezeled(true);
    hours_field.setBezelStyle(NSTextFieldBezelStyle::RoundedBezel);
    hours_field.setAlignment(NSTextAlignment::Center);
    hours_field.setFont(Some(&font_caption_medium()));
    hours_field.setPlaceholderString(Some(&NSString::from_str("2")));
    unsafe { hours_field.setDelegate(Some(field_delegate)) };
    root.addSubview(&hours_field);

    let unit_lbl = make_label(
        mtm,
        "hours",
        CGRect::new(CGPoint::new(70.0, row_y + 5.0), CGSize::new(38.0, 15.0)),
        &font_caption(),
        &NSColor::secondaryLabelColor(),
        NSLineBreakMode::ByClipping,
    );
    root.addSubview(&unit_lbl);

    let custom_btn = PillButton::new_text(
        mtm,
        "Hide",
        CGRect::new(CGPoint::new(112.0, row_y), CGSize::new(48.0, 24.0)),
        false,
        true,
    );
    unsafe {
        custom_btn.setTarget(Some(target));
        custom_btn.setAction(Some(sel!(actionHideCustomHours:)));
    }
    root.addSubview(&custom_btn);

    let forever_btn = PillButton::new_text(
        mtm,
        "Hide Forever",
        CGRect::new(
            CGPoint::new(POPOVER_WIDTH - 110.0, row_y),
            CGSize::new(94.0, 24.0),
        ),
        false,
        true,
    );
    unsafe {
        forever_btn.setTarget(Some(target));
        forever_btn.setAction(Some(sel!(actionHideForever:)));
    }
    root.addSubview(&forever_btn);

    let error_label = make_label(
        mtm,
        "Enter hours > 0",
        CGRect::new(
            CGPoint::new(16.0, row_y + 27.0),
            CGSize::new(POPOVER_WIDTH - 32.0, 14.0),
        ),
        &font_caption(),
        &NSColor::systemRedColor(),
        NSLineBreakMode::ByClipping,
    );
    error_label.setHidden(true);
    root.addSubview(&error_label);

    HidePromptContent {
        view: root.into_super(),
        size: CGSize::new(POPOVER_WIDTH, total_h),
        hours_field,
        error_label,
    }
}
