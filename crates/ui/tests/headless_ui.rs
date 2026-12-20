use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSApplication, NSBackingStoreType, NSBitmapImageFileType, NSClipView,
    NSControlTextEditingDelegate, NSScrollView, NSTextField, NSTextFieldDelegate, NSView, NSWindow,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSDictionary, NSObject, NSObjectProtocol};
use port_menu_core::model::{ActivePort, unix_now_secs};
use port_menu_ui::views::{POPOVER_WIDTH, build_hide_prompt_content, build_popover_content};
use std::path::PathBuf;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PMHeadlessTestTarget"]
    struct TestTarget;

    unsafe impl NSObjectProtocol for TestTarget {}
    unsafe impl NSControlTextEditingDelegate for TestTarget {}
    unsafe impl NSTextFieldDelegate for TestTarget {}
);

impl TestTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        unsafe { msg_send![mtm.alloc::<Self>(), init] }
    }
}

struct HeadlessWindowHost {
    window: Retained<NSWindow>,
    root_view: Retained<NSView>,
}

impl HeadlessWindowHost {
    fn new(mtm: MainThreadMarker, view: Retained<NSView>, size: CGSize, dark: bool) -> Self {
        let _app = NSApplication::sharedApplication(mtm);
        let rect = CGRect::new(CGPoint::new(-20_000.0, -20_000.0), size);
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                rect,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        let appearance_name = unsafe {
            if dark {
                NSAppearanceNameDarkAqua
            } else {
                NSAppearanceNameAqua
            }
        };
        if let Some(appearance) = NSAppearance::appearanceNamed(appearance_name) {
            window.setAppearance(Some(&appearance));
        }
        window.setContentView(Some(&view));
        window.layoutIfNeeded();
        view.layoutSubtreeIfNeeded();
        Self {
            window,
            root_view: view,
        }
    }

    fn set_dark(&self, dark: bool) {
        let appearance_name = unsafe {
            if dark {
                NSAppearanceNameDarkAqua
            } else {
                NSAppearanceNameAqua
            }
        };
        if let Some(appearance) = NSAppearance::appearanceNamed(appearance_name) {
            self.window.setAppearance(Some(&appearance));
        }
        self.window.layoutIfNeeded();
        self.root_view.layoutSubtreeIfNeeded();
    }

    fn assert_layout_invariants(&self) {
        self.window.layoutIfNeeded();
        self.root_view.layoutSubtreeIfNeeded();
        let root_bounds = self.root_view.bounds();
        assert!(root_bounds.size.width > 0.0 && root_bounds.size.height > 0.0);

        fn walk(root: &NSView, root_bounds: CGRect, view: &NSView, clip_doc: Option<&NSView>) {
            if view.isHidden() {
                return;
            }
            let frame = view.frame();
            assert!(
                frame.origin.x.is_finite()
                    && frame.origin.y.is_finite()
                    && frame.size.width.is_finite()
                    && frame.size.height.is_finite(),
                "non-finite frame: {frame:?}"
            );
            assert!(
                frame.size.width >= 0.0 && frame.size.height >= 0.0,
                "negative size: {frame:?}"
            );

            let tol = 1.0;
            let is_root = std::ptr::eq(view as *const NSView, root as *const NSView);
            if !is_root && frame.size.width > 0.0 && frame.size.height > 0.0 {
                if let Some(doc) = clip_doc {
                    let is_doc = std::ptr::eq(view as *const NSView, doc as *const NSView);
                    if !is_doc {
                        let doc_bounds = doc.bounds();
                        let rect = view.convertRect_toView(view.bounds(), Some(doc));
                        assert!(
                            rect.origin.x >= doc_bounds.origin.x - tol
                                && rect.origin.x + rect.size.width
                                    <= doc_bounds.origin.x + doc_bounds.size.width + tol
                                && rect.origin.y >= doc_bounds.origin.y - tol
                                && rect.origin.y + rect.size.height
                                    <= doc_bounds.origin.y + doc_bounds.size.height + tol,
                            "scroll descendant overflows document bounds: {rect:?} vs {doc_bounds:?}"
                        );
                    }
                    let rect_in_root = view.convertRect_toView(view.bounds(), Some(root));
                    assert!(
                        rect_in_root.origin.x >= root_bounds.origin.x - tol
                            && rect_in_root.origin.x + rect_in_root.size.width
                                <= root_bounds.origin.x + root_bounds.size.width + tol,
                        "scroll descendant overflows root width: {rect_in_root:?} vs {root_bounds:?}"
                    );
                } else {
                    let rect = view.convertRect_toView(view.bounds(), Some(root));
                    assert!(
                        rect.origin.x >= root_bounds.origin.x - tol
                            && rect.origin.x + rect.size.width
                                <= root_bounds.origin.x + root_bounds.size.width + tol
                            && rect.origin.y >= root_bounds.origin.y - tol
                            && rect.origin.y + rect.size.height
                                <= root_bounds.origin.y + root_bounds.size.height + tol,
                        "subview overflows root bounds: {rect:?} vs {root_bounds:?}"
                    );
                }
            }

            if let Some(clip) = view.downcast_ref::<NSClipView>()
                && let Some(doc_view) = clip.documentView()
            {
                walk(root, root_bounds, &doc_view, Some(&doc_view));
                return;
            }

            let subviews = view.subviews();
            for i in 0..subviews.count() {
                let sub = subviews.objectAtIndex(i);
                walk(root, root_bounds, &sub, clip_doc);
            }
        }

        walk(&self.root_view, root_bounds, &self.root_view, None);
    }

