//! 只聽本機的測試用 RDP 伺服器：畫面為四色方塊，並記錄收到的輸入。

use std::{
    net::SocketAddr,
    num::{NonZeroU16, NonZeroUsize},
    sync::{Arc, Mutex},
    time::Duration,
};

use ironrdp_cliprdr::{
    backend::{ClipboardMessage, CliprdrBackend, CliprdrBackendFactory},
    pdu::{
        ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest, FileContentsResponse,
        FormatDataRequest, FormatDataResponse, LockDataId, OwnedFormatDataResponse,
    },
};
use ironrdp_server::{
    BitmapUpdate, Credentials, DesktopSize, DisplayContext, DisplayUpdate, KeyboardEvent, MouseEvent, PixelFormat, RGBAPointer,
    CliprdrServerFactory, RdpServer, RdpServerDisplay, ServerEvent, ServerEventSender, RdpServerDisplayUpdates, RdpServerInputHandler, ServerResult, TlsIdentityCtx,
};

pub const USER: &str = "tester";
pub const PASSWORD: &str = "local-test-only";

pub type Log = Arc<Mutex<Vec<String>>>;

/// 遠端的文字剪貼簿
#[derive(Clone, Debug, Default)]
pub struct Clipboard {
    sender: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<ServerEvent>>>>,
    text: Arc<Mutex<String>>,
    /// 從用戶端取得的文字
    pub received: Arc<Mutex<Vec<String>>>,
}

#[allow(dead_code)]
impl Clipboard {
    fn send(&self, m: ClipboardMessage) {
        if let Some(s) = &*self.sender.lock().unwrap() {
            let _ = s.send(ServerEvent::Clipboard(m));
        }
    }
    /// 模擬使用者在遠端按下 Ctrl+C
    pub fn copy(&self, text: &str) {
        *self.text.lock().unwrap() = text.into();
        self.send(ClipboardMessage::SendInitiateCopy(vec![ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]));
    }
}

ironrdp_core::impl_as_any!(Clipboard);

impl CliprdrBackend for Clipboard {
    fn temporary_directory(&self) -> &str {
        ".cliprdr"
    }
    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::empty()
    }
    fn on_ready(&mut self) {}
    fn on_request_format_list(&mut self) {}
    fn on_process_negotiated_capabilities(&mut self, _: ClipboardGeneralCapabilityFlags) {}
    fn on_remote_copy(&mut self, formats: &[ClipboardFormat]) {
        if formats.iter().any(|f| f.id() == ClipboardFormatId::CF_UNICODETEXT) {
            self.send(ClipboardMessage::SendInitiatePaste(ClipboardFormatId::CF_UNICODETEXT));
        }
    }
    fn on_format_data_request(&mut self, _: FormatDataRequest) {
        let text = self.text.lock().unwrap().clone();
        self.send(ClipboardMessage::SendFormatData(OwnedFormatDataResponse::new_unicode_string(&text)));
    }
    fn on_format_data_response(&mut self, r: FormatDataResponse<'_>) {
        let text = r.to_unicode_string().unwrap_or_else(|e| format!("錯誤：{e}"));
        self.received.lock().unwrap().push(text);
    }
    fn on_file_contents_request(&mut self, _: FileContentsRequest) {}
    fn on_file_contents_response(&mut self, _: FileContentsResponse<'_>) {}
    fn on_lock(&mut self, _: LockDataId) {}
    fn on_unlock(&mut self, _: LockDataId) {}
}

impl CliprdrBackendFactory for Clipboard {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        Box::new(self.clone())
    }
}
impl ServerEventSender for Clipboard {
    fn set_sender(&mut self, s: tokio::sync::mpsc::UnboundedSender<ServerEvent>) {
        *self.sender.lock().unwrap() = Some(s);
    }
}
impl CliprdrServerFactory for Clipboard {}

struct Input(Log);

impl RdpServerInputHandler for Input {
    fn keyboard(&mut self, event: KeyboardEvent) {
        self.0.lock().unwrap().push(format!("{event:?}"));
    }
    fn mouse(&mut self, event: MouseEvent) {
        self.0.lock().unwrap().push(format!("{event:?}"));
    }
}

struct Display(Arc<Mutex<DesktopSize>>, Log);

struct Updates {
    size: DesktopSize,
    shared: Arc<Mutex<DesktopSize>>,
    sent: bool,
    pointer_sent: bool,
}

