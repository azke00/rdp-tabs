//! 直接從 Windows 訊息取得鍵盤掃描碼。
//!
//! egui 的按鍵事件不含左右 Ctrl、數字鍵盤、CapsLock 等資訊，因此遠端畫面取得焦點時，
//! 在訊息分派之前攔截並改送遠端；其餘時間完全不干預。

use std::cell::{Cell, RefCell};

use eframe::egui;
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{
        GetKeyState, GetKeyboardLayoutNameW, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW, VK_CANCEL, VK_CAPITAL,
        VK_NUMLOCK, VK_PACKET, VK_PAUSE, VK_RSHIFT, VK_SCROLL, VK_SHIFT, VK_SNAPSHOT,
    },
    WindowsAndMessaging::{MSG, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Scan { code: u8, extended: bool, down: bool },
    /// 完整的按下與放開
    Pause,
    PrintScreen,
}

thread_local! {
    static CAPTURE: Cell<bool> = const { Cell::new(false) };
    static QUEUE: RefCell<Vec<Key>> = const { RefCell::new(Vec::new()) };
    static CONTEXT: RefCell<Option<egui::Context>> = const { RefCell::new(None) };
}

pub fn set_context(ctx: egui::Context) {
    CONTEXT.set(Some(ctx));
}

pub fn set_capture(on: bool) {
    CAPTURE.set(on);
}

pub fn drain() -> Vec<Key> {
    QUEUE.take()
}

/// 供 winit 的訊息攔截點使用；回傳 true 表示訊息已處理。
pub fn hook(msg: *const std::ffi::c_void) -> bool {
    if !CAPTURE.get() {
        return false;
    }
    // SAFETY: winit 保證傳入有效的 MSG 指標。
    let msg = unsafe { &*msg.cast::<MSG>() };
    let down = match msg.message {
        WM_KEYDOWN | WM_SYSKEYDOWN => true,
        WM_KEYUP | WM_SYSKEYUP => false,
        _ => return false,
    };
    // VK_PACKET 是以 Unicode 注入的文字，交給 winit 轉成文字事件
    if msg.wParam as u16 == VK_PACKET {
        return false;
    }
    if let Some(key) = translate(msg.wParam as u16, msg.lParam as u32, down) {
        QUEUE.with_borrow_mut(|q| q.push(key));
        CONTEXT.with_borrow(|c| {
            if let Some(c) = c {
                c.request_repaint();
            }
        });
    }
    true
}

fn translate(vk: u16, lparam: u32, down: bool) -> Option<Key> {
    let mut code = (lparam >> 16) as u8;
    let mut extended = lparam & (1 << 24) != 0;
    match vk {
        VK_PAUSE => return down.then_some(Key::Pause),
        // Windows 只在放開時送出 PrintScreen
        VK_SNAPSHOT => return (!down).then_some(Key::PrintScreen),
        // Windows 對這兩個鍵回報的延伸旗標與 RDP 規格相反
        VK_NUMLOCK | VK_SHIFT | VK_RSHIFT => extended = false,
        _ if code == 0 => {
            // 部分輔助工具注入的按鍵沒有掃描碼
            // SAFETY: 純查詢，無前置條件。
            let sc = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) };
            code = sc as u8;
            extended = sc & 0xFF00 == 0xE000;
        }
        _ => {}
    }
    (code != 0).then_some(Key::Scan { code, extended, down })
}

/// Ctrl+Pause 的掃描碼（VK_CANCEL），用來切換全螢幕。
pub fn is_break(code: u8, extended: bool) -> bool {
    debug_assert_eq!(VK_CANCEL, 3);
    code == 0x46 && extended
}

/// (ScrollLock, NumLock, CapsLock)
pub fn lock_state() -> (bool, bool, bool) {
    // SAFETY: 純查詢，無前置條件。
    let on = |vk: u16| unsafe { GetKeyState(i32::from(vk)) } & 1 != 0;
    (on(VK_SCROLL), on(VK_NUMLOCK), on(VK_CAPITAL))
}

/// 目前鍵盤配置，例如繁體中文注音為 0x0404。
pub fn layout() -> u32 {
    let mut name = [0u16; 9];
    // SAFETY: 緩衝區長度為 KL_NAMELENGTH。
    let ok = unsafe { GetKeyboardLayoutNameW(name.as_mut_ptr()) } != 0;
    let text = String::from_utf16_lossy(&name[..8]);
    if ok { u32::from_str_radix(&text, 16).unwrap_or(0) } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lp(code: u32, ext: bool) -> u32 {
        1 | code << 16 | u32::from(ext) << 24
    }

    #[test]
    fn translates_special_keys() {
        let scan = |code, extended, down| Some(Key::Scan { code, extended, down });
        assert_eq!(translate(0x41, lp(0x1E, false), true), scan(0x1E, false, true));
        assert_eq!(translate(0x11, lp(0x1D, true), false), scan(0x1D, true, false)); // 右 Ctrl
        assert_eq!(translate(VK_NUMLOCK, lp(0x45, true), true), scan(0x45, false, true));
        assert_eq!(translate(VK_PAUSE, lp(0x45, false), true), Some(Key::Pause));
        assert_eq!(translate(VK_PAUSE, lp(0x45, false), false), None);
        assert_eq!(translate(VK_SNAPSHOT, lp(0x37, true), false), Some(Key::PrintScreen));
    }
}
