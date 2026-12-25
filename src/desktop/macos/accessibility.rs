//! AX objects stay on the caller's native worker, including all CF releases.
use super::*;
use crate::desktop::semantic::ax::Element;
use crate::{control::DispatchDisposition, desktop::semantic::ax::unique_button};
use core_graphics::display::{CFArrayGetCount, CFArrayGetValueAtIndex};

unsafe extern "C" {
    fn AXUIElementCopyAttributeValues(
        element: CFRef,
        attribute: CFRef,
        index: isize,
        max_values: isize,
        values: *mut CFRef,
    ) -> i32;
    fn AXUIElementCreateApplication(pid: i32) -> CFRef;
    fn AXUIElementPerformAction(element: CFRef, action: CFRef) -> i32;
    fn AXUIElementCopyActionNames(element: CFRef, names: *mut CFRef) -> i32;
    fn CFArrayContainsValue(array: CFRef, range: CFRange, value: CFRef) -> u8;
    fn CFArrayGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(value: CFRef) -> u8;
    fn CFRetain(value: CFRef) -> CFRef;
}

#[repr(C)]
struct CFRange {
    location: isize,
    length: isize,
}

fn press_action() -> Result<OwnedCF, ProtectedEntryReason> {
    let name = unsafe { CFStringCreateWithCString(std::ptr::null(), c"AXPress".as_ptr(), UTF8) };
    (!name.is_null()).then(|| OwnedCF(name)).ok_or(QueryFailed)
}

pub(in crate::desktop) fn trusted() -> bool {
    unsafe { AXIsProcessTrusted() != 0 }
}

pub(in crate::desktop) fn check_trust() -> Result<(), ProtectedEntryReason> {
    protected::check_trust(unsafe { IsSecureEventInputEnabled() != 0 }, trusted())
}

fn identity(
    focus: &Foreground<OwnedCF>,
    bundle: bool,
) -> Result<WindowIdentity, ProtectedEntryReason> {
    let app = if bundle {
        screen::bundle_id(focus.pid).ok_or(QueryFailed)?
    } else {
        focus.application.clone()
    };
    Ok(WindowIdentity {
        id: focus.window_id.to_string(),
        app: Some(app),
        process_id: Some(focus.pid as u32),
        lifetime: None,
    })
}

pub(in crate::desktop) fn entry(
    bundle: bool,
) -> Result<(TextEntryEvidence, WindowIdentity), ProtectedEntryReason> {
    check_trust()?;
    let _pool = objc::Pool::new();
    let system = OwnedCF::system()?;
    let (app, before) = system.foreground()?;
    let system_focus = system.focused_control(&before);
    let app_focus = app.focused_control(&before);
    let (_, after) = system.foreground()?;
    check_trust()?;
    let window = identity(&before, bundle)?;
    let mut evidence = protected::merge_focus(before, system_focus, app_focus, after);
    if let TextEntryEvidence::UnknownFocus { application, .. } = &mut evidence {
        application.clone_from(window.app.as_ref().ok_or(QueryFailed)?);
    }
    Ok((evidence, window))
}

pub(in crate::desktop) fn root(
    screens: &[Screen],
    bundle: bool,
) -> Result<(WindowIdentity, impl Element), ProtectedEntryReason> {
    check_trust()?;
    let _pool = objc::Pool::new();
    let (_, focus) = OwnedCF::system()?.foreground()?;
    let window = identity(&focus, bundle)?;
    Ok((
        window,
        Node {
            element: focus.window,
            pid: focus.pid,
            screens,
        },
    ))
}

