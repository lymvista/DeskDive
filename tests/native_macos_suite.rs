use deskdive::desktop::Rect;
#[path = "../src/overlay/macos/viewport.rs"]
mod viewport;
use viewport::clamp_viewport;
fn r(x: i32, y: i32, width: u32, height: u32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}
#[test]
fn clipped_bitmap_preserves_source_coordinates() {
    let visible = r(-100, 10, 100, 80);
    assert_eq!(
        clamp_viewport(r(-120, 5, 40, 20), visible),
        Some((r(-100, 10, 20, 15), r(20, 5, 20, 15)))
    );
}
#[test]
fn viewport_edges_are_half_open() {
    let v = r(-100, 10, 100, 80);
    for b in [
        r(0, 10, 1, 1),
        r(-101, 9, 1, 1),
        r(-1, 90, 2, 1),
        r(-50, 20, 0, 5),
        r(-50, 20, 1, 0),
    ] {
        assert_eq!(clamp_viewport(b, v), None);
    }
    assert_eq!(
        clamp_viewport(r(-1, 89, 20, 20), v),
        Some((r(-1, 89, 1, 1), r(0, 0, 1, 1)))
    );
    assert_eq!(
        clamp_viewport(r(-101, 0, 200, 200), v),
        Some((v, r(1, 10, 100, 80)))
    );
    assert_eq!(clamp_viewport(v, v), Some((v, r(0, 0, 100, 80))));
    let edge = r(i32::MAX, 0, 1, 1);
    assert_eq!(clamp_viewport(edge, edge), Some((edge, r(0, 0, 1, 1))));
}

