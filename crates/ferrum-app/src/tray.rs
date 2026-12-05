//! Значок в области уведомлений (только Windows): «Показать лаунчер» / «Выход», клик левой кнопкой — показать.
//! Показ, скрытие и закрытие окна делаются прямо через WinAPI: так они работают и тогда, когда окно скрыто
//! и цикл egui не получает перерисовок.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, SetForegroundWindow, ShowWindow, SW_HIDE, SW_RESTORE, SW_SHOW, WM_CLOSE};

pub struct Tray {
    _icon: TrayIcon,
}

pub fn hide(hwnd: isize) {
    unsafe {
        ShowWindow(hwnd as _, SW_HIDE);
    }
}

pub fn show(hwnd: isize) {
    unsafe {
        ShowWindow(hwnd as _, SW_SHOW);
        ShowWindow(hwnd as _, SW_RESTORE);
        SetForegroundWindow(hwnd as _);
    }
}

/// Штатное закрытие окна (как крестик): приложение завершится обычным путём.
pub fn close(hwnd: isize) {
    unsafe {
        PostMessageW(hwnd as _, WM_CLOSE, 0, 0);
    }
}

/// Создаёт значок. `hidden` сбрасывается, когда окно показано из трея.
pub fn create(hwnd: isize, hidden: Arc<AtomicBool>, show_label: &str, quit_label: &str) -> Option<Tray> {
    let menu = Menu::new();
    let show_item = MenuItem::with_id("show", show_label, true, None);
    let quit_item = MenuItem::with_id("quit", quit_label, true, None);
    menu.append_items(&[&show_item, &quit_item]).ok()?;
    let ([w, h], rgba) = ferrum_core::instance::decode_thumbnail(include_bytes!("../assets/icon.png"), 64)?;
    let icon = Icon::from_rgba(rgba, w as u32, h as u32).ok()?;
    let hid = hidden.clone();
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| match e.id.0.as_str() {
        "show" => {
            hid.store(false, Ordering::Relaxed);
            show(hwnd);
        }
        "quit" => close(hwnd),
        _ => {}
    }));
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
            hidden.store(false, Ordering::Relaxed);
            show(hwnd);
        }
    }));
    let tray = TrayIconBuilder::new().with_menu(Box::new(menu)).with_menu_on_left_click(false).with_tooltip("Ferrum Launcher").with_icon(icon).build().ok()?;
    Some(Tray { _icon: tray })
}