/// 左上紅、右上綠、左下藍、右下白
pub fn color(x: u16, y: u16, w: u16, h: u16) -> [u8; 3] {
    match (x < w / 2, y < h / 2) {
        (true, true) => [255, 0, 0],
        (false, true) => [0, 255, 0],
        (true, false) => [0, 0, 255],
        (false, false) => [255, 255, 255],
    }
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Updates {
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        if self.sent && !self.pointer_sent {
            self.pointer_sent = true;
            let data = [255, 0, 255, 255].repeat(32 * 32);
            return Ok(Some(DisplayUpdate::RGBAPointer(RGBAPointer { cache_index: 0, width: 32, height: 32, hot_x: 3, hot_y: 5, data })));
        }
        while self.sent {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let now = *self.shared.lock().unwrap();
            if (now.width, now.height) != (self.size.width, self.size.height) {
                self.size = now;
                return Ok(Some(DisplayUpdate::Resize(now)));
            }
        }
        self.sent = true;
        let (w, h) = (self.size.width, self.size.height);
        let mut data = Vec::with_capacity(usize::from(w) * usize::from(h) * 4);
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = color(x, y, w, h);
                data.extend([b, g, r, 255]);
            }
        }
        Ok(Some(DisplayUpdate::Bitmap(BitmapUpdate {
            x: 0,
            y: 0,
            width: NonZeroU16::new(w).unwrap(),
            height: NonZeroU16::new(h).unwrap(),
            format: PixelFormat::BgrA32,
            data: data.into(),
            stride: NonZeroUsize::new(usize::from(w) * 4).unwrap(),
        })))
    }
}

#[async_trait::async_trait]
impl RdpServerDisplay for Display {
    async fn size(&mut self) -> DesktopSize {
        *self.0.lock().unwrap()
    }
    async fn request_initial_size(&mut self, client: DesktopSize) -> DesktopSize {
        *self.0.lock().unwrap() = client;
        client
    }
    async fn updates(&mut self, _: DisplayContext) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        Ok(Box::new(Updates { size: *self.0.lock().unwrap(), shared: Arc::clone(&self.0), sent: false, pointer_sent: false }))
    }
    fn request_layout(&mut self, layout: ironrdp_displaycontrol::pdu::DisplayControlMonitorLayout) {
        if let Some(m) = layout.monitors().first() {
            let (w, h) = m.dimensions();
            self.1.lock().unwrap().push(format!("Layout {w}x{h} {:?}", m.desktop_scale_factor()));
            *self.0.lock().unwrap() = DesktopSize { width: w as u16, height: h as u16 };
        }
    }
}

/// 在新執行緒啟動伺服器，回傳位址與輸入紀錄。憑證每次重新產生。
#[allow(dead_code)]
pub fn spawn(addr: SocketAddr) -> (SocketAddr, Log) {
    spawn_with(addr, Clipboard::default())
}

pub fn spawn_with(addr: SocketAddr, clipboard: Clipboard) -> (SocketAddr, Log) {
    let log = Log::default();
    let (input, layouts) = (Input(Arc::clone(&log)), Arc::clone(&log));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let dir = std::env::temp_dir().join(format!("rdptabs-cert-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let (c, k) = (dir.join("c.pem"), dir.join("k.pem"));
        std::fs::write(&c, cert.cert.pem()).unwrap();
        std::fs::write(&k, cert.signing_key.serialize_pem()).unwrap();
        let identity = TlsIdentityCtx::init_from_paths(&c, &k).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(tokio::task::LocalSet::new().run_until(async move {
            let size = Arc::new(Mutex::new(DesktopSize { width: 800, height: 600 }));
            let mut server = RdpServer::builder()
                .with_addr(addr)
                .with_hybrid(identity.make_acceptor().unwrap(), identity.pub_key)
                .with_input_handler(input)
                .with_display_handler(Display(size, layouts))
                .with_cliprdr_factory(Some(Box::new(clipboard)))
                .build();
            server.set_credentials(Some(Credentials { username: USER.into(), password: PASSWORD.into(), domain: None }));
            let handle = server.handle().clone();
            tokio::task::spawn_local(async move {
                loop {
                    if let Ok(Some(a)) = handle.local_addr().await {
                        let _ = tx.send(a);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            });
            server.run().await.unwrap();
        }));
    });
    (rx.recv_timeout(Duration::from_secs(10)).expect("測試伺服器未啟動"), log)
}
