//! 單一 RDP 連線：在背景執行 IronRDP，把畫面累積在 [`Frame`]，並把狀態變化送回介面。

use std::{
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

use anyhow::Context as _;
use eframe::egui::Color32;
use ironrdp::{
    cliprdr::backend::{ClipboardMessage, ClipboardMessageProxy},
    connector::{ConnectorError, ConnectorErrorKind},
    graphics::pointer::DecodedPointer,
    input::{Database, Operation, Scancode, synchronize_event},
    pdu::{
        input::fast_path::{FastPathInputEvent, KeyboardFlags},
        rdp::capability_sets::MajorPlatformType,
    },
    session::GracefulDisconnectReason,
};
use ironrdp_client::{
    config::{ClipboardType, Config, ConfigBuilder, Destination},
    output_channel::{OutputEventReceiver, output_channel},
    rdp::{AutoReconnectDecision, DesktopUpdate, RdpClient, RdpInputEvent, RdpInputSender, RdpOutputEvent},
};
use ironrdp_cliprdr_native::WinClipboard;

use crate::trust::{TrustStore, Verdict, fingerprint};

/// 開始連線所需的全部資訊（密碼已解開）。
#[derive(Clone)]
pub struct Params {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub width: u16,
    pub height: u16,
    /// 百分比，100 表示不縮放
    pub scale: u32,
    pub keyboard_layout: u32,
    pub clipboard: bool,
    pub sound: bool,
    pub admin: bool,
    pub allow_no_nla: bool,
    /// 使用者為這次連線接受的憑證指紋
    pub accepted: Option<String>,
}

pub enum Event {
    Connected,
    Reconnecting { attempt: u32, max: u32 },
    /// 主機無法在連線中改變解析度或比例，引擎即將以新的解析度、但仍是原本的比例重新連線。
    ResizeFallback,
    /// 憑證需要使用者確認，此連線已中斷。接受後以 [`Params::accepted`] 重新連線；
    /// 不在交握途中等待，否則主機會因逾時而重設連線。
    Certificate { server: String, fingerprint: String, reason: String, changed: bool },
    Pointer(Pointer),
    /// 連線結束；`None` 表示正常結束。
    Ended(Option<String>),
}

pub enum Pointer {
    Default,
    Hidden,
    Bitmap(Arc<DecodedPointer>),
}

/// 遠端桌面的目前畫面，以及尚未上傳到顯示卡的區域。
#[derive(Default)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<Color32>,
    /// 左、上、右、下（不含右下邊界）
    pub dirty: Option<[usize; 4]>,
}

impl Frame {
    fn apply(&mut self, update: DesktopUpdate) {
        let (buffer, width, height, region) = update.into_parts();
        let (width, height) = (usize::from(width.get()), usize::from(height.get()));
        if (width, height) != (self.width, self.height) {
            (self.width, self.height) = (width, height);
            self.pixels.clear();
            self.pixels.resize(width * height, Color32::BLACK);
            self.dirty = Some([0, 0, width, height]);
        }
        let (x0, y0) = (usize::from(region.left), usize::from(region.top));
        let (x1, y1) = (usize::from(region.right) + 1, usize::from(region.bottom) + 1);
        for (row, src) in buffer.chunks_exact(x1 - x0).enumerate() {
            let start = (y0 + row) * width + x0;
            for (dst, px) in self.pixels[start..start + src.len()].iter_mut().zip(src) {
                let [_, r, g, b] = px.to_be_bytes();
                *dst = Color32::from_rgb(r, g, b);
            }
        }
        self.dirty = Some(match self.dirty {
            Some([a, b, c, d]) => [a.min(x0), b.min(y0), c.max(x1), d.max(y1)],
            None => [x0, y0, x1, y1],
        });
    }
}

#[derive(Debug)]
struct ClipboardProxy(RdpInputSender);

impl ClipboardMessageProxy for ClipboardProxy {
    fn send_clipboard_message(&self, message: ClipboardMessage) {
        // 失敗代表連線已結束，不需處理
        let _ = self.0.send_clipboard(message);
    }
}

pub struct Session {
    pub frame: Arc<Mutex<Frame>>,
    pub events: mpsc::Receiver<Event>,
    input: RdpInputSender,
    keys: Database,
    pending: Vec<Operation>,
    pending_raw: Vec<FastPathInputEvent>,
    /// 必須留在建立它的（介面）執行緒，並活得比連線久
    _clipboard: Option<WinClipboard>,
}