#[path = "../src/desktop/macos/protected.rs"]
mod protected;
#[test]
fn protected_input_requires_positive_focus_evidence() {
    use protected::{ProtectedEntryReason::*, ax_attribute, evaluate_protected_entry as check};
    let role = Some("AXTextField");
    let sub = ax_attribute(0, Some("AXSearchField"));
    let secure = Some("AXSecureTextField");
    assert_eq!(check(false, true, role, sub), Ok(()));
    assert_eq!(check(true, false, None, Ok(None)), Err(SecureInput));
    assert_eq!(check(false, false, role, Ok(None)), Err(Untrusted));
    assert_eq!(check(false, true, secure, Ok(None)), Err(SecureField));
    assert_eq!(check(false, true, role, Ok(secure)), Err(SecureField));
    assert_eq!(check(false, true, None, Ok(secure)), Err(SecureField));
    assert_eq!(
        check(false, true, secure, Err(UnknownFocus)),
        Err(SecureField)
    );
    for status in [-25212, -25205] {
        for control in ["AXTextField", "AXTextArea"] {
            assert_eq!(
                check(false, true, Some(control), ax_attribute(status, None)),
                Ok(())
            );
        }
    }
    for missing in [None, Some("")] {
        assert_eq!(check(false, true, missing, Ok(None)), Err(UnknownFocus));
        assert_eq!(
            check(false, true, missing, Ok(Some("AXSearchField"))),
            Err(UnknownFocus)
        );
    }
    for invalid in [
        ax_attribute(-25204, None),
        ax_attribute(0, None),
        Ok(Some("")),
    ] {
        assert_eq!(check(false, true, role, invalid), Err(UnknownFocus));
    }
}
#[path = "../src/desktop/macos/filter.rs"]
mod filter;
#[test]
fn filters_survive_only_unchanged_or_shrinking_visibility() {
    use filter::FilterCacheState;
    let key = |display, generation, ids| FilterCacheState {
        display,
        generation,
        ids,
    };
    let all = key(1, 1, [9, 2, 4]);
    let pair = key(1, 2, [2, 9, 0]);
    let hidden = key(1, 3, [0; 3]);
    assert!(all.covers(key(1, 1, [4, 9, 2])));
    assert!(all.covers(pair));
    assert!(pair.covers(hidden));
    assert!(!hidden.covers(key(1, 4, [9, 2, 0])));
    assert!(!pair.covers(key(1, 3, [9, 2, 4])));
    assert!(!pair.covers(key(1, 3, [9, 7, 0])));
    assert!(!pair.covers(key(2, 3, [9, 0, 0])));
    assert!(!pair.covers(key(1, 3, [9, 2, 0])));
    assert!(!pair.covers(key(1, 1, [9, 0, 0])));
}
#[path = "../src/overlay/macos/wake.rs"]
mod wake;
#[test]
fn wake_before_wait_is_not_lost() {
    use std::{sync::Arc, time::Duration};
    let signal = Arc::new(wake::Signal::default());
    signal.notify();
    assert!(signal.wait(Some(Duration::ZERO)));
    assert!(!signal.wait(Some(Duration::ZERO)));
    let other = signal.clone();
    let t = std::thread::spawn(move || other.notify());
    assert!(signal.wait(None));
    t.join().unwrap();
}
#[test]
fn retina_visible_frame_rounds_inward_on_negative_display() {
    let screen = r(-2000, -200, 2000, 1600);
    assert_eq!(
        viewport::visible_pixels(
            screen,
            (-1000., 100., 800.),
            (-980.25, 110., 980.25, 765.75),
            2.
        ),
        r(-1960, -151, 1960, 1531)
    );
}
#[test]
fn clipped_pointer_uses_full_bitmap_for_hit_testing() {
    let v = viewport::Viewport {
        screen: r(100, 20, 20, 50),
        crop_offset: (10, 5),
    };
    assert_eq!(v.coordinates((2, 3)), ((102, 23), (12, 8)));
    assert_eq!(v.coordinates((-5, 60)), ((95, 80), (5, 65)));
}
#[test]
fn pointer_rejects_unproven_clicks_and_keeps_drag_outside_region() {
    use viewport::Pointer;
    let mut p = Pointer::default();
    assert!(!p.accepts(1, (2, 2), true));
    p.region = Some(r(1, 1, 4, 4));
    assert!(!p.accepts(1, (2, 2), false));
    assert!(!p.accepts(1, (5, 2), true));
    assert!(!p.accepts(4, (2, 2), false));
    assert!(p.accepts(1, (2, 2), true));
    assert!(p.accepts(6, (10, 20), true));
    assert!(!p.accepts(2, (10, 20), false));
    assert!(p.accepts(2, (10, 20), true));
    assert!(!p.accepts(6, (10, 20), true));
    assert!(p.accepts(4, (2, 2), true));
    assert!(p.accepts(9, (10, 20), false));
}
#[test]
fn damage_across_displays_maps_both_source_and_destination() {
    let patch = r(90, 30, 25, 30);
    assert_eq!(
        viewport::damage_region(patch, r(100, 40, 80, 60)),
        Some((r(10, 10, 15, 20), r(0, 0, 15, 20)))
    );
    assert_eq!(
        viewport::damage_region(patch, r(0, 0, 100, 80)),
        Some((r(0, 0, 10, 30), r(90, 30, 10, 30)))
    );
    assert_eq!(viewport::damage_region(patch, r(115, 0, 100, 80)), None);
}
#[cfg(not(target_os = "macos"))]
#[path = "../src/tray/macos.rs"]
mod tray_macos;

#[test]
fn ordered_out_ids_are_omitted_but_missing_live_ids_fail_closed() {
    use filter::{active_ids, valid_hud};
    assert_eq!(active_ids([0; 3]), ([0; 3], 0));
    assert_eq!(active_ids([6, 0, 2]), ([2, 6, 0], 2));
    assert_eq!(active_ids([3, 9, 1]), ([1, 3, 9], 3));
    for (pill_surface, hit_region) in [(true, true), (false, false), (true, false)] {
        for panel in [false, true] {
            let ids = [
                3,
                if pill_surface { 9 } else { 0 },
                if panel { 1 } else { 0 },
            ];
            assert!(valid_hud(ids, pill_surface, panel));
            assert_eq!(
                active_ids(ids).1,
                1 + usize::from(pill_surface) + usize::from(panel)
            );
            assert_eq!(filter::on_overlay(ids, 0, hit_region), hit_region);
            for index in 0..3 {
                let mut invalid = ids;
                invalid[index] = if ids[index] == 0 { 7 } else { 0 };
                assert!(!valid_hud(invalid, pill_surface, panel));
            }
        }
    }
}