    fn collect_labels(&self) -> Vec<String> {
        let mut out = Vec::new();
        fn walk(view: &NSView, out: &mut Vec<String>) {
            if view.isHidden() {
                return;
            }
            if let Some(tf) = view.downcast_ref::<NSTextField>() {
                out.push(tf.stringValue().to_string());
            }
            let subviews = view.subviews();
            for i in 0..subviews.count() {
                let sub = subviews.objectAtIndex(i);
                walk(&sub, out);
            }
        }
        walk(&self.root_view, &mut out);
        out
    }

    fn has_scroll_view(&self) -> bool {
        fn walk(view: &NSView) -> bool {
            if view.downcast_ref::<NSScrollView>().is_some() {
                return true;
            }
            let subviews = view.subviews();
            for i in 0..subviews.count() {
                let sub = subviews.objectAtIndex(i);
                if walk(&sub) {
                    return true;
                }
            }
            false
        }
        walk(&self.root_view)
    }

    fn render_offscreen_snapshot(&self, name: &str) {
        self.window.layoutIfNeeded();
        self.root_view.layoutSubtreeIfNeeded();
        let bounds = self.root_view.bounds();
        let rep = self
            .root_view
            .bitmapImageRepForCachingDisplayInRect(bounds)
            .expect("bitmapImageRepForCachingDisplayInRect returned nil");
        self.root_view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);

        let empty_props = NSDictionary::new();
        let png = unsafe {
            rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &empty_props)
        }
        .expect("PNG encoding failed");
        let bytes = png.to_vec();
        assert!(
            bytes.len() > 256,
            "rendered PNG for {name} was unexpectedly small ({} bytes)",
            bytes.len()
        );

        if let Ok(dir) = std::env::var("HEADLESS_SNAPSHOT_DIR")
            && !dir.is_empty()
        {
            let dir_path = PathBuf::from(dir);
            std::fs::create_dir_all(&dir_path).expect("failed to create HEADLESS_SNAPSHOT_DIR");
            std::fs::write(dir_path.join(format!("{name}.png")), bytes)
                .expect("failed to write snapshot PNG");
        }
    }
}

impl Drop for HeadlessWindowHost {
    fn drop(&mut self) {
        self.window.orderOut(None);
        self.window.setContentView(None);
    }
}

fn sample_port(port: u16, pid: i32, name: &str, branch: &str) -> ActivePort {
    ActivePort {
        port,
        pid,
        project_name: name.to_string(),
        branch: branch.to_string(),
        start_time_secs: Some(unix_now_secs() - 320),
        owner_id: Some(format!("project:{name}")),
    }
}