/// Only the target's main window is searched and nothing is raised or focused.
/// The application, trust and `can_continue` are rechecked next to the press.
pub(in crate::desktop) fn press(
    app: &WindowIdentity,
    label: &str,
    excluded: &[String],
    can_continue: impl Fn() -> bool,
) -> Result<DispatchDisposition, DesktopError> {
    let denied = |_| DesktopError::Unavailable("Accessibility unavailable".into());
    check_trust().map_err(denied)?;
    let _pool = objc::Pool::new();
    let pid = app
        .process_id
        .and_then(|pid| i32::try_from(pid).ok())
        .ok_or_else(|| DesktopError::Unavailable("Application identity unavailable".into()))?;
    let element = unsafe { AXUIElementCreateApplication(pid) };
    if element.is_null() {
        return Err(denied(QueryFailed));
    }
    let window = OwnedCF(element)
        .element()
        .and_then(|app| app.required_element(c"AXMainWindow"))
        .map_err(|_| DesktopError::InvalidInput("The application has no main window".into()))?;
    let root = Node {
        element: window,
        pid,
        screens: &[],
    };
    let button = unique_button(root, label, &can_continue)?;
    let action = press_action().map_err(denied)?;
    check_trust().map_err(denied)?;
    if screen::app_identity(pid, excluded).as_ref() != Some(app) {
        return Err(DesktopError::InvalidInput("The application changed".into()));
    }
    if !can_continue() {
        return Err(DesktopError::Cancelled);
    }
    // A press that opens a modal can outlast the messaging timeout.
    const CANNOT_COMPLETE: i32 = -25204;
    match unsafe { AXUIElementPerformAction(button.element.0, action.0) } {
        0 => Ok(DispatchDisposition::Dispatched),
        CANNOT_COMPLETE => Ok(DispatchDisposition::Uncertain),
        code => Err(DesktopError::Backend(format!("AXPress failed ({code})"))),
    }
}

struct Node<'a> {
    element: OwnedCF,
    pid: i32,
    screens: &'a [Screen],
}

impl Element for Node<'_> {
    fn string(&self, name: &CStr) -> Result<Option<String>, ProtectedEntryReason> {
        self.element.string(name)
    }

    // Chrome page content returns success for an AXPress it never offered and
    // ignored, so an unlisted action must not count as a press.
    fn pressable(&self) -> bool {
        let enabled = matches!(self.element.attribute(c"AXEnabled"), Ok(Some(value)) if unsafe {
            CFGetTypeID(value.0) == CFBooleanGetTypeID() && CFBooleanGetValue(value.0) != 0
        });
        let Ok(press) = press_action() else {
            return false;
        };
        let mut names = std::ptr::null();
        unsafe {
            if !enabled
                || AXUIElementCopyActionNames(self.element.0, &mut names) != 0
                || names.is_null()
            {
                return false;
            }
            let names = OwnedCF(names);
            let all = CFRange {
                location: 0,
                length: CFArrayGetCount(names.0.cast()),
            };
            CFArrayContainsValue(names.0, all, press.0) != 0
        }
    }

    fn bounds(&self, can_continue: impl FnOnce() -> bool) -> Option<Rect> {
        screen::pixel_bounds(self.screens, self.element.frame(can_continue).ok()?)
    }

    fn children(
        &self,
        limit: usize,
        mut can_continue: impl FnMut() -> bool,
    ) -> Result<Vec<Self>, ProtectedEntryReason> {
        unsafe {
            let key = CFStringCreateWithCString(std::ptr::null(), c"AXChildren".as_ptr(), UTF8);
            if key.is_null() {
                return Err(QueryFailed);
            }
            let key = OwnedCF(key);
            let mut array = std::ptr::null();
            let status = AXUIElementCopyAttributeValues(
                self.element.0,
                key.0,
                0,
                limit.try_into().map_err(|_| QueryFailed)?,
                &mut array,
            );
            let array =
                match protected::ax_attribute(status, (!array.is_null()).then(|| OwnedCF(array))) {
                    Ok(Some(array)) if CFGetTypeID(array.0) == CFArrayGetTypeID() => array,
                    Ok(None) | Err(ProtectedEntryReason::Unsupported) => return Ok(Vec::new()),
                    _ => return Err(QueryFailed),
                };
            let count = CFArrayGetCount(array.0.cast());
            if count < 0 || count as usize > limit {
                return Err(QueryFailed);
            }
            let mut children = Vec::new();
            for i in 0..count {
                if !can_continue() {
                    break;
                }
                let value = CFArrayGetValueAtIndex(array.0.cast(), i);
                if value.is_null() {
                    return Err(QueryFailed);
                }
                // Array items are borrowed. Each queued child owns one retain.
                let element = OwnedCF(CFRetain(value)).element()?;
                if element.pid()? != self.pid {
                    return Err(QueryFailed);
                }
                children.push(Self { element, ..*self });
            }
            Ok(children)
        }
    }
}