#[test]
fn monitor_falls_back_to_geometry_only_for_unknown_targets() {
    use filter::on_overlay;
    let shown = [1, 2, 3];
    assert!(on_overlay(shown, 2, false));
    assert!(on_overlay(shown, 3, false));
    assert!(!on_overlay([1, 2, 0], 3, true));
    assert!(!on_overlay(shown, 1, true));
    assert!(on_overlay(shown, 0, true));
    assert!(!on_overlay(shown, 0, false));
}

#[test]
fn panel_only_accepts_physical_down_within_visible_crop() {
    let v = viewport::Viewport {
        screen: r(200, -100, 12, 6),
        crop_offset: (4, 10),
    };
    assert!(v.panel_click(1, true, (201, -99)));
    assert!(!v.panel_click(1, false, (201, -99)));
    assert!(!v.panel_click(2, true, (201, -99)));
    assert!(!v.panel_click(1, true, (212, -99)));
}

#[test]
fn protected_key_down_guards_text_and_cmd_v_without_blocking_releases_or_controls() {
    assert!(protected::is_protected_key_down("a", false));
    assert!(protected::is_protected_key_down(" ", false));
    assert!(protected::is_protected_key_down("space", false));
    assert!(protected::is_protected_key_down("v", true));
    assert!(protected::is_protected_key_down("V", true));
    assert!(!protected::is_protected_key_down("a", true));
    assert!(!protected::is_protected_key_down("Escape", false));
    assert!(!protected::is_protected_key_down("Return", false));
    assert!(!protected::is_protected_key_down("Backspace", false));
    assert!(!protected::is_protected_key_down("Shift", false));
    assert!(!protected::is_protected_key_down("Left", false));
}

#[test]
fn companion_pass_through_ignores_painted_halo_margin_and_maps_interactive_points() {
    let region = Some(r(20, 20, 56, 56));
    let mut pointer = viewport::Pointer::default();
    pointer.region = region;
    assert!(viewport::should_ignore_mouse(
        pointer.region,
        Some((13, 48)),
        pointer.dragging()
    ));
    assert!(pointer.accepts(1, (40, 40), true));
    assert!(!viewport::should_ignore_mouse(
        pointer.region,
        Some((13, 48)),
        pointer.dragging()
    ));
    assert!(pointer.accepts(2, (13, 48), true));
    assert!(viewport::should_ignore_mouse(
        pointer.region,
        Some((13, 48)),
        pointer.dragging()
    ));
    assert!(!viewport::should_ignore_mouse(
        region,
        Some((40, 40)),
        false
    ));
    assert!(viewport::should_ignore_mouse(None, Some((40, 40)), false));
    let vp = viewport::Viewport {
        screen: r(0, 0, 76, 96),
        crop_offset: (20, 0),
    };
    assert_eq!(
        viewport::hit_rect_in_points(Some(r(20, 20, 56, 56)), vp, (100., 50.), 2.0),
        Some((100., 60., 28., 28.))
    );
    assert_eq!(
        viewport::hit_rect_in_points(Some(r(0, 20, 18, 56)), vp, (100., 50.), 2.0),
        None
    );
}

#[cfg(target_os = "macos")]
mod ime {
    use std::ffi::{CStr, CString, c_char};