fn test_empty_and_error_states(mtm: MainThreadMarker) {
    let target = TestTarget::new(mtm);

    let empty = build_popover_content(
        mtm,
        &target,
        &[],
        None,
        || Box::new(|_, _| {}),
        || Box::new(|_| {}),
        || Box::new(|_| {}),
    );
    assert_eq!(empty.size.width, POPOVER_WIDTH);
    let host = HeadlessWindowHost::new(mtm, empty.view, empty.size, false);
    assert!(host.root_view.window().is_some());
    host.assert_layout_invariants();
    let labels = host.collect_labels();
    assert!(labels.iter().any(|s| s == "Port Menu"));
    assert!(labels.iter().any(|s| s == "No dev servers detected"));
    assert!(!host.has_scroll_view());
    host.render_offscreen_snapshot("port-menu-empty-light");
    drop(host);

    let failed = build_popover_content(
        mtm,
        &target,
        &[],
        Some("lsof exited with status 1"),
        || Box::new(|_, _| {}),
        || Box::new(|_| {}),
        || Box::new(|_| {}),
    );
    let err_host = HeadlessWindowHost::new(mtm, failed.view, failed.size, false);
    err_host.assert_layout_invariants();
    let err_labels = err_host.collect_labels();
    assert!(err_labels.iter().any(|s| s == "Scan failed"));
    assert!(err_labels.iter().any(|s| s.contains("lsof exited")));
    err_host.render_offscreen_snapshot("port-menu-error-light");
}

fn test_small_and_scrollable_port_lists(mtm: MainThreadMarker) {
    let target = TestTarget::new(mtm);
    let small_entries = vec![
        sample_port(3000, 1001, "dayline-website", "main"),
        sample_port(4321, 1002, "stillmic-web", "feat/audio"),
        sample_port(5173, 1003, "landing-kit", "chore/kit"),
    ];
    let small = build_popover_content(
        mtm,
        &target,
        &small_entries,
        None,
        || Box::new(|_, _| {}),
        || Box::new(|_| {}),
        || Box::new(|_| {}),
    );
    let small_host = HeadlessWindowHost::new(mtm, small.view, small.size, false);
    small_host.assert_layout_invariants();
    assert!(!small_host.has_scroll_view());
    let labels = small_host.collect_labels();
    assert!(labels.iter().any(|s| s == "dayline-website"));
    assert!(labels.iter().any(|s| s == ":3000"));
    small_host.render_offscreen_snapshot("port-menu-list-light");
    small_host.set_dark(true);
    small_host.render_offscreen_snapshot("port-menu-list-dark");
    drop(small_host);

    // 12 rows exceed MAX_LIST_HEIGHT (420pt), so the popover caps its height and embeds an NSScrollView.
    let many_entries: Vec<ActivePort> = (0..12)
        .map(|i| sample_port(3000 + i, 2000 + i as i32, &format!("service-{i}"), "main"))
        .collect();
    let long = build_popover_content(
        mtm,
        &target,
        &many_entries,
        None,
        || Box::new(|_, _| {}),
        || Box::new(|_| {}),
        || Box::new(|_| {}),
    );
    assert_eq!(long.size.height, 461.0);
    let long_host = HeadlessWindowHost::new(mtm, long.view, long.size, false);
    long_host.assert_layout_invariants();
    assert!(long_host.has_scroll_view());
    long_host.render_offscreen_snapshot("port-menu-scrollable-light");
}

fn test_hide_prompt_layout(mtm: MainThreadMarker) {
    let target = TestTarget::new(mtm);
    let delegate = objc2::runtime::ProtocolObject::from_ref(&*target);
    let entry = sample_port(3000, 1001, "dayline-website", "main");
    let prompt = build_hide_prompt_content(mtm, &target, delegate, &entry);

    let host = HeadlessWindowHost::new(mtm, prompt.view, prompt.size, false);
    host.assert_layout_invariants();
    assert_eq!(prompt.hours_field.stringValue().to_string(), "2");
    assert!(prompt.error_label.isHidden());
    let labels = host.collect_labels();
    assert!(labels.iter().any(|s| s == "Hide dayline-website"));
    host.render_offscreen_snapshot("port-menu-hide-prompt-light");
}

fn main() {
    let mtm = MainThreadMarker::new().expect("headless_ui harness must run on macOS main thread");
    test_empty_and_error_states(mtm);
    test_small_and_scrollable_port_lists(mtm);
    test_hide_prompt_layout(mtm);
    println!("headless_ui: 3/3 AppKit UI tests passed");
}
