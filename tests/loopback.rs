//! 對本機的 IronRDP 伺服器進行端對端測試：TLS、NLA、畫面、輸入與改變解析度。

mod support;

use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use eframe::egui;
use ironrdp::input::{MouseButton, MousePosition, Operation, Scancode};
use rdp_tabs::{
    model::Connection,
    session::{Event, Params, Pointer, Session},
    trust::TrustStore,
    view::View,
};

const TIMEOUT: Duration = Duration::from_secs(15);

struct Fixture {
    rt: tokio::runtime::Runtime,
    addr: SocketAddr,
    log: support::Log,
    trust: Arc<TrustStore>,
    path: std::path::PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let (addr, log) = support::spawn(([127, 0, 0, 1], 0).into());
        let path = std::env::temp_dir().join(format!("rdptabs-loop-{name}-{}.json", std::process::id()));
        let trust = Arc::new(TrustStore::load(path.clone()).unwrap());
        Self { rt: tokio::runtime::Runtime::new().unwrap(), addr, log, trust, path }
    }

    fn start(&self, password: &str) -> Session {
        self.start_with(password, None)
    }

    fn start_with(&self, password: &str, accepted: Option<String>) -> Session {
        let params = Params {
            host: "127.0.0.1".into(),
            port: self.addr.port(),
            username: support::USER.into(),
            password: password.into(),
            width: 800,
            height: 600,
            scale: 100,
            keyboard_layout: 0x409,
            clipboard: false,
            sound: false,
            admin: false,
            allow_no_nla: false,
            accepted,
        };
        Session::start(self.rt.handle(), params, Arc::clone(&self.trust), || {}).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn next(s: &Session) -> Event {
    loop {
        match s.events.recv_timeout(TIMEOUT).expect("等待事件逾時") {
            Event::Pointer(_) => {}
            e => return e,
        }
    }
}

/// 等待憑證確認事件，並確定連線在使用者決定之前就已結束。
fn certificate(f: &Fixture, s: &Session) -> String {
    let Event::Certificate { server, fingerprint, changed, .. } = next(s) else { panic!("應詢問憑證") };
    assert_eq!(server, f.addr.to_string());
    assert!(!changed);
    assert!(s.events.recv_timeout(TIMEOUT).is_err(), "詢問憑證後不應再有事件");
    assert_eq!(s.frame.lock().unwrap().width, 0);
    fingerprint
}

fn connected(s: &Session) {
    match next(s) {
        Event::Connected => {}
        Event::Ended(e) => panic!("連線失敗：{e:?}"),
        _ => panic!("非預期的事件"),
    }
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < TIMEOUT, "逾時：{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn shows_pattern(s: &Session, w: u16, h: u16) -> bool {
    let f = s.frame.lock().unwrap();
    if (f.width, f.height) != (w.into(), h.into()) {
        return false;
    }
    [(10, 10), (w - 10, 10), (10, h - 10), (w - 10, h - 10)].iter().all(|&(x, y)| {
        let p = f.pixels[usize::from(y) * f.width + usize::from(x)];
        let c = support::color(x, y, w, h);
        // 容許編碼造成的微小誤差
        [p.r(), p.g(), p.b()].iter().zip(c).all(|(a, b)| a.abs_diff(b) < 8)
    })
}

#[test]
fn full_session() {
    let f = Fixture::new("full");
    let fingerprint = certificate(&f, &f.start(support::PASSWORD));
    f.trust.trust(&f.addr.to_string(), &fingerprint).unwrap();
    let mut s = f.start(support::PASSWORD);
    connected(&s);
    wait("初始畫面", || shows_pattern(&s, 800, 600));
    wait("遠端指標", || {
        s.events.try_iter().any(|e| matches!(e, Event::Pointer(Pointer::Bitmap(p)) if (p.width, p.height, p.hotspot_x, p.hotspot_y) == (32, 32, 3, 5)))
    });

    s.push(Operation::MouseMove(MousePosition { x: 1, y: 1 }));
    s.push(Operation::MouseMove(MousePosition { x: 123, y: 45 }));
    s.push(Operation::MouseButtonPressed(MouseButton::Left));
    s.push(Operation::MouseButtonReleased(MouseButton::Left));
    s.push(Operation::KeyPressed(Scancode::from_u8(false, 0x1E)));
    s.flush();
    s.release_all();
    s.ctrl_alt_del();
    let log = Arc::clone(&f.log);
    let has = |needle: &str| log.lock().unwrap().iter().any(|l| l.contains(needle));
    wait("輸入", || has("Released { code: 83, extended: true"));
    assert!(has("Button { x: 123, y: 45, button: Left, pressed: true }"), "{:?}", f.log.lock().unwrap());
    assert!(has("Pressed { code: 30, extended: false"));
    assert!(has("Released { code: 30, extended: false"), "失去焦點時應放開按鍵");
    assert!(!has("Move { x: 1, y: 1 }"), "連續移動應合併");

    wait("改變解析度", || s.resize(1024, 700, 100));
    wait("新解析度的畫面", || shows_pattern(&s, 1024, 700));

    drop(s);
    connected(&f.start(support::PASSWORD));
}

/// 在 1800×1200 的視窗中畫一次遠端畫面。
fn frame(ctx: &egui::Context, view: &mut View, s: &mut Session, conn: &Connection, events: Vec<egui::Event>) {
    let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1800.0, 1200.0)));
    let mut output = ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| {
        view.show(ui, s, conn, false, true);
    });
    // 沒有顯示卡可上傳，必須明確捨棄
    output.textures_delta.clear();
}