    #[link(name = "deskdive_ime_fixture", kind = "static")]
    unsafe extern "C" {
        fn dd_fixture_view_new() -> *mut std::ffi::c_void;
        fn dd_fixture_view_release(handle: *mut std::ffi::c_void);
        fn dd_fixture_view_set_editing(handle: *mut std::ffi::c_void, editing: bool);
        fn dd_fixture_view_pop_event(
            handle: *mut std::ffi::c_void,
            text: *mut *const c_char,
        ) -> i32;
        fn dd_fixture_insert(
            handle: *mut std::ffi::c_void,
            utf8: *const c_char,
            location: usize,
            length: usize,
        );
        fn dd_fixture_mark(
            handle: *mut std::ffi::c_void,
            utf8: *const c_char,
            sel_location: usize,
            sel_length: usize,
            rep_location: usize,
            rep_length: usize,
        );
        fn dd_fixture_unmark(handle: *mut std::ffi::c_void);
        fn dd_fixture_command(handle: *mut std::ffi::c_void, selector: *const c_char);
        fn dd_fixture_set_caret(
            handle: *mut std::ffi::c_void,
            present: bool,
            x: f64,
            y: f64,
            height: f64,
        );
        fn dd_fixture_has_marked(handle: *mut std::ffi::c_void) -> bool;
        fn dd_fixture_marked_range(
            handle: *mut std::ffi::c_void,
            location: *mut i64,
            length: *mut i64,
        );
        fn dd_fixture_selected_range(
            handle: *mut std::ffi::c_void,
            location: *mut i64,
            length: *mut i64,
        );
        fn dd_fixture_substring(
            handle: *mut std::ffi::c_void,
            location: i64,
            length: i64,
            out: *mut c_char,
            out_size: usize,
            actual_location: *mut i64,
            actual_length: *mut i64,
        );
        fn dd_fixture_first_rect(
            handle: *mut std::ffi::c_void,
            x: *mut f64,
            y: *mut f64,
            height: *mut f64,
        );
        fn dd_fixture_window_frame(
            handle: *mut std::ffi::c_void,
            x: *mut f64,
            y: *mut f64,
            width: *mut f64,
            height: *mut f64,
        );
        fn dd_fixture_first_rect_actual(
            handle: *mut std::ffi::c_void,
            location: i64,
            length: i64,
            actual_location: *mut i64,
            actual_length: *mut i64,
        );
        fn dd_fixture_set_script(handle: *mut std::ffi::c_void, utf8: *const c_char);
        fn dd_fixture_key(handle: *mut std::ffi::c_void, chars: *const c_char, key_code: u16);
        fn dd_fixture_set_draft(handle: *mut std::ffi::c_void, utf8: *const c_char);
        fn dd_fixture_draft(handle: *mut std::ffi::c_void, out: *mut c_char, out_size: usize);
    }

    const NO_RANGE: usize = usize::MAX;

    fn view() -> *mut std::ffi::c_void {
        let handle = unsafe { dd_fixture_view_new() };
        assert!(!handle.is_null());
        unsafe { dd_fixture_view_set_editing(handle, true) };
        handle
    }

