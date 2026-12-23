//! 剪貼簿雙向測試。在獨立的 window station 執行，不會動到使用者的剪貼簿。

mod support;

use std::{
    ptr::{null, null_mut},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use rdp_tabs::{
    session::{Event, Params, Session},
    trust::TrustStore,
};
use windows_sys::Win32::{
    System::StationsAndDesktops::{CreateDesktopW, CreateWindowStationW, SetProcessWindowStation, SetThreadDesktop},
    UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage},
};

const ALL: u32 = 0x1000_0000; // GENERIC_ALL

fn isolate() {
    // SAFETY: 依文件順序建立並切換；此時本執行緒尚未建立任何視窗。
    unsafe {
        let station = CreateWindowStationW(null(), 0, ALL, null());
        assert!(!station.is_null(), "{}", std::io::Error::last_os_error());
        assert_ne!(SetProcessWindowStation(station), 0, "{}", std::io::Error::last_os_error());
        let name: Vec<u16> = format!("rdptabs-{}\0", std::process::id()).encode_utf16().collect();
        let desktop = CreateDesktopW(name.as_ptr(), null(), null(), 0, ALL, null());
        assert!(!desktop.is_null(), "{}", std::io::Error::last_os_error());
        assert_ne!(SetThreadDesktop(desktop), 0, "{}", std::io::Error::last_os_error());
    }
}

/// 如同介面執行緒般處理視窗訊息，直到條件成立。
fn pump<T>(what: &str, mut done: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        // SAFETY: 標準的訊息迴圈。
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Some(v) = done() {
            return v;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "逾時：{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 模擬其他程式讀取剪貼簿
fn paste() -> Result<String, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(arboard::Clipboard::new().and_then(|mut c| c.get_text()).map_err(|e| e.to_string()));
    });
    pump("讀取剪貼簿", || rx.try_recv().ok())
}

#[test]
fn text_both_ways() {
    isolate();
    let remote = support::Clipboard::default();
    let (addr, _) = support::spawn_with(([127, 0, 0, 1], 0).into(), remote.clone());
    let path = std::env::temp_dir().join(format!("rdptabs-clip-{}.json", std::process::id()));
    let trust = Arc::new(TrustStore::load(path.clone()).unwrap());
    let rt = tokio::runtime::Runtime::new().unwrap();
    let start = || {
        let params = Params {
            host: "127.0.0.1".into(),
            port: addr.port(),
            username: support::USER.into(),
            password: support::PASSWORD.into(),
            width: 800,
            height: 600,
            scale: 100,
            keyboard_layout: 0x409,
            clipboard: true,
            sound: false,
            admin: false,
            allow_no_nla: false,
            accepted: None,
        };
        Session::start(rt.handle(), params, Arc::clone(&trust), || {}).unwrap()
    };
    let copy = |s: &str| arboard::Clipboard::new().unwrap().set_text(s).unwrap();
    let received = |s: &str| {
        pump(&format!("遠端收到「{s}」，目前 {:?}", remote.received), || {
            remote.received.lock().unwrap().iter().any(|t| t == s).then_some(())
        });
    };

    copy("連線前複製");
    let s = start();
    let fp = pump("憑證", || match s.events.try_recv() {
        Ok(Event::Certificate { fingerprint, .. }) => Some(fingerprint),
        _ => None,
    });
    drop(s);
    trust.trust(&addr.to_string(), &fp).unwrap();
    std::fs::remove_file(&path).unwrap();
    let s = start();
    pump("連線", || match s.events.try_recv() {
        Ok(Event::Connected) => Some(()),
        Ok(Event::Ended(e)) => panic!("{e:?}"),
        _ => None,
    });

    received("連線前複製");
    copy("本機到遠端");
    received("本機到遠端");
    remote.copy("遠端到本機");
    let start = Instant::now();
    let mut got = paste();
    while got.as_deref() != Ok("遠端到本機") && start.elapsed() < Duration::from_secs(8) {
        pump("稍候", || (start.elapsed().as_millis() % 200 < 20).then_some(()));
        got = paste();
    }
    assert_eq!(got.as_deref(), Ok("遠端到本機"));
    copy("再次本機到遠端");
    received("再次本機到遠端");
}