impl Session {
    /// `wake` 在有新畫面或事件時被呼叫。啟用剪貼簿時，必須在有訊息迴圈的執行緒上呼叫。
    pub fn start(
        rt: &tokio::runtime::Handle,
        params: Params,
        trust: Arc<TrustStore>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let (event_tx, events) = mpsc::channel();
        let clipboard_enabled = params.clipboard;
        let asked = Arc::new(AtomicBool::new(false));
        let config = build_config(params, trust, event_tx.clone(), Arc::clone(&asked))?;
        let (output_tx, output_rx) = output_channel(64);
        let mut client = RdpClient::new(config, output_tx).with_auto_reconnect(5).with_desktop_updates();
        let input = client.input_sender();

        let clipboard = if clipboard_enabled {
            let clipboard = WinClipboard::with_file_transfer(ClipboardProxy(input.clone()), true)
                .context("無法初始化剪貼簿")?;
            // 讓不同分頁之間也能互相複製貼上
            clipboard.set_announce_while_active(true);
            client = client.with_cliprdr_backend_factory(clipboard.backend_factory());
            Some(clipboard)
        } else {
            None
        };

        let frame = Arc::new(Mutex::new(Frame::default()));
        rt.spawn(forward(output_rx, Arc::clone(&frame), event_tx, asked, wake));
        let handle = rt.clone();
        thread::Builder::new().name("rdp-session".into()).spawn(move || handle.block_on(client.run()))?;

        Ok(Self {
            frame,
            events,
            input,
            keys: Database::new(),
            pending: Vec::new(),
            pending_raw: Vec::new(),
            _clipboard: clipboard,
        })
    }

    pub fn push(&mut self, op: Operation) {
        // 連續的滑鼠移動只需保留最後一筆
        if let (Operation::MouseMove(_), Some(Operation::MouseMove(_))) = (&op, self.pending.last()) {
            self.pending.pop();
        }
        self.pending.push(op);
    }

    /// 包含尚未送出的按鍵。
    pub fn is_pressed(&self, key: Scancode) -> bool {
        self.pending
            .iter()
            .rev()
            .find_map(|op| match op {
                Operation::KeyPressed(k) if *k == key => Some(true),
                Operation::KeyReleased(k) if *k == key => Some(false),
                _ => None,
            })
            .unwrap_or_else(|| self.keys.is_key_pressed(key))
    }

    /// 送出累積的輸入。佇列已滿時保留到下次，避免遺失「放開按鍵」。
    pub fn flush(&mut self) {
        if self.pending.is_empty() && self.pending_raw.is_empty() {
            return;
        }
        if let Ok(permit) = self.input.try_reserve() {
            let mut events = self.keys.apply(self.pending.drain(..));
            events.extend(self.pending_raw.drain(..));
            if !events.is_empty() {
                permit.send(RdpInputEvent::FastPath(events));
            }
        }
    }

    pub fn has_pending_input(&self) -> bool {
        !self.pending.is_empty() || !self.pending_raw.is_empty()
    }

    /// 失去焦點時放開所有按鍵，避免 Ctrl、Alt 卡在遠端。
    pub fn release_all(&mut self) {
        self.flush();
        self.pending_raw.extend(self.keys.release_all());
        self.flush();
    }

    pub fn sync_locks(&mut self, scroll: bool, num: bool, caps: bool) {
        self.pending_raw.push(synchronize_event(scroll, num, caps, false));
        self.flush();
    }

    /// Pause 是唯一使用 E1 前置碼的按鍵。
    pub fn press_pause(&mut self) {
        self.flush();
        let e1 = KeyboardFlags::EXTENDED1;
        let up = KeyboardFlags::RELEASE;
        self.pending_raw.extend([
            FastPathInputEvent::KeyboardEvent(e1, 0x1D),
            FastPathInputEvent::KeyboardEvent(KeyboardFlags::empty(), 0x45),
            FastPathInputEvent::KeyboardEvent(e1 | up, 0x1D),
            FastPathInputEvent::KeyboardEvent(up, 0x45),
        ]);
        self.flush();
    }

