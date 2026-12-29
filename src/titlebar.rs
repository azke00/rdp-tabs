//! 把標題列的位置讓給程式自己畫。
//!
//! 視窗仍是一般的系統視窗，只是把上方的標題列併入內容區。縮放邊框、拖曳、雙擊放大、靠邊分割
//! 與系統選單都由 Windows 處理，程式只需告知哪一塊空白處可以拖曳。

use std::{cell::Cell, ptr::null_mut};

use eframe::egui::{Pos2, Rect};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{
        HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
        Shell::{DefSubclassProc, SetWindowSubclass},
        WindowsAndMessaging::{
            GWL_STYLE, GetClientRect, GetWindowLongW, GetWindowRect, HTCAPTION, HTCLIENT, HTTOP, IsZoomed,
            NCCALCSIZE_PARAMS, SM_CXPADDEDBORDER, SM_CYCAPTION, SM_CYSIZEFRAME, SWP_FRAMECHANGED, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, WM_DPICHANGED, WM_NCCALCSIZE, WM_NCHITTEST,
            WS_CAPTION,
        },
    },
};

thread_local! {
    static DRAG: Cell<[Rect; 2]> = const { Cell::new([Rect::NOTHING; 2]) };
}

/// 設定可拖曳視窗的範圍（內容區內的實體像素）。
pub fn set_drag_areas(areas: [Rect; 2]) {
    DRAG.set(areas);
}

/// 開始接管標題列。必須在建立視窗的執行緒呼叫。
pub fn install(hwnd: isize) {
    let hwnd = hwnd as HWND;
    // SAFETY: hwnd 是本執行緒建立的有效視窗；攔截函式在視窗銷毀時由系統移除。
    unsafe {
        SetWindowSubclass(hwnd, Some(subclass), 1, 0);
        // 讓系統立即重新計算內容區
        let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        SetWindowPos(hwnd, null_mut(), 0, 0, 0, 0, flags);
    }
}

unsafe extern "system" fn subclass(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, _id: usize, _data: usize) -> LRESULT {
    // SAFETY: 參數原封不動來自系統。
    let next = || unsafe { DefSubclassProc(hwnd, msg, w, l) };
    match msg {
        WM_NCCALCSIZE if w != 0 && has_caption(hwnd) => {
            let params = l as *mut NCCALCSIZE_PARAMS;
            // SAFETY: wParam 不為 0 時，lParam 指向系統提供的 NCCALCSIZE_PARAMS。
            let top = unsafe { (*params).rgrc[0].top };
            let result = next();
            // 左、右、下維持系統的邊框，只收回上方；最大化時視窗會超出螢幕一個邊框的寬度
            let top = if zoomed(hwnd) { top + border(hwnd) } else { top };
            // SAFETY: 同上。
            unsafe { (*params).rgrc[0].top = top };
            result
        }
        WM_NCHITTEST => {
            let result = next();
            if result != HTCLIENT as LRESULT || !has_caption(hwnd) {
                return result;
            }
            let mut p = POINT { x: i32::from(l as i16), y: i32::from((l >> 16) as i16) };
            // SAFETY: hwnd 有效，p 是區域變數。
            unsafe { ScreenToClient(hwnd, &mut p) };
            if !zoomed(hwnd) && p.y < border(hwnd) / 2 {
                HTTOP as LRESULT
            } else if DRAG.get().iter().any(|r| r.contains(Pos2::new(p.x as f32, p.y as f32))) {
                HTCAPTION as LRESULT
            } else {
                result
            }
        }
        // 移到縮放比例不同的螢幕時，winit 以一般視窗的方式換算大小，會多出一個標題列的高度
        WM_DPICHANGED if has_caption(hwnd) && !zoomed(hwnd) => {
            let width = client_width(hwnd);
            let result = next();
            if client_width(hwnd) != width {
                let mut r = RECT::default();
                let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
                // SAFETY: hwnd 有效，r 是區域變數。
                unsafe {
                    GetWindowRect(hwnd, &mut r);
                    let height = r.bottom - r.top - metric(hwnd, SM_CYCAPTION) - border(hwnd);
                    SetWindowPos(hwnd, null_mut(), 0, 0, r.right - r.left, height, flags);
                }
            }
            result
        }
        _ => next(),
    }
}

/// 全螢幕時 winit 會移除標題列樣式，此時不需要處理。
fn has_caption(hwnd: HWND) -> bool {
    // SAFETY: 純查詢，無前置條件。
    unsafe { GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION }
}

fn zoomed(hwnd: HWND) -> bool {
    // SAFETY: 純查詢，無前置條件。
    unsafe { IsZoomed(hwnd) != 0 }
}

fn metric(hwnd: HWND, index: i32) -> i32 {
    // SAFETY: 純查詢，無前置條件。
    unsafe { GetSystemMetricsForDpi(index, GetDpiForWindow(hwnd)) }
}

/// 縮放邊框的寬度
fn border(hwnd: HWND) -> i32 {
    metric(hwnd, SM_CYSIZEFRAME) + metric(hwnd, SM_CXPADDEDBORDER)
}

fn client_width(hwnd: HWND) -> i32 {
    let mut r = RECT::default();
    // SAFETY: r 是區域變數。
    unsafe { GetClientRect(hwnd, &mut r) };
    r.right
}
