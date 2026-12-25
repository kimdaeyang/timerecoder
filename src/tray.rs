use eframe::egui::{Context, ViewportCommand};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem},
};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{
        PostMessageW, SW_RESTORE, SetForegroundWindow, ShowWindow, WM_CLOSE,
    },
};

pub struct Tray {
    _icon: TrayIcon,
    window: TrayWindow,
}

#[derive(Default)]
struct TrayWindow {
    quitting: Arc<AtomicBool>,
    restore: Arc<AtomicBool>,
    hidden: bool,
}

impl Tray {
    pub fn new(context: &eframe::CreationContext<'_>) -> anyhow::Result<Self> {
        let RawWindowHandle::Win32(handle) = context.window_handle()?.as_raw() else {
            anyhow::bail!("Windows 창을 찾지 못했습니다.");
        };
        let hwnd = handle.hwnd.get();
        let menu = Menu::new();
        let show = MenuItem::new("녹음 톡 열기", true, None);
        let quit = MenuItem::new("종료", true, None);
        menu.append_items(&[&show, &quit])?;
        let icon = TrayIconBuilder::new()
            .with_icon(Icon::from_rgba(crate::APP_ICON_RGBA.to_vec(), 128, 128)?)
            .with_tooltip("녹음 톡 · 클릭하면 열기, 우클릭하면 종료 메뉴")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()?;

        let window = TrayWindow::default();
        let restore = window.restore.clone();
        let quitting = window.quitting.clone();
        let ctx = context.egui_ctx.clone();
        // Windows may stop delivering redraws to an invisible window. Restore
        // it on the tray message thread before waiting for an egui frame.
        let show_window = move || {
            restore.store(true, Ordering::Release);
            restore_window(hwnd as HWND);
            ctx.request_repaint();
        };
        let click = show_window.clone();
        TrayIconEvent::set_event_handler(Some(move |event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                click();
            }
        }));
        let show_id = show.id().clone();
        let quit_id = quit.id().clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if event.id == show_id {
                show_window();
            } else if event.id == quit_id {
                quitting.store(true, Ordering::Release);
                // Wake the native loop and use the normal closing path so State::drop finalizes files.
                close_window(hwnd as HWND);
            }
        }));
        Ok(Self {
            _icon: icon,
            window,
        })
    }

    pub fn update(&mut self, ctx: &Context) -> bool {
        self.window.update(ctx)
    }
}

fn close_window(hwnd: HWND) {
    unsafe {
        ShowWindow(hwnd, SW_RESTORE);
        if PostMessageW(hwnd, WM_CLOSE, 0, 0) == 0 {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }
}

fn restore_window(hwnd: HWND) {
    // The tray callbacks run on the same Windows message loop as the main window.
    unsafe {
        ShowWindow(hwnd, SW_RESTORE);
        SetForegroundWindow(hwnd);
    }
}

impl TrayWindow {
    fn update(&mut self, ctx: &Context) -> bool {
        if self.quitting.load(Ordering::Acquire) {
            return true;
        }
        if self.restore.swap(false, Ordering::AcqRel) {
            self.hidden = false;
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            self.hidden = true;
        }
        self.hidden
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{RawInput, ViewportEvent, ViewportId};

    #[test]
    fn close_hides_until_restore_and_explicit_quit_allows_close() {
        let ctx = Context::default();
        let mut window = TrayWindow::default();
        let restore = window.restore.clone();
        let quitting = window.quitting.clone();
        let mut frame = |close: bool| {
            let mut input = RawInput::default();
            if close {
                input
                    .viewports
                    .get_mut(&ViewportId::ROOT)
                    .unwrap()
                    .events
                    .push(ViewportEvent::Close);
            }
            let output = ctx.run(input, |ctx| {
                window.update(ctx);
            });
            output.viewport_output[&ViewportId::ROOT].commands.clone()
        };
        let hide = frame(true);
        assert!(hide.contains(&ViewportCommand::CancelClose));
        assert!(hide.contains(&ViewportCommand::Visible(false)));
        restore.store(true, Ordering::Release);
        assert!(frame(false).contains(&ViewportCommand::Visible(true)));
        quitting.store(true, Ordering::Release);

        assert!(!frame(true).contains(&ViewportCommand::CancelClose));
    }
    #[test]
    fn native_actions_reach_a_hidden_window_without_an_egui_frame() {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        // Use a disposable, off-screen Windows control, never the running recorder.
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                windows_sys::w!("STATIC"),
                null(),
                WS_POPUP,
                -32000,
                -32000,
                1,
                1,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!hwnd.is_null());
            assert_eq!(IsWindowVisible(hwnd), 0);
            restore_window(hwnd);
            assert_ne!(IsWindowVisible(hwnd), 0);
            ShowWindow(hwnd, SW_HIDE);
            close_window(hwnd);
            let mut msg = std::mem::zeroed();
            assert_ne!(
                PeekMessageW(&mut msg, hwnd, WM_CLOSE, WM_CLOSE, PM_REMOVE),
                0
            );
            DispatchMessageW(&msg);
            assert_eq!(IsWindow(hwnd), 0);
        }
    }
}