    fn pop(handle: *mut std::ffi::c_void) -> Vec<(i32, String)> {
        let mut events = Vec::new();
        loop {
            let mut text: *const c_char = std::ptr::null();
            let kind = unsafe { dd_fixture_view_pop_event(handle, &mut text) };
            if kind == 0 {
                break;
            }
            let body = if text.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(text) }
                    .to_string_lossy()
                    .into_owned()
            };
            events.push((kind, body));
        }
        events
    }

    fn mark(handle: *mut std::ffi::c_void, text: &str, sel: usize) {
        let c = std::ffi::CString::new(text).unwrap();
        unsafe { dd_fixture_mark(handle, c.as_ptr(), sel, 0, NO_RANGE, 0) };
    }

    fn insert(handle: *mut std::ffi::c_void, text: &str, range: Option<(usize, usize)>) {
        let c = std::ffi::CString::new(text).unwrap();
        let (location, length) = range.unwrap_or((NO_RANGE, 0));
        unsafe { dd_fixture_insert(handle, c.as_ptr(), location, length) };
    }

    fn command(handle: *mut std::ffi::c_void, selector: &str) {
        let c = std::ffi::CString::new(selector).unwrap();
        unsafe { dd_fixture_command(handle, c.as_ptr()) };
    }

    /// Drive the production keyDown: through the window's responder path, with
    /// only the IME callbacks scripted per line ("insert:<text>", "newline").
    fn key(handle: *mut std::ffi::c_void, script: &str) {
        let script = CString::new(script).unwrap();
        unsafe { dd_fixture_set_script(handle, script.as_ptr()) };
        let chars = CString::new("\r").unwrap();
        unsafe { dd_fixture_key(handle, chars.as_ptr(), 36) };
    }

    #[test]
    fn composed_text_commits_as_one_draft_snapshot() {
        let v = view();
        assert!(pop(v).is_empty());
        mark(v, "ni", 2);
        assert_eq!(pop(v), vec![(2, "ni".into())]);
        insert(v, "你好", None);
        assert_eq!(pop(v), vec![(1, "你好".into()), (2, "".into())]);
        assert!(!unsafe { dd_fixture_has_marked(v) });
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn return_commits_the_composition_instead_of_submitting() {
        let v = view();
        mark(v, "ma", 2);
        pop(v);
        command(v, "insertNewline:");
        assert_eq!(pop(v), vec![(1, "ma".into()), (2, "".into())]);
        // The following Return, with no composition, is a real submit.
        command(v, "insertNewline:");
        assert_eq!(pop(v), vec![(3, "".into())]);
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn return_entering_during_composition_never_submits_even_after_ime_commit() {
        let v = view();
        mark(v, "ni", 2);
        pop(v);
        // One physical Return: the IME commits first, then forwards newline.
        key(v, "insert:你\nnewline");
        assert_eq!(
            pop(v),
            vec![(1, "你".into()), (2, "".into())],
            "no ENTER event may be queued for the Return that committed"
        );
        // The next Return, with no composition, is a real submit.
        key(v, "newline");
        assert_eq!(pop(v), vec![(3, "".into())]);
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn return_key_without_composition_submits_through_key_down() {
        let v = view();
        key(v, "newline");
        assert_eq!(pop(v), vec![(3, "".into())]);
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn escape_cancels_composition_and_emits_escape_only_when_idle() {
        let v = view();
        mark(v, "ni", 2);
        pop(v);
        command(v, "cancelOperation:");
        assert_eq!(pop(v), vec![(2, "".into())]);
        assert!(!unsafe { dd_fixture_has_marked(v) });
        command(v, "cancelOperation:");
        assert_eq!(pop(v), vec![(4, "".into())]);
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn replacement_ranges_target_utf16_offsets_including_emoji() {
        let v = view();
        insert(v, "a", None);
        insert(v, "😀", None);
        insert(v, "b", None);
        let _ = pop(v);
        // "a😀b" is 4 UTF-16 units. Replace the emoji (1..3) with "好".
        insert(v, "好", Some((1, 2)));
        assert_eq!(pop(v), vec![(1, "a好b".into())]);
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn unmark_text_commits_the_marked_preview() {
        let v = view();
        mark(v, "wo", 2);
        pop(v);
        unsafe { dd_fixture_unmark(v) };
        assert_eq!(pop(v), vec![(1, "wo".into()), (2, "".into())]);
        assert!(!unsafe { dd_fixture_has_marked(v) });
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn delete_forward_is_ignored_and_delete_backward_removes_one_grapheme() {
        let v = view();
        insert(v, "A", None);
        insert(v, "😀", None);
        let _ = pop(v);
        command(v, "deleteForward:");
        assert!(pop(v).is_empty());
        command(v, "deleteBackward:");
        assert_eq!(pop(v), vec![(1, "A".into())]);
        command(v, "deleteBackward:");
        assert_eq!(pop(v), vec![(1, "".into())]);
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn marked_range_and_substring_use_utf16_offsets_after_the_draft() {
        let v = view();
        insert(v, "a", None);
        let _ = pop(v);
        let mut location = 0i64;
        let mut length = 0i64;
        unsafe { dd_fixture_marked_range(v, &mut location, &mut length) };
        assert_eq!(location, -1);
        assert_eq!(length, 0);

        mark(v, "ni", 2);
        let _ = pop(v);
        unsafe { dd_fixture_marked_range(v, &mut location, &mut length) };
        assert_eq!((location, length), (1, 2));
        unsafe { dd_fixture_selected_range(v, &mut location, &mut length) };
        assert_eq!((location, length), (3, 0));

        let mut out = [0i8; 32];
        let mut actual = (0i64, 0i64);
        unsafe {
            dd_fixture_substring(v, 0, 2, out.as_mut_ptr(), 32, &mut actual.0, &mut actual.1)
        };
        assert_eq!(actual, (0, 2));
        let text = unsafe { CStr::from_ptr(out.as_ptr()) }.to_string_lossy();
        assert_eq!(text, "an");
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn candidate_window_follows_the_caret_when_set() {
        let v = view();
        let (mut wx, mut wy, mut ww, mut wh) = (0., 0., 0., 0.);
        unsafe { dd_fixture_window_frame(v, &mut wx, &mut wy, &mut ww, &mut wh) };
        assert!(
            ww > 0. && wh > 0.,
            "the fixture view must be attached to a window"
        );
        let (mut x, mut y, mut height) = (0., 0., 0.);
        unsafe { dd_fixture_first_rect(v, &mut x, &mut y, &mut height) };
        assert_eq!(
            (x - wx, y - wy, height),
            (16., 4., (wh - 8.).max(1.)),
            "fallback without caret"
        );
        unsafe { dd_fixture_set_caret(v, true, 120., 30., 18.) };
        unsafe { dd_fixture_first_rect(v, &mut x, &mut y, &mut height) };
        assert_eq!((x - wx, y - wy, height), (120., 30., 18.));
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn marked_replacement_is_relative_to_the_marked_span() {
        let v = view();
        insert(v, "😀", None);
        mark(v, "ni", 2);
        let _ = pop(v);
        // "😀" stays committed; (0,2) replaces the marked "ni" with "你".
        let c = CString::new("你").unwrap();
        unsafe { dd_fixture_mark(v, c.as_ptr(), 1, 0, 0, 2) };
        assert_eq!(pop(v), vec![(2, "你".into())]);
        let (mut loc, mut len) = (0i64, 0i64);
        unsafe { dd_fixture_marked_range(v, &mut loc, &mut len) };
        assert_eq!((loc, len), (2, 1));
        unsafe { dd_fixture_selected_range(v, &mut loc, &mut len) };
        assert_eq!((loc, len), (3, 0));
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn marked_replacement_keeps_surrounding_composition() {
        let v = view();
        insert(v, "a", None);
        mark(v, "nihao", 5);
        let _ = pop(v);
        let c = CString::new("X").unwrap();
        unsafe { dd_fixture_mark(v, c.as_ptr(), 1, 0, 1, 1) };
        assert_eq!(pop(v), vec![(2, "nXhao".into())]);
        let (mut loc, mut len) = (0i64, 0i64);
        unsafe { dd_fixture_marked_range(v, &mut loc, &mut len) };
        assert_eq!((loc, len), (1, 5));
        unsafe { dd_fixture_selected_range(v, &mut loc, &mut len) };
        assert_eq!((loc, len), (3, 0));
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn selection_updates_when_marked_text_is_unchanged() {
        let v = view();
        insert(v, "ab", None);
        mark(v, "ni", 2);
        let _ = pop(v);
        mark(v, "ni", 1);
        assert!(pop(v).is_empty(), "unchanged composition must not re-emit");
        let (mut loc, mut len) = (0i64, 0i64);
        unsafe { dd_fixture_selected_range(v, &mut loc, &mut len) };
        assert_eq!((loc, len), (3, 0));
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn first_rect_reports_the_caret_range() {
        let v = view();
        insert(v, "abc", None);
        mark(v, "ni", 2);
        let _ = pop(v);
        let (mut loc, mut len) = (0i64, 0i64);
        unsafe { dd_fixture_first_rect_actual(v, 1, 2, &mut loc, &mut len) };
        assert_eq!((loc, len), (5, 0));
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn leaving_edit_clears_the_draft_and_composition() {
        let v = view();
        mark(v, "ni", 2);
        let _ = pop(v);
        unsafe { dd_fixture_view_set_editing(v, false) };
        assert!(!unsafe { dd_fixture_has_marked(v) });
        assert!(pop(v).is_empty());
        unsafe { dd_fixture_view_release(v) };
    }

    #[test]
    fn re_seeded_draft_survives_hide_and_restore() {
        let v = view();
        insert(v, "abc", None);
        let _ = pop(v);
        // A temporary hide clears the native draft; focus returns with the
        // Rust draft re-seeded, so the next key extends instead of replacing.
        unsafe { dd_fixture_view_set_editing(v, false) };
        let c = CString::new("abc").unwrap();
        unsafe { dd_fixture_set_draft(v, c.as_ptr()) };
        unsafe { dd_fixture_view_set_editing(v, true) };
        mark(v, "d", 1);
        insert(v, "d", None);
        assert_eq!(
            pop(v),
            vec![(2, "d".into()), (1, "abcd".into()), (2, "".into())]
        );
        let mut out = [0i8; 32];
        unsafe { dd_fixture_draft(v, out.as_mut_ptr(), 32) };
        assert_eq!(
            unsafe { CStr::from_ptr(out.as_ptr()) }.to_string_lossy(),
            "abcd"
        );
        unsafe { dd_fixture_view_release(v) };
    }
}