    /// 依序按下、再反向放開。
    pub fn chord(&mut self, keys: &[Scancode]) {
        self.release_all();
        keys.iter().for_each(|k| self.push(Operation::KeyPressed(*k)));
        keys.iter().rev().for_each(|k| self.push(Operation::KeyReleased(*k)));
        self.flush();
    }

    pub fn ctrl_alt_del(&mut self) {
        self.chord(&[
            Scancode::from_u8(false, 0x1D),
            Scancode::from_u8(false, 0x38),
            Scancode::from_u8(true, 0x53),
        ]);
    }

    pub fn windows_key(&mut self) {
        self.chord(&[Scancode::from_u8(true, 0x5B)]);
    }

    /// 要求遠端改變解析度與縮放百分比。佇列已滿時回傳 false，稍後再試。
    pub fn resize(&self, width: u16, height: u16, scale_factor: u32) -> bool {
        self.input
            .try_send(RdpInputEvent::Resize { width, height, scale_factor, physical_size: None })
            .is_ok()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // 只中斷連線，不會登出遠端的工作階段
        self.input.request_close();
    }
}

/// 顯示控制通道要求寬度為偶數，且介於 200 到 8192。
pub fn valid_size(width: f32, height: f32) -> (u16, u16) {
    let clamp = |v: f32| v.clamp(200.0, 8192.0) as u16;
    (clamp(width) & !1, clamp(height))
}

fn build_config(
    p: Params,
    trust: Arc<TrustStore>,
    events: mpsc::Sender<Event>,
    asked: Arc<AtomicBool>,
) -> anyhow::Result<Config> {
    let events = Mutex::new(events);
    let accepted = p.accepted;
    let verify = move |der: &[u8], server: &str, reason: &str| {
        let fingerprint = fingerprint(der);
        if accepted.as_ref() == Some(&fingerprint) {
            return true;
        }
        let changed = match trust.check(server, &fingerprint) {
            Verdict::Trusted => return true,
            Verdict::Unknown => false,
            Verdict::Changed => true,
        };
        let event = Event::Certificate {
            server: server.to_owned(),
            fingerprint,
            reason: reason.to_owned(),
            changed,
        };
        // 自動重連可能再次走到這裡，只需詢問一次
        if !asked.swap(true, Ordering::SeqCst) {
            let _ = events.lock().unwrap().send(event);
        }
        false
    };

    let (domain, username) = match p.username.split_once('\\') {
        Some((d, u)) => (Some(d.to_owned()), u.to_owned()),
        None => (None, p.username),
    };
    let mut builder = ConfigBuilder::new()
        .with_destination(Destination::from_parts(p.host, p.port))
        .with_username(username)
        .with_password(p.password)
        .with_client_build(26100)
        .with_client_dir("rdp-tabs")
        .with_client_name(std::env::var("COMPUTERNAME").unwrap_or_else(|_| "rdp-tabs".into()))
        .with_platform(MajorPlatformType::WINDOWS)
        .with_keyboard_layout(p.keyboard_layout)
        .with_desktop_width(p.width)
        .with_desktop_height(p.height)
        .with_desktop_scale_factor(p.scale)
        .with_credssp(true)
        // 關閉純 TLS 即強制使用 NLA
        .with_tls(p.allow_no_nla)
        // 引擎預設接受任何憑證，這裡必須明確開啟驗證
        .with_certificate_validation(ironrdp_tls::CertificateValidation::Strict)
        .with_certificate_validation_callback(Arc::new(verify))
        .with_server_pointer(true)
        .with_pointer_software_rendering(false)
        .with_administrative_session(p.admin)
        .with_sound(p.sound)
        .with_clipboard(if p.clipboard { ClipboardType::Enable } else { ClipboardType::Disable });
    if let Some(domain) = domain {
        builder = builder.with_domain(domain);
    }
    builder.build()
}