/// 由主機縮放時送出比例；由本機放大時改為要求較小的桌面並鋪滿整個區域，且滑鼠位置要換算回去。
#[test]
fn scaled_view() {
    let f = Fixture::new("scale");
    let fingerprint = certificate(&f, &f.start(support::PASSWORD));
    let pos = egui::pos2(1650.0, 1050.0);
    let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    for (magnify, (w, h), layout, click) in [
        (false, (1800, 1200), "Layout 1800x1200 Some(150)", "Button { x: 1650, y: 1050, button: Left, pressed: true }"),
        (true, (1200, 800), "Layout 1200x800 Some(100)", "Button { x: 1100, y: 700, button: Left, pressed: true }"),
    ] {
        let mut s = f.start_with(support::PASSWORD, Some(fingerprint.clone()));
        connected(&s);
        let ctx = egui::Context::default();
        let mut view = View::default();
        view.connected(((800, 600), 100));
        let conn = Connection { scale: 150, magnify, ..Default::default() };
        let mut frame = |s: &mut Session, events| frame(&ctx, &mut view, s, &conn, events);
        let has = |needle: &str| f.log.lock().unwrap().iter().any(|l| l.contains(needle));
        wait(layout, || {
            frame(&mut s, Vec::new());
            has(layout) && shows_pattern(&s, w, h)
        });
        frame(&mut s, vec![egui::Event::PointerMoved(pos)]);
        frame(&mut s, vec![button(true)]);
        frame(&mut s, vec![button(false)]);
        wait(click, || has(click));
    }
}

/// 連線中變更縮放時不重新連線。測試伺服器和部分主機一樣，只有解析度改變時才會回應。
#[test]
fn rescale_keeps_the_connection() {
    let f = Fixture::new("rescale");
    let fingerprint = certificate(&f, &f.start(support::PASSWORD));
    let mut s = f.start_with(support::PASSWORD, Some(fingerprint));
    connected(&s);
    let ctx = egui::Context::default();
    let mut view = View::default();
    view.connected(((800, 600), 100));
    let fixed = Connection { fit_window: false, width: 1024, height: 768, ..Default::default() };
    let mut step = |conn: Connection, (w, h): (u16, u16), scale: u32| {
        f.log.lock().unwrap().clear();
        let layout = format!("Layout {w}x{h} Some({scale})");
        wait(&layout, || {
            frame(&ctx, &mut view, &mut s, &conn, Vec::new());
            f.log.lock().unwrap().contains(&layout) && shows_pattern(&s, w, h)
        });
        // 每次變更只送一次要求
        for _ in 0..30 {
            frame(&ctx, &mut view, &mut s, &conn, Vec::new());
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(f.log.lock().unwrap().iter().filter(|l| l.starts_with("Layout")).count(), 1);
        assert!(s.events.try_iter().all(|e| matches!(e, Event::Pointer(_))), "不應重新連線");
    };
    step(Connection::default(), (1800, 1200), 100);
    step(Connection { scale: 150, ..Default::default() }, (1800, 1199), 150);
    step(Connection { scale: 200, ..Default::default() }, (1800, 1200), 200);
    step(Connection { scale: 200, magnify: true, ..Default::default() }, (900, 600), 100);
    step(fixed.clone(), (1024, 768), 100);
    step(Connection { scale: 150, ..fixed }, (1024, 767), 150);
}

#[test]
fn certificate_is_accepted_once() {
    let f = Fixture::new("once");
    let fingerprint = certificate(&f, &f.start(support::PASSWORD));
    connected(&f.start_with(support::PASSWORD, Some(fingerprint)));
    // 沒有記住，也不接受其他指紋
    certificate(&f, &f.start_with(support::PASSWORD, Some("00".into())));
}

#[test]
fn wrong_password_is_reported() {
    let f = Fixture::new("password");
    let fingerprint = certificate(&f, &f.start("wrong"));
    let s = f.start_with("wrong", Some(fingerprint));
    match next(&s) {
        Event::Ended(Some(e)) => println!("{e}"),
        _ => panic!("錯誤密碼不應連線成功"),
    }
}
