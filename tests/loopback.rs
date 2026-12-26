//! 對本機的 IronRDP 伺服器進行端對端測試：TLS、NLA、畫面、輸入與改變解析度。

mod support;

use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use ironrdp::input::{MouseButton, MousePosition, Operation, Scancode};
use rdp_tabs::{
    session::{Event, Params, Pointer, Session},
    trust::TrustStore,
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
