//! Text decisions shared by the Win32 admission probe and the per-unit driver.
//! Neither the editor pin nor a normalized copy of the payload goes on the wire.
use crate::{control::RefusalCode, desktop::WindowIdentity};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextUnit {
    Scalar(char),
    LineBreak,
}

pub(crate) fn units(text: &str) -> impl Iterator<Item = TextUnit> + '_ {
    let mut chars = text.chars().peekable();
    std::iter::from_fn(move || {
        Some(match chars.next()? {
            '\r' => {
                chars.next_if_eq(&'\n');
                TextUnit::LineBreak
            }
            '\n' => TextUnit::LineBreak,
            ch => TextUnit::Scalar(ch),
        })
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextTarget {
    Protected,
    ReadOnly,
    NativeMultiline,
    SingleLine,
    WebMultiline,
    Terminal,
    Unknown,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Element {
    pub runtime_id: Vec<i32>,
    pub read_only: bool,
    pub editable: bool,
    pub multiline: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Host {
    Native,
    Browser,
    Terminal,
}

impl Host {
    pub fn identify(class: &str, app: Option<&str>) -> Self {
        let class = class.to_ascii_lowercase();
        let app = app.unwrap_or_default().to_ascii_lowercase();
        if matches!(
            class.as_str(),
            "consolewindowclass" | "cascadia_hosting_window_class"
        ) || matches!(
            app.as_str(),
            "windowsterminal.exe" | "openconsole.exe" | "conhost.exe"
        ) {
            Self::Terminal
        } else if class.starts_with("chrome_widgetwin_")
            || matches!(
                class.as_str(),
                "chrome_renderwidgethosthwnd" | "mozillawindowclass"
            )
        {
            Self::Browser
        } else {
            Self::Native
        }
    }
}

pub(crate) fn edit_target(style: i32) -> TextTarget {
    const ES_PASSWORD: i32 = 0x20;
    const ES_MULTILINE: i32 = 0x04;
    if style & ES_PASSWORD != 0 {
        TextTarget::Protected
    } else if super::edit_style_editable(style, 0) != Some(true) {
        TextTarget::ReadOnly
    } else if style & ES_MULTILINE != 0 {
        TextTarget::NativeMultiline
    } else {
        TextTarget::SingleLine
    }
}

pub(crate) struct Editor {
    pub window: WindowIdentity,
    pub child: Option<usize>,
    pub runtime_id: Option<Vec<i32>>,
    pub target: TextTarget,
}

impl Editor {
    pub fn admit(
        window: WindowIdentity,
        child: Option<usize>,
        native: TextTarget,
        host: Host,
        element: Option<Element>,
        multiline: bool,
    ) -> Result<Self, RefusalCode> {
        use RefusalCode::{InputUnavailable, PreflightUnavailable, ProtectedEntry};
        use TextTarget::*;
        if native == Protected {
            return Err(ProtectedEntry);
        }
        if native == ReadOnly || element.as_ref().is_some_and(|e| e.read_only) {
            return Err(InputUnavailable);
        }
        if window.process_id.is_none() || window.lifetime.is_none() || window.id.is_empty() {
            return Err(PreflightUnavailable);
        }
        let target = match (native, host, &element) {
            (NativeMultiline | SingleLine, _, _) => native,
            (_, Host::Terminal, _) => Terminal,
            (_, Host::Browser, Some(e)) if e.editable && e.multiline == Some(true) => WebMultiline,
            (_, _, Some(e)) if e.multiline == Some(false) => SingleLine,
            _ => Unknown,
        };
        if multiline && !matches!(target, NativeMultiline | WebMultiline | Terminal) {
            return Err(InputUnavailable);
        }
        // A shared browser renderer HWND cannot distinguish two DOM editors.
        let runtime_id = if child.is_none() || (host == Host::Browser && native == Unknown) {
            Some(
                element
                    .filter(|e| !e.runtime_id.is_empty())
                    .ok_or(PreflightUnavailable)?
                    .runtime_id,
            )
        } else {
            None
        };
        Ok(Self {
            window,
            child,
            runtime_id,
            target,
        })
    }

    pub fn check(
        &self,
        window: &WindowIdentity,
        child: Option<usize>,
        element: Option<&Element>,
    ) -> Result<(), RefusalCode> {
        if self.window != *window || self.child != child {
            return Err(RefusalCode::StaleTarget);
        }
        if let Some(id) = &self.runtime_id {
            let live = element.ok_or(RefusalCode::PreflightUnavailable)?;
            if live.runtime_id != *id {
                return Err(RefusalCode::StaleTarget);
            }
            if live.read_only {
                return Err(RefusalCode::InputUnavailable);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TextTarget::*;

    fn window() -> WindowIdentity {
        WindowIdentity {
            id: "0x44".into(),
            app: Some("editor.exe".into()),
            process_id: Some(9),
            lifetime: Some("81".into()),
        }
    }

    fn element(id: i32) -> Element {
        Element {
            runtime_id: vec![42, id],
            read_only: false,
            editable: true,
            multiline: Some(true),
        }
    }

    #[test]
    fn logical_units_preserve_consecutive_trailing_breaks_and_one_astral_scalar() {
        use TextUnit::{LineBreak, Scalar};
        assert_eq!(
            units("A\r\nB\nC\rD😀\r\r\n\n").collect::<Vec<_>>(),
            [
                Scalar('A'),
                LineBreak,
                Scalar('B'),
                LineBreak,
                Scalar('C'),
                LineBreak,
                Scalar('D'),
                Scalar('😀'),
                LineBreak,
                LineBreak,
                LineBreak
            ]
        );
    }

    #[test]
    fn multiline_is_admitted_only_for_verified_targets() {
        use Host::{Browser, Native};
        use RefusalCode::{InputUnavailable, ProtectedEntry};
        let admit = |native, host, element, multiline| {
            Editor::admit(window(), Some(55), native, host, element, multiline)
                .map(|editor| editor.target)
        };
        for (style, expected) in [
            (0x24, Err(ProtectedEntry)),
            (0x804, Err(InputUnavailable)),
            (0, Err(InputUnavailable)),
            (4, Ok(NativeMultiline)),
        ] {
            assert_eq!(admit(edit_target(style), Native, None, true), expected);
        }
        assert_eq!(admit(Unknown, Native, None, false), Ok(Unknown));
        assert_eq!(admit(Unknown, Native, None, true), Err(InputUnavailable));
        assert_eq!(
            admit(SingleLine, Browser, Some(element(3)), true),
            Err(InputUnavailable)
        );
        for class in [
            "Chrome_WidgetWin_1",
            "Chrome_WidgetWin_0",
            "MozillaWindowClass",
        ] {
            assert_eq!(
                admit(Unknown, Host::identify(class, None), Some(element(3)), true),
                Ok(WebMultiline)
            );
        }
        for element in [
            Element {
                editable: false,
                ..element(3)
            },
            Element {
                read_only: true,
                ..element(3)
            },
            Element {
                multiline: None,
                ..element(3)
            },
            Element {
                multiline: Some(false),
                ..element(3)
            },
        ] {
            assert_eq!(
                admit(Unknown, Browser, Some(element), true),
                Err(InputUnavailable)
            );
        }
        for (class, app) in [
            ("ConsoleWindowClass", None),
            ("CASCADIA_HOSTING_WINDOW_CLASS", None),
            ("host", Some("WindowsTerminal.exe")),
            ("host", Some("OpenConsole.exe")),
            ("host", Some("conhost.exe")),
        ] {
            assert_eq!(
                admit(Unknown, Host::identify(class, app), None, true),
                Ok(Terminal)
            );
        }
        assert_eq!(
            admit(
                Unknown,
                Host::identify("host", Some("NotWindowsTerminal.exe")),
                None,
                true
            ),
            Err(InputUnavailable)
        );
    }

    #[test]
    fn native_and_shared_renderer_pins_reject_missing_or_changed_editors() {
        use RefusalCode::{PreflightUnavailable, StaleTarget};
        let native =
            Editor::admit(window(), Some(2), NativeMultiline, Host::Native, None, true).unwrap();
        assert_eq!(native.check(&window(), Some(2), None), Ok(()));
        assert_eq!(native.check(&window(), Some(3), None), Err(StaleTarget));
        assert_eq!(native.check(&window(), None, None), Err(StaleTarget));
        assert_eq!(
            Editor::admit(window(), None, Unknown, Host::Native, None, false).err(),
            Some(PreflightUnavailable)
        );
        assert_eq!(
            Editor::admit(window(), Some(2), Unknown, Host::Browser, None, false).err(),
            Some(PreflightUnavailable)
        );
        let web = Editor::admit(
            window(),
            Some(2),
            Unknown,
            Host::Browser,
            Some(element(1)),
            true,
        )
        .unwrap();
        assert_eq!(web.check(&window(), Some(2), Some(&element(1))), Ok(()));
        assert_eq!(
            web.check(&window(), Some(2), None),
            Err(PreflightUnavailable)
        );
        assert_eq!(
            web.check(&window(), Some(2), Some(&element(2))),
            Err(StaleTarget)
        );
        let mut reused = window();
        reused.lifetime = Some("82".into());
        assert_eq!(
            web.check(&reused, Some(2), Some(&element(1))),
            Err(StaleTarget)
        );
    }
}