async fn forward(
    mut output: OutputEventReceiver,
    frame: Arc<Mutex<Frame>>,
    events: mpsc::Sender<Event>,
    asked: Arc<AtomicBool>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let mut ended = false;
    while let Some(event) = output.recv().await {
        if asked.load(Ordering::SeqCst) {
            // 之後的失敗都是等待確認憑證造成的
            wake();
            return;
        }
        let event = match event {
            RdpOutputEvent::DesktopUpdate(update) => {
                frame.lock().unwrap().apply(update);
                wake();
                continue;
            }
            RdpOutputEvent::Connected | RdpOutputEvent::AutoReconnected => Event::Connected,
            RdpOutputEvent::AutoReconnecting { attempt, maximum_attempts: max, response, .. } => {
                let _ = response.send(AutoReconnectDecision::Continue);
                Event::Reconnecting { attempt, max }
            }
            RdpOutputEvent::DisplayResizeFallback(_) => Event::ResizeFallback,
            RdpOutputEvent::PointerDefault => Event::Pointer(Pointer::Default),
            RdpOutputEvent::PointerHidden => Event::Pointer(Pointer::Hidden),
            RdpOutputEvent::PointerBitmap(p) => Event::Pointer(Pointer::Bitmap(p)),
            RdpOutputEvent::ConnectionFailure(e) => Event::Ended(Some(describe(&e))),
            RdpOutputEvent::Terminated(Ok(reason)) => Event::Ended(match reason {
                GracefulDisconnectReason::UserInitiated => None,
                GracefulDisconnectReason::ServerInitiated => Some("遠端主機已結束連線".into()),
                GracefulDisconnectReason::Other(s) => Some(format!("遠端主機已結束連線：{s}")),
            }),
            RdpOutputEvent::Terminated(Err(e)) => {
                let hint = if was_reset(&e) { RESET_HINT } else { "" };
                Event::Ended(Some(format!("連線中斷\n{hint}{}", e.report())))
            }
            _ => continue,
        };
        ended |= matches!(event, Event::Ended(_));
        if events.send(event).is_err() {
            return;
        }
        wake();
    }
    if !ended && !asked.load(Ordering::SeqCst) {
        let _ = events.send(Event::Ended(Some("連線意外結束".into())));
        wake();
    }
}

const RESET_HINT: &str = "主機主動切斷了連線（10054）。\n";

/// 錯誤鏈中是否有「連線被對方重設」。
fn was_reset(e: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(e), |e| e.source()).any(|e| {
        // io::Error 包住另一個 io::Error 時，source() 會略過內層
        let mut io = e.downcast_ref::<io::Error>();
        while let Some(i) = io {
            if i.kind() == io::ErrorKind::ConnectionReset {
                return true;
            }
            io = i.get_ref().and_then(|e| e.downcast_ref());
        }
        e.to_string().contains("os error 10054")
    })
}

fn describe(e: &ConnectorError) -> String {
    let title = match e.kind() {
        ConnectorErrorKind::Credssp(_) | ConnectorErrorKind::AccessDenied => "登入失敗，請檢查帳號與密碼",
        ConnectorErrorKind::Negotiation(_) => "無法與主機協商安全性（主機可能不支援 NLA）",
        _ => "無法連線",
    };
    let hint = if was_reset(e) { RESET_HINT } else { "" };
    format!("{title}\n{hint}{}", e.report())
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;

    use ironrdp::pdu::geometry::InclusiveRectangle;

    use super::*;

    fn update(w: u16, h: u16, [left, top, right, bottom]: [u16; 4], px: u32) -> DesktopUpdate {
        let n = usize::from(right - left + 1) * usize::from(bottom - top + 1);
        let nz = |v| NonZeroU16::new(v).unwrap();
        DesktopUpdate::new(vec![px; n], nz(w), nz(h), InclusiveRectangle { left, top, right, bottom }).unwrap()
    }

    #[test]
    fn frame_merges_regions() {
        let mut f = Frame::default();
        f.apply(update(4, 3, [0, 0, 3, 2], 0));
        f.dirty = None;
        f.apply(update(4, 3, [1, 1, 2, 1], 0x0011_2233));
        assert_eq!(f.dirty, Some([1, 1, 3, 2]));
        assert_eq!(f.pixels[5], Color32::from_rgb(0x11, 0x22, 0x33));
        assert_eq!(f.pixels[7], Color32::BLACK);
        f.apply(update(4, 3, [0, 0, 0, 0], 1));
        assert_eq!(f.dirty, Some([0, 0, 3, 2]));
        f.apply(update(2, 2, [0, 0, 1, 1], 0));
        assert_eq!((f.pixels.len(), f.dirty), (4, Some([0, 0, 2, 2])));
    }

    #[test]
    fn sizes_are_valid() {
        assert_eq!(valid_size(1001.7, 700.9), (1000, 700));
        assert_eq!(valid_size(10.0, 99999.0), (200, 8192));
    }
}
