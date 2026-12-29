//! 自繪標題列的測試：以真正的 winit 視窗（不顯示）檢查內容區、點擊位置與螢幕縮放比例改變。

use std::{thread, time::Duration};

use eframe::egui::{Rect, pos2};
use rdp_tabs::titlebar;
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::ClientToScreen,
    UI::{
        HiDpi::GetDpiForWindow,
        WindowsAndMessaging::{
            GetClientRect, GetWindowRect, HTCAPTION, HTCLIENT, HTLEFT, HTTOP, SendMessageW, WM_DPICHANGED,
            WM_NCHITTEST,
        },
    },
};
use winit::{
    application::ApplicationHandler,
    dpi::PhysicalSize,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, EventLoop},
    platform::{pump_events::EventLoopExtPumpEvents as _, windows::EventLoopBuilderExtWindows as _},
    raw_window_handle::{HasWindowHandle as _, RawWindowHandle},
    window::{Window, WindowId},
};

#[derive(Default)]
struct Probe(Option<Window>);

impl ApplicationHandler for Probe {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        let attributes = Window::default_attributes().with_visible(false).with_inner_size(PhysicalSize::new(900, 600));
        self.0 = Some(el.create_window(attributes).unwrap());
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
}

/// (視窗在螢幕上的範圍, 內容區左上角在螢幕上的位置, 內容區大小)
fn layout(hwnd: HWND) -> (RECT, POINT, (i32, i32)) {
    let (mut window, mut client, mut origin) = (RECT::default(), RECT::default(), POINT::default());
    // SAFETY: hwnd 有效，其餘是區域變數。
    unsafe {
        GetWindowRect(hwnd, &mut window);
        GetClientRect(hwnd, &mut client);
        ClientToScreen(hwnd, &mut origin);
    }
    (window, origin, (client.right, client.bottom))
}

#[test]
fn client_area_reaches_the_top_and_survives_scaling() {
    let mut el = EventLoop::builder().with_any_thread(true).build().unwrap();
    let mut probe = Probe::default();
    let mut pump = |probe: &mut Probe| {
        for _ in 0..3 {
            el.pump_app_events(Some(Duration::ZERO), probe);
        }
    };
    pump(&mut probe);
    let RawWindowHandle::Win32(handle) = probe.0.as_ref().unwrap().window_handle().unwrap().as_raw() else { unreachable!() };
    let hwnd = handle.hwnd.get() as HWND;

    let (before, _, size) = layout(hwnd);
    assert_eq!(size, (900, 600));
    titlebar::install(handle.hwnd.get());
    pump(&mut probe);
    let (window, origin, (width, height)) = layout(hwnd);
    assert_eq!((window.right, window.bottom), (before.right, before.bottom), "視窗大小不變");
    assert_eq!(origin.y, window.top, "內容區從視窗最上緣開始");
    assert_eq!(width, 900, "左右邊框不變");
    assert!(height > 600);

    let area = |left, right| Rect::from_min_max(pos2(left, 0.0), pos2(right, 34.0));
    titlebar::set_drag_areas([area(150.0, 230.0), area(300.0, 500.0)]);
    let hit = |x: i32, y: i32| {
        let (x, y) = (origin.x + x, origin.y + y);
        // SAFETY: hwnd 有效；此訊息不含指標。
        unsafe { SendMessageW(hwnd, WM_NCHITTEST, 0, ((y as u16 as u32) << 16 | x as u16 as u32) as isize) as u32 }
    };
    assert_eq!(hit(400, 20), HTCAPTION, "空白處可拖曳");
    assert_eq!(hit(200, 20), HTCAPTION, "兩側的空白處都可拖曳");
    assert_eq!(hit(260, 20), HTCLIENT, "空白處之間的分頁照常點擊");
    assert_eq!(hit(100, 20), HTCLIENT, "按鈕所在處照常點擊");
    assert_eq!(hit(400, 300), HTCLIENT);
    assert_eq!(hit(400, 1), HTTOP, "最上緣可調整高度");
    assert_eq!(hit(-3, 300), HTLEFT, "邊框仍在內容區之外");

    // 模擬移到 150% 的螢幕再移回來；大小必須等比例改變並回到原狀
    // SAFETY: 純查詢。
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let mut scale_to = |dpi: u32| {
        let suggested: &'static RECT = Box::leak(Box::new(layout(hwnd).0));
        let (target, rect) = (hwnd as usize, &raw const *suggested as usize);
        // 與系統相同，在訊息迴圈執行時送達
        // SAFETY: hwnd 在測試期間有效，suggested 永遠有效。
        let sender = thread::spawn(move || unsafe {
            SendMessageW(target as HWND, WM_DPICHANGED, (dpi << 16 | dpi) as usize, rect as isize);
        });
        while !sender.is_finished() {
            pump(&mut probe);
        }
        pump(&mut probe);
        layout(hwnd).2
    };
    let larger = |n: i32| (f64::from(n) * 1.5).round() as i32;
    assert_eq!(scale_to(dpi * 3 / 2), (larger(width), larger(height)));
    assert_eq!(scale_to(dpi), (width, height));
}
