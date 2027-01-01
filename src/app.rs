//! 主視窗：連線清單、分頁與對話框。

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, mpsc},
    thread,
};

use eframe::egui::{self, Align, Color32, Key, Layout, Modal, Panel, RichText, TextEdit};

use crate::{
    backup,
    check::{self, Attempt},
    crypto, keyboard,
    model::{Batch, Connection, Imported, Store, parse_address, write_json},
    rdpfile,
    session::{Event, Params, Session, valid_size},
    share, titlebar,
    trust::TrustStore,
    update::{self, Release, Source},
    view::{Shortcut, View, scale_percent, zoom},
};

const RED: Color32 = Color32::from_rgb(220, 80, 70);
const AMBER: Color32 = Color32::from_rgb(220, 160, 50);
const GREEN: Color32 = Color32::from_rgb(70, 180, 100);
const TAB_HEIGHT: f32 = 30.0;
/// 縮小、放大、關閉鈕各自的寬度
const WINDOW_BUTTON: f32 = 46.0;
/// 分頁再多也保留給拖曳視窗的寬度
const DRAG_WIDTH: f32 = 60.0;
/// 分頁對齊遠端畫面時至少保留的寬度；視窗太窄就不對齊
const MIN_TABS_WIDTH: f32 = 230.0;
const MAX_RECENT: usize = 8;
/// 可選的縮放百分比
const SCALES: [u16; 7] = [100, 125, 150, 175, 200, 250, 300];
const MAGNIFY: &str = "由本機放大畫面";
const MAGNIFY_HINT: &str = "選了比例卻沒有變大時使用，任何主機都有效，但文字較模糊";
/// 連線測試的類型與帶入的連接埠；不在其中的都算「其它」
const CHECK_KINDS: [(&str, &str); 2] = [("SQL Server", "1433"), ("遠端桌面", "3389")];

enum Status {
    Connecting,
    Connected,
    Reconnecting(u32, u32),
    Ended(String),
}

struct CertPrompt {
    server: String,
    fingerprint: String,
    reason: String,
    changed: bool,
}

struct Tab {
    key: u64,
    conn: Connection,
    /// 引擎自行重新連線時用的設定，也用於確認憑證後重新連線
    params: Params,
    status: Status,
    session: Option<Session>,
    view: View,
    cert: Option<CertPrompt>,
}

struct Editor {
    conn: Connection,
    port: String,
    password: String,
    clear_password: bool,
    error: String,
}

/// 連線前詢問帳號密碼
struct Login {
    conn: Connection,
    /// 重新連線時要取代的分頁
    tab: Option<u64>,
    username: String,
    password: String,
    remember: bool,
    focus: bool,
}

struct Export {
    /// None 為全部連線
    group: Option<String>,
    with_passwords: bool,
    passphrase: String,
    again: String,
    error: String,
}

/// 等待輸入分享密碼的加密檔
struct Unlock {
    files: Vec<(String, Vec<u8>)>,
    passphrase: String,
    replace: bool,
    focus: bool,
    error: String,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum PasswordEdit {
    #[default]
    Keep,
    Set,
    Clear,
}

#[derive(Default)]
struct BatchDialog {
    set_group: bool,
    group: String,
    set_username: bool,
    username: String,
    password_edit: PasswordEdit,
    password: String,
    fit_window: Option<bool>,
    scale: Option<u16>,
    magnify: Option<bool>,
    clipboard: Option<bool>,
    sound: Option<bool>,
    admin: Option<bool>,
    error: String,
}

struct RestoreDialog {
    backups: Vec<(PathBuf, String, usize)>,
    selected: usize,
}

type CheckResult = io::Result<Vec<Attempt>>;

struct CheckDialog {
    host: String,
    port: String,
    /// 帶入的連線所設定的 (主機, RD 閘道)
    gateway: Option<(String, String)>,
    focus: bool,
    error: String,
    /// 測試中的主機、連接埠與結果
    running: Option<(String, u16, mpsc::Receiver<CheckResult>)>,
    /// 最近一次的結論
    outcome: Option<(String, Color32)>,
}

struct CheckRecord {
    title: String,
    result: CheckResult,
}

/// 已查到的新版
struct Update {
    release: Release,
    stage: Stage,
    /// 對話框是否開啟。關閉後仍在背景下載，完成時只改變標題列的按鈕，不打斷遠端的操作
    open: bool,
}

enum Stage {
    Available,
    /// 已下載的位元組數
    Downloading(u64),
    /// 已換上新版，重新啟動這個執行檔即可
    Installed(PathBuf),
    Failed(String),
}

enum UpdateEvent {
    Found(Release),
    Progress(u64),
    /// 新版已放在這個執行檔旁邊
    Downloaded(PathBuf),
    Failed(String),
}

pub struct App {
    // 欄位依宣告順序釋放：分頁（連線）必須早於 runtime
    tabs: Vec<Tab>,
    runtime: tokio::runtime::Runtime,
    store: Store,
    trust: Arc<TrustStore>,
    active: usize,
    next_key: u64,
    search: String,
    quick: String,
    editor: Option<Editor>,
    login: Option<Login>,
    export: Option<Export>,
    unlock: Option<Unlock>,
    batch: Option<BatchDialog>,
    restore: Option<RestoreDialog>,
    delete: Option<BTreeSet<u64>>,
    check: Option<CheckDialog>,
    /// 這次執行期間的連線測試，由新到舊
    checks: Vec<CheckRecord>,
    update: Option<Update>,
    update_events: (mpsc::Sender<UpdateEvent>, mpsc::Receiver<UpdateEvent>),
    /// 清單是否在多選模式
    multi: bool,
    selected: BTreeSet<u64>,
    /// 最近使用的連線 id，由新到舊
    recent: Vec<u64>,
    recent_path: PathBuf,
    message: Option<String>,
    show_list: bool,
    /// 清單的右緣，也就是遠端畫面的左緣
    list_right: f32,
    fullscreen: bool,
    grab_focus: bool,
    /// 遠端畫面區域的大小（實體像素），用於決定新連線的解析度
    area: (f32, f32),
}

enum Action {
    Connect(u64),
    Edit(Connection),
    Favorite(u64),
    Check(u64),
    Delete(u64),
}

impl App {
    pub fn new(dir: &Path) -> Result<Self, String> {
        Ok(Self {
            tabs: Vec::new(),
            runtime: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?,
            store: Store::load(dir.join("connections.json"))?,
            trust: Arc::new(TrustStore::load(dir.join("trusted_certs.json"))?),
            active: 0,
            next_key: 1,
            search: String::new(),
            quick: String::new(),
            editor: None,
            login: None,
            export: None,
            unlock: None,
            batch: None,
            restore: None,
            delete: None,
            check: None,
            checks: Vec::new(),
            update: None,
            update_events: mpsc::channel(),
            multi: false,
            selected: BTreeSet::new(),
            // 只是方便使用的紀錄，損毀時重新開始即可
            recent: fs::read(dir.join("recent.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default(),
            recent_path: dir.join("recent.json"),
            message: None,
            show_list: true,
            list_right: 0.0,
            fullscreen: false,
            grab_focus: false,
            area: (1280.0, 720.0),
        })
    }

    pub fn setup(&self, ctx: &egui::Context) {
        keyboard::set_context(ctx.clone());
        let mut fonts = egui::FontDefinitions::default();
        let dir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
        for name in ["msjh.ttc", "msyh.ttc", "mingliu.ttc"] {
            if let Ok(data) = fs::read(Path::new(&dir).join("Fonts").join(name)) {
                fonts.font_data.insert("cjk".into(), Arc::new(egui::FontData::from_owned(data)));
                for family in fonts.families.values_mut() {
                    family.push("cjk".into());
                }
                break;
            }
        }
        ctx.set_fonts(fonts);
        self.check_update(ctx);
    }

    /// 查不到（離線、被防火牆擋住）就當作沒有新版，下次啟動時再查。
    fn check_update(&self, ctx: &egui::Context) {
        let Some(source) = Source::official() else { return };
        let (tx, wake) = (self.update_events.0.clone(), ctx.clone());
        let _ = thread::Builder::new().name("update-check".into()).spawn(move || {
            if let Ok(Some(release)) = source.check(update::CURRENT) {
                let _ = tx.send(UpdateEvent::Found(release));
                wake.request_repaint();
            }
        });
    }

    fn download_update(&mut self, ctx: &egui::Context) {
        let (Some(source), Some(u)) = (Source::official(), &mut self.update) else { return };
        u.stage = Stage::Downloading(0);
        let (tx, wake, release) = (self.update_events.0.clone(), ctx.clone(), u.release.clone());
        // 不用 tokio 的 runtime：關閉程式時會等它逾時。中途關閉只會留下還沒換上的檔案
        let spawned = thread::Builder::new().name("update".into()).spawn(move || {
            let send = |event| {
                let _ = tx.send(event);
                wake.request_repaint();
            };
            let result = std::env::current_exe()
                .map_err(|e| format!("找不到執行檔的位置：{e}"))
                .and_then(|exe| source.download(&release, &exe, |n| send(UpdateEvent::Progress(n))).map(|()| exe));
            send(result.map_or_else(UpdateEvent::Failed, UpdateEvent::Downloaded));
        });
        if let Err(e) = spawned {
            u.stage = Stage::Failed(format!("無法開始下載：{e}"));
        }
    }

    fn poll_update(&mut self) {
        while let Ok(event) = self.update_events.1.try_recv() {
            match (event, &mut self.update) {
                (UpdateEvent::Found(release), update) => *update = Some(Update { release, stage: Stage::Available, open: false }),
                (UpdateEvent::Progress(n), Some(u)) => u.stage = Stage::Downloading(n),
                // 在介面執行緒換檔，程式才不會在換到一半時結束
                (UpdateEvent::Downloaded(exe), Some(u)) => {
                    u.stage = update::swap(&exe).map_or_else(Stage::Failed, |()| Stage::Installed(exe));
                }
                (UpdateEvent::Failed(e), Some(u)) => u.stage = Stage::Failed(e),
                (_, None) => {}
            }
        }
    }

    fn save(&mut self) {
        if let Err(e) = self.store.save() {
            self.message = Some(e);
        }
    }

    /// 已刪除的連線，分頁不可再依 id 查詢設定：id 之後可能給了別的連線。
    fn detach_tabs(&mut self) {
        for tab in &mut self.tabs {
            let same = self.store.get(tab.conn.id).is_some_and(|c| c.host == tab.conn.host && c.port == tab.conn.port);
            if !same {
                tab.conn.id = 0;
            }
        }
    }

    fn remove(&mut self, ids: &BTreeSet<u64>) {
        for id in ids {
            self.store.remove(*id);
        }
        for tab in &mut self.tabs {
            if ids.contains(&tab.conn.id) {
                tab.conn.id = 0;
            }
        }
        self.selected.retain(|id| !ids.contains(id));
        self.recent.retain(|id| !ids.contains(id));
        self.save();
        self.save_recent();
    }

    fn save_recent(&mut self) {
        if let Err(e) = write_json(&self.recent_path, &self.recent) {
            self.message = Some(e);
        }
    }

    fn dialog_open(&self) -> bool {
        self.editor.is_some()
            || self.login.is_some()
            || self.export.is_some()
            || self.unlock.is_some()
            || self.batch.is_some()
            || self.restore.is_some()
            || self.delete.is_some()
            || self.check.is_some()
            || self.update.as_ref().is_some_and(|u| u.open)
            || self.message.is_some()
    }

    // ── 連線 ────────────────────────────────────────────────

    fn connect(&mut self, ctx: &egui::Context, conn: Connection, tab: Option<u64>) {
        if !conn.gateway.is_empty() {
            self.message = Some(format!(
                "「{}」設定了 RD 閘道（{}），目前版本尚未支援。\n若此主機可以直接連線，請編輯連線並移除閘道。",
                conn.name, conn.gateway
            ));
            return;
        }
        let password = match conn.password.as_deref().map(crypto::unprotect) {
            Some(Ok(p)) => Some(p),
            Some(Err(e)) => {
                self.message = Some(format!("{e}\n請重新輸入密碼。"));
                None
            }
            None => None,
        };
        match password {
            Some(p) if !conn.username.is_empty() => self.start(ctx, conn, p, tab),
            _ => {
                self.login = Some(Login {
                    username: conn.username.clone(),
                    conn,
                    tab,
                    password: String::new(),
                    remember: false,
                    focus: true,
                });
            }
        }
    }

    fn start(&mut self, ctx: &egui::Context, conn: Connection, password: String, tab: Option<u64>) {
        if conn.id != 0 && self.recent.first() != Some(&conn.id) {
            self.recent.retain(|id| *id != conn.id);
            self.recent.insert(0, conn.id);
            self.recent.truncate(MAX_RECENT);
            self.save_recent();
        }
        let (width, height, scale) = self.desktop(ctx, &conn);
        let params = Params {
            host: conn.host.clone(),
            port: conn.port,
            username: conn.username.clone(),
            password,
            width,
            height,
            scale,
            keyboard_layout: keyboard::layout(),
            clipboard: conn.clipboard,
            sound: conn.sound,
            admin: conn.admin,
            allow_no_nla: conn.allow_no_nla,
            accepted: None,
        };
        self.launch(ctx, conn, params, tab);
    }

    /// 連線時要求的寬、高與縮放百分比。
    fn desktop(&self, ctx: &egui::Context, conn: &Connection) -> (u16, u16, u32) {
        let (scale, magnify) = zoom(conn, ctx.pixels_per_point());
        let (width, height) = if conn.fit_window {
            valid_size(self.area.0 / magnify, self.area.1 / magnify)
        } else {
            valid_size(conn.width.into(), conn.height.into())
        };
        (width, height, scale)
    }

    /// 變更目前分頁的縮放比例並記住。連線不中斷，由 [`View`] 通知主機。
    fn rescale(&mut self, scale: u16, magnify: bool) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        (tab.conn.scale, tab.conn.magnify) = (scale, magnify);
        self.grab_focus = true;
        if let Some(saved) = self.store.get(tab.conn.id).cloned() {
            self.store.upsert(Connection { scale, magnify, ..saved });
            self.save();
        }
    }

    /// 主機無法在連線中改變比例時，以新的比例重新連線。
    fn relaunch(&mut self, ctx: &egui::Context, index: usize) {
        let tab = &mut self.tabs[index];
        // 先中斷舊連線，兩者才不會同時使用剪貼簿
        tab.session = None;
        let (key, conn, params) = (tab.key, tab.conn.clone(), tab.params.clone());
        let (width, height, scale) = self.desktop(ctx, &conn);
        // 等待期間可能已切換到其他分頁
        let active = self.active;
        self.launch(ctx, conn, Params { width, height, scale, ..params }, Some(key));
        self.active = active;
    }

    fn launch(&mut self, ctx: &egui::Context, conn: Connection, params: Params, tab: Option<u64>) {
        let wake = ctx.clone();
        let result = Session::start(self.runtime.handle(), params.clone(), Arc::clone(&self.trust), move || wake.request_repaint());
        let (status, session) = match result {
            Ok(s) => (Status::Connecting, Some(s)),
            Err(e) => (Status::Ended(format!("{e:#}")), None),
        };
        let index = tab.and_then(|k| self.tabs.iter().position(|t| t.key == k));
        let key = index.map_or(self.next_key, |i| self.tabs[i].key);
        let new = Tab { key, conn, params, status, session, view: View::default(), cert: None };
        match index {
            Some(i) => {
                self.tabs[i] = new;
                self.active = i;
            }
            None => {
                self.next_key += 1;
                self.tabs.push(new);
                self.active = self.tabs.len() - 1;
            }
        }
        self.grab_focus = true;
    }

    fn quick_connect(&mut self, ctx: &egui::Context) {
        match parse_address(&self.quick) {
            Ok((host, port)) => {
                let mut conn = Connection { host, port, ..Default::default() };
                match conn.normalize() {
                    Ok(()) => {
                        self.quick.clear();
                        self.connect(ctx, conn, None);
                    }
                    Err(e) => self.message = Some(e),
                }
            }
            Err(e) => self.message = Some(e),
        }
    }

    fn close_tab(&mut self, ctx: &egui::Context, index: usize) {
        self.tabs.remove(index);
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.grab_focus = true;
        if self.tabs.is_empty() && self.fullscreen {
            self.set_fullscreen(ctx, false);
        }
    }

    fn select(&mut self, index: usize) {
        self.active = index;
        self.grab_focus = true;
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        self.fullscreen = on;
        self.grab_focus = true;
        // 縮到最小後若由其他程式還原，winit 仍以為是最小化而不切換視窗樣式，先讓它更正狀態
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let mut relaunch = Vec::new();
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            let Some(session) = &tab.session else { continue };
            let (mut ended, mut cert) = (false, None);
            while let Ok(event) = session.events.try_recv() {
                match event {
                    Event::Connected => {
                        tab.status = Status::Connected;
                        tab.view.connected(((tab.params.width, tab.params.height), tab.params.scale));
                    }
                    Event::ResizeFallback => {
                        let (size, scale) = tab.view.sent();
                        if scale == tab.params.scale {
                            (tab.params.width, tab.params.height) = size;
                        } else {
                            relaunch.push(i);
                        }
                    }
                    Event::Reconnecting { attempt, max } => tab.status = Status::Reconnecting(attempt, max),
                    Event::Pointer(p) => tab.view.set_pointer(p),
                    Event::Certificate { server, fingerprint, reason, changed } => {
                        cert = Some(CertPrompt { server, fingerprint, reason, changed });
                    }
                    Event::Ended(reason) => {
                        tab.status = Status::Ended(reason.unwrap_or_else(|| "連線已結束".into()));
                        ended = true;
                    }
                }
            }
            if ended || cert.is_some() {
                tab.session = None;
                tab.cert = cert;
            }
        }
        for i in relaunch {
            // 已經結束的連線留給使用者決定要不要重新連線
            if self.tabs[i].session.is_some() {
                self.relaunch(ctx, i);
            }
        }
    }

    // ── 介面 ────────────────────────────────────────────────

    fn list(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("＋ 新增").clicked() {
                self.edit(Connection::default());
            }
            ui.menu_button("匯入／匯出", |ui| {
                if ui.button("匯入…").clicked() {
                    ui.close();
                    self.import();
                }
                if ui.button("匯出…").clicked() {
                    ui.close();
                    self.export = Some(Export {
                        group: None,
                        with_passwords: false,
                        passphrase: String::new(),
                        again: String::new(),
                        error: String::new(),
                    });
                }
                ui.separator();
                if ui.button("還原備份…").clicked() {
                    ui.close();
                    let backups = self.store.backups();
                    if backups.is_empty() {
                        self.message = Some("目前沒有備份。每次修改連線設定時會自動備份修改前的內容。".into());
                    } else {
                        self.restore = Some(RestoreDialog { backups, selected: 0 });
                    }
                }
            });
            if ui.selectable_label(self.multi, "多選").on_hover_text("選取多筆連線，一次編輯或刪除").clicked() {
                self.multi = !self.multi;
                self.selected.clear();
            }
        });
        let r = ui.add(TextEdit::singleline(&mut self.quick).hint_text("快速連線：主機[:連接埠]").desired_width(f32::INFINITY));
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !self.quick.trim().is_empty() {
            self.quick_connect(&ctx);
        }
        ui.add(TextEdit::singleline(&mut self.search).hint_text("搜尋").desired_width(f32::INFINITY));
        ui.separator();

        let needle = self.search.trim().to_lowercase();
        let mut groups: BTreeMap<&str, Vec<&Connection>> = BTreeMap::new();
        for c in self.store.connections.iter().filter(|c| c.matches(&needle)) {
            groups.entry(&c.group).or_default().push(c);
        }
        for items in groups.values_mut() {
            items.sort_by_key(|c| c.name.to_lowercase());
        }
        if self.multi {
            let visible: BTreeSet<u64> = groups.values().flatten().map(|c| c.id).collect();
            ui.horizontal(|ui| {
                let mut all = !visible.is_empty() && visible.is_subset(&self.selected);
                if ui.checkbox(&mut all, if needle.is_empty() { "全選" } else { "全選搜尋結果" }).clicked() {
                    set_selected(&mut self.selected, visible.iter().copied(), all);
                }
                ui.label(format!("已選 {} 筆", self.selected.len()));
            });
            ui.horizontal(|ui| {
                let any = !self.selected.is_empty();
                if ui.add_enabled(any, egui::Button::new("編輯…")).clicked() {
                    self.batch = Some(BatchDialog::default());
                }
                if ui.add_enabled(any, egui::Button::new("刪除…")).clicked() {
                    self.delete = Some(self.selected.clone());
                }
            });
            ui.separator();
        }
        let mut action = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if groups.is_empty() {
                ui.weak(if needle.is_empty() { "尚無連線，請按「新增」。" } else { "沒有符合的連線。" });
            }
            // 搜尋與多選時只顯示群組，避免同一筆連線重複出現
            if needle.is_empty() && !self.multi {
                let mut favorites: Vec<_> = self.store.connections.iter().filter(|c| c.favorite).collect();
                favorites.sort_by_key(|c| c.name.to_lowercase());
                let recent: Vec<_> = self.recent.iter().filter_map(|id| self.store.get(*id)).collect();
                for (title, items) in [("★ 我的最愛", favorites), ("最近使用", recent)] {
                    if !items.is_empty() {
                        egui::CollapsingHeader::new(title).id_salt(("section", title)).default_open(true).show(ui, |ui| {
                            for c in items {
                                connection_row(ui, c, &mut action);
                            }
                        });
                    }
                }
                if self.store.connections.iter().any(|c| c.favorite) || !self.recent.is_empty() {
                    ui.separator();
                }
            }
            for (group, items) in groups {
                let title = if group.is_empty() { "未分組" } else { group };
                egui::CollapsingHeader::new(title).id_salt(("group", group)).default_open(true).show(ui, |ui| {
                    if self.multi {
                        let mut all = items.iter().all(|c| self.selected.contains(&c.id));
                        if ui.checkbox(&mut all, RichText::new("整個群組").weak()).clicked() {
                            set_selected(&mut self.selected, items.iter().map(|c| c.id), all);
                        }
                        for c in items {
                            let mut on = self.selected.contains(&c.id);
                            if ui.checkbox(&mut on, &c.name).on_hover_text(summary(c)).clicked() {
                                set_selected(&mut self.selected, [c.id], on);
                            }
                        }
                    } else {
                        for c in items {
                            connection_row(ui, c, &mut action);
                        }
                    }
                });
            }
        });
        match action {
            Some(Action::Connect(id)) => {
                if let Some(c) = self.store.get(id).cloned() {
                    self.connect(&ctx, c, None);
                }
            }
            Some(Action::Edit(c)) => self.edit(c),
            Some(Action::Delete(id)) => self.delete = Some(BTreeSet::from([id])),
            Some(Action::Check(id)) => {
                if let Some(c) = self.store.get(id) {
                    self.check = Some(CheckDialog::for_connection(&ctx, c));
                }
            }
            Some(Action::Favorite(id)) => {
                if let Some(mut c) = self.store.get(id).cloned() {
                    c.favorite = !c.favorite;
                    self.store.upsert(c);
                    self.save();
                }
            }
            None => {}
        }
    }

    fn import(&mut self) {
        let Some(paths) = rfd::FileDialog::new().add_filter("連線檔（.rdp、.json、.rdptabs）", &["rdp", "json", share::EXTENSION]).pick_files() else { return };
        let (mut added, mut skipped, mut errors) = (0, 0, String::new());
        let mut files = Vec::new();
        for p in paths {
            if let Ok(data) = fs::read(&p)
                && share::is_encrypted(&data)
            {
                files.push((p.file_name().unwrap_or_default().to_string_lossy().into_owned(), data));
                continue;
            }
            let result = if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) {
                self.store.import_json(&p)
            } else {
                let name = p.file_stem().unwrap_or_default().to_string_lossy();
                fs::read(&p).map_err(|e| e.to_string()).and_then(|b| rdpfile::parse(&b, &name)).map(|c| self.store.merge(vec![c]))
            };
            match result {
                Ok((a, s)) => (added, skipped) = (added + a, skipped + s),
                Err(e) => errors += &format!("\n{}：{e}", p.display()),
            }
        }
        let only_encrypted = added + skipped == 0 && errors.is_empty() && !files.is_empty();
        if !files.is_empty() {
            self.unlock = Some(Unlock { files, passphrase: String::new(), replace: false, focus: true, error: String::new() });
        }
        if !only_encrypted {
            self.message = Some(format!("已匯入 {added} 筆，略過 {skipped} 筆重複或無效的項目。{errors}"));
        }
        if added > 0 && let Err(e) = self.store.save() {
            self.message = Some(e);
        }
    }

    /// 畫清單鈕、分頁與工具鈕，回傳分頁左右兩側空白處的水平範圍。
    fn tab_bar(&mut self, ui: &mut egui::Ui) -> [egui::Rangef; 2] {
        let ctx = ui.ctx().clone();
        let (mut select, mut close, mut rescale) = (None, None, None);
        let mut blank = [egui::Rangef::NOTHING; 2];
        // 全螢幕時沒有視窗按鈕，也不能拖曳
        let (buttons, drag) = if self.fullscreen { (0.0, 0.0) } else { (3.0 * WINDOW_BUTTON, DRAG_WIDTH) };
        ui.horizontal(|ui| {
            ui.set_min_height(TAB_HEIGHT);
            if ui.selectable_label(self.show_list, "清單").on_hover_text("顯示或隱藏連線清單").clicked() {
                self.show_list = !self.show_list;
            }
            if ui.button("連線測試…").on_hover_text("測試這台電腦連不連得到某個主機的連接埠").clicked() {
                self.check = Some(CheckDialog::new(String::new(), CHECK_KINDS[0].1.into()));
            }
            if let Some(u) = &mut self.update {
                let text = match u.stage {
                    Stage::Available | Stage::Failed(_) => "有新版本".to_owned(),
                    Stage::Downloading(n) => format!("下載中 {}%", n * 100 / u.release.size.max(1)),
                    Stage::Installed(_) => "重新啟動以更新".to_owned(),
                };
                let text = RichText::new(text).color(ui.visuals().hyperlink_color);
                if ui.button(text).on_hover_text(format!("更新到 {}", u.release.version)).clicked() {
                    u.open = true;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(buttons);
                let text = if self.fullscreen { "離開全螢幕" } else { "全螢幕" };
                if ui.button(text).on_hover_text("Ctrl+Alt+Enter").clicked() {
                    self.set_fullscreen(&ctx, !self.fullscreen);
                }
                if let Some(tab) = self.tabs.get_mut(self.active)
                    && matches!(tab.status, Status::Connected)
                    && let Some(session) = &mut tab.session
                {
                    if ui.button("Win").on_hover_text("送出 Windows 鍵").clicked() {
                        session.windows_key();
                        self.grab_focus = true;
                    }
                    if ui.button("Ctrl+Alt+Del").on_hover_text("快速鍵：Ctrl+Alt+End").clicked() {
                        session.ctrl_alt_del();
                        self.grab_focus = true;
                    }
                    let text = match tab.conn.scale {
                        0 => "縮放".to_owned(),
                        // 視窗太窄時把空間留給分頁與拖曳視窗的空白處
                        s if ui.available_width() < MIN_TABS_WIDTH => format!("{s}%"),
                        s => format!("縮放 {s}%"),
                    };
                    let menu = ui.menu_button(text, |ui| {
                        let (mut scale, mut magnify) = (tab.conn.scale, tab.conn.magnify);
                        for s in std::iter::once(0).chain(SCALES) {
                            ui.radio_value(&mut scale, s, scale_text(&ctx, s));
                        }
                        ui.separator();
                        ui.add_enabled(scale != 0, egui::Checkbox::new(&mut magnify, MAGNIFY)).on_hover_text(MAGNIFY_HINT);
                        ui.weak("連線不會中斷；主機不支援時會自動重新連線。");
                        if (scale, magnify) != (tab.conn.scale, tab.conn.magnify) {
                            rescale = Some((scale, magnify));
                            ui.close();
                        }
                    });
                    menu.response.on_hover_text("放大或縮小遠端的文字");
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let area = ui.max_rect();
                    // 分頁從遠端畫面的左緣開始，不蓋在清單上方
                    let left = if self.show_list && !self.fullscreen { self.list_right } else { 0.0 };
                    let gap = (left - area.left()).min(area.width() - drag - MIN_TABS_WIDTH).max(0.0);
                    ui.add_space(gap);
                    let tabs = egui::ScrollArea::horizontal().max_width((ui.available_width() - drag).max(0.0)).show(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        for (i, tab) in self.tabs.iter().enumerate() {
                            let (color, state) = match tab.status {
                                Status::Connected => (GREEN, "已連線"),
                                Status::Connecting | Status::Reconnecting(..) => (AMBER, "連線中"),
                                Status::Ended(_) => (RED, "已中斷"),
                            };
                            let (r, x) = ui.push_id(tab.key, |ui| tab_button(ui, &tab.conn.name, color, i == self.active)).inner;
                            if r.clicked() {
                                select = Some(i);
                            }
                            if x.clicked() || r.middle_clicked() {
                                close = Some(i);
                            }
                            r.on_hover_text(format!("{}\n{}:{}　{state}", tab.conn.name, tab.conn.host, tab.conn.port));
                            x.on_hover_text("中斷並關閉分頁");
                        }
                    });
                    let end = tabs.inner_rect.left() + tabs.content_size.x.min(tabs.inner_rect.width());
                    blank = [egui::Rangef::new(area.left(), area.left() + gap), egui::Rangef::new(end, area.right())];
                });
            });
        });
        if let Some((scale, magnify)) = rescale {
            self.rescale(scale, magnify);
        }
        if let Some(i) = select {
            self.select(i);
        }
        if let Some(i) = close {
            self.close_tab(&ctx, i);
        }
        blank
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let ppp = ctx.pixels_per_point();
        let area = ui.available_size();
        self.area = (area.x * ppp, area.y * ppp);
        let enabled = !self.dialog_open();
        let grab = std::mem::take(&mut self.grab_focus) && !ctx.text_edit_focused();
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            if i != self.active && let Some(s) = &mut tab.session {
                tab.view.blur(s);
            }
        }
        let mut reconnect = None;
        let mut close = false;
        let mut shortcut = None;
        let Some(tab) = self.tabs.get_mut(self.active) else {
            keyboard::set_capture(false);
            ui.centered_and_justified(|ui| {
                ui.weak("雙擊左側的連線，或在快速連線輸入主機。");
            });
            return;
        };
        let key = tab.key;
        if tab.cert.is_some() {
            keyboard::set_capture(false);
            // 確認完畢後讓遠端畫面取得焦點
            self.grab_focus = true;
            if cert_prompt(ui, tab, &self.trust, &mut self.message) {
                let (conn, params) = (tab.conn.clone(), tab.params.clone());
                self.launch(&ctx, conn, params, Some(key));
            }
            return;
        }
        match (&tab.status, &mut tab.session) {
            (Status::Connected, Some(session)) => {
                shortcut = ui
                    .push_id(key, |ui| tab.view.show(ui, session, &tab.conn, grab, enabled))
                    .inner;
                // 第一張畫面到達前無法取得焦點，留待下一次
                self.grab_focus |= grab && !tab.view.ready();
            }
            (status, _) => {
                keyboard::set_capture(false);
                self.grab_focus = true;
                ui.vertical_centered(|ui| {
                    ui.add_space(area.y * 0.3);
                    match status {
                        Status::Ended(reason) => {
                            ui.heading("連線已中斷");
                            ui.add_space(8.0);
                            ui.label(reason);
                            ui.add_space(12.0);
                            if ui.button("重新連線").clicked() {
                                reconnect = Some((tab.conn.clone(), false));
                            }
                            if ui.button("使用其他帳號或密碼…").clicked() {
                                reconnect = Some((tab.conn.clone(), true));
                            }
                            if ui.button("連線測試…").on_hover_text("測試這台電腦連不連得到主機的連接埠").clicked() {
                                // 與重新連線相同，使用清單中的最新設定
                                let c = self.store.get(tab.conn.id).unwrap_or(&tab.conn);
                                self.check = Some(CheckDialog::for_connection(&ctx, c));
                            }
                            close = ui.button("關閉分頁").clicked();
                        }
                        Status::Reconnecting(n, max) => {
                            ui.spinner();
                            ui.label(format!("連線中斷，正在重新連線（{n}/{max}）…"));
                        }
                        _ => {
                            ui.spinner();
                            ui.label(format!("正在連線到 {}:{}…", tab.conn.host, tab.conn.port));
                            close = ui.button("取消").clicked();
                        }
                    }
                });
            }
        }
        if let Some((mut conn, ask)) = reconnect {
            // 使用清單中的最新設定
            if let Some(c) = self.store.get(conn.id) {
                conn = c.clone();
            }
            if ask {
                conn.password = None;
            }
            self.connect(&ctx, conn, Some(key));
        }
        if close {
            self.close_tab(&ctx, self.active);
        }
        let n = self.tabs.len();
        match shortcut {
            Some(Shortcut::ToggleFullscreen) => self.set_fullscreen(&ctx, !self.fullscreen),
            Some(Shortcut::NextTab) => self.select((self.active + 1) % n),
            Some(Shortcut::PreviousTab) => self.select((self.active + n - 1) % n),
            None => {}
        }
    }

    fn edit(&mut self, conn: Connection) {
        self.editor = Some(Editor {
            port: conn.port.to_string(),
            conn,
            password: String::new(),
            clear_password: false,
            error: String::new(),
        });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(text) = &self.message {
            let r = Modal::new(egui::Id::unique("message")).show(ctx, |ui| {
                ui.set_max_width(460.0);
                ui.label(text);
                ui.add_space(8.0);
                ui.button("確定").clicked()
            });
            if r.inner || r.should_close() {
                self.message = None;
            }
            return;
        }
        if let Some(ids) = &self.delete {
            let r = Modal::new(egui::Id::unique("delete")).show(ctx, |ui| {
                ui.set_max_width(400.0);
                ui.label(format!("確定要刪除這 {} 筆連線？", ids.len()));
                name_list(ui, &self.store, ids);
                ui.weak("刪除前的設定會自動備份，可從「匯入／匯出」→「還原備份」復原。");
                ui.add_space(8.0);
                ui.horizontal(|ui| (ui.button("刪除").clicked(), ui.button("取消").clicked())).inner
            });
            if r.inner.0 {
                let ids = self.delete.take().unwrap_or_default();
                self.remove(&ids);
            } else if r.inner.1 || r.should_close() {
                self.delete = None;
            }
            return;
        }
        self.batch_dialog(ctx);
        self.restore_dialog(ctx);
        self.editor_dialog(ctx);
        self.login_dialog(ctx);
        self.export_dialog(ctx);
        self.unlock_dialog(ctx);
        self.check_dialog(ctx);
        self.update_dialog(ctx);
    }

    fn update_dialog(&mut self, ctx: &egui::Context) {
        let live = self.tabs.iter().filter(|t| t.session.is_some()).count();
        let Some(u) = self.update.as_mut().filter(|u| u.open) else { return };
        let r = Modal::new(egui::Id::unique("update")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading(format!("RDP Tabs {}", u.release.version));
            ui.weak(format!("目前的版本是 {}。", update::CURRENT));
            if !u.release.notes.is_empty() {
                ui.add_space(6.0);
                egui::ScrollArea::vertical().max_height(220.0).auto_shrink([false, true]).show(ui, |ui| ui.label(&u.release.notes));
            }
            ui.add_space(6.0);
            let megabytes = |n: u64| n as f64 / f64::from(1 << 20);
            let size = megabytes(u.release.size);
            let action = match &u.stage {
                Stage::Available => {
                    ui.label(format!("下載大小 {size:.0} MB。下載時可以繼續使用，重新啟動後才會換成新版。"));
                    Some("下載並更新")
                }
                Stage::Downloading(n) => {
                    ui.add(egui::ProgressBar::new(*n as f32 / u.release.size.max(1) as f32).text(format!("{:.0}／{size:.0} MB", megabytes(*n))));
                    None
                }
                Stage::Installed(_) => {
                    ui.label("新版已經準備好，重新啟動後生效。");
                    if live > 0 {
                        ui.colored_label(AMBER, format!("重新啟動會中斷 {live} 個連線中的分頁，遠端的程式不會關閉。"));
                    }
                    Some("重新啟動 RDP Tabs")
                }
                Stage::Failed(e) => {
                    ui.colored_label(RED, e);
                    Some("再試一次")
                }
            };
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let go = action.is_some_and(|text| ui.button(text).clicked());
                if matches!(u.stage, Stage::Failed(_)) && ui.button("開啟下載頁").on_hover_text("自行下載執行檔，再取代目前的檔案").clicked() {
                    update::open_download_page();
                }
                (go, ui.button(if action.is_some() { "稍後" } else { "在背景下載" }).clicked())
            })
            .inner
        });
        if r.inner.0 {
            if let Stage::Installed(exe) = &u.stage {
                match Command::new(exe).spawn() {
                    Ok(_) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                    Err(e) => self.message = Some(format!("無法啟動新版：{e}。請關閉程式後自行開啟。")),
                }
            } else {
                self.download_update(ctx);
            }
        } else if r.inner.1 || (!r.backdrop_response.clicked() && r.should_close()) {
            u.open = false;
        }
    }

    fn batch_dialog(&mut self, ctx: &egui::Context) {
        let Some(b) = &mut self.batch else { return };
        let r = Modal::new(egui::Id::unique("batch")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.heading(format!("批次編輯 {} 筆連線", self.selected.len()));
            name_list(ui, &self.store, &self.selected);
            ui.add_space(6.0);
            egui::Grid::new("batch").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                ui.checkbox(&mut b.set_group, "群組");
                ui.add_enabled_ui(b.set_group, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(TextEdit::singleline(&mut b.group).hint_text("留空為未分組").desired_width(230.0));
                        ui.menu_button("選擇", |ui| {
                            let groups: BTreeSet<&str> = self.store.connections.iter().map(|c| c.group.as_str()).filter(|g| !g.is_empty()).collect();
                            egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                                for g in groups {
                                    if ui.button(g).clicked() {
                                        b.group = g.to_owned();
                                        ui.close();
                                    }
                                }
                            });
                        });
                    });
                });
                ui.end_row();
                ui.checkbox(&mut b.set_username, "帳號");
                ui.add_enabled(b.set_username, TextEdit::singleline(&mut b.username).hint_text("留空則連線時詢問").desired_width(300.0));
                ui.end_row();
                ui.label("密碼");
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut b.password_edit, PasswordEdit::Keep, "不變更");
                        ui.selectable_value(&mut b.password_edit, PasswordEdit::Set, "改為");
                        ui.selectable_value(&mut b.password_edit, PasswordEdit::Clear, "清除");
                    });
                    if b.password_edit == PasswordEdit::Set {
                        ui.add(TextEdit::singleline(&mut b.password).password(true).hint_text("新密碼").desired_width(300.0));
                    }
                });
                ui.end_row();
                ui.label("縮放比例");
                egui::ComboBox::from_id_salt("scale").selected_text(b.scale.map_or("不變更".into(), |s| scale_text(ctx, s))).show_ui(ui, |ui| {
                    ui.selectable_value(&mut b.scale, None, "不變更");
                    for s in std::iter::once(0).chain(SCALES) {
                        ui.selectable_value(&mut b.scale, Some(s), scale_text(ctx, s));
                    }
                });
                ui.end_row();
                for (label, value) in [
                    (MAGNIFY, &mut b.magnify),
                    ("解析度跟隨視窗", &mut b.fit_window),
                    ("共用剪貼簿", &mut b.clipboard),
                    ("在本機播放聲音", &mut b.sound),
                    ("/admin", &mut b.admin),
                ] {
                    ui.label(label);
                    ui.horizontal(|ui| {
                        ui.selectable_value(value, None, "不變更");
                        ui.selectable_value(value, Some(true), "開啟");
                        ui.selectable_value(value, Some(false), "關閉");
                    });
                    ui.end_row();
                }
            });
            ui.weak("只修改這裡的設定，不會變更主機上的帳號或密碼。");
            if !b.error.is_empty() {
                ui.colored_label(RED, &b.error);
            }
            ui.add_space(6.0);
            let changes = b.set_group
                || b.set_username
                || b.password_edit != PasswordEdit::Keep
                || b.scale.is_some()
                || [b.fit_window, b.magnify, b.clipboard, b.sound, b.admin].iter().any(Option::is_some);
            ui.horizontal(|ui| (ui.add_enabled(changes, egui::Button::new("套用")).clicked(), ui.button("取消").clicked())).inner
        });
        if r.inner.0 {
            let password = match b.password_edit {
                PasswordEdit::Keep => Ok(None),
                PasswordEdit::Clear => Ok(Some(None)),
                PasswordEdit::Set if b.password.is_empty() => Err("請輸入新密碼".to_owned()),
                PasswordEdit::Set => crypto::protect(&b.password).map(|p| Some(Some(p))),
            };
            let result = password.and_then(|password| {
                let edit = Batch {
                    group: b.set_group.then(|| b.group.clone()),
                    username: b.set_username.then(|| b.username.clone()),
                    password,
                    fit_window: b.fit_window,
                    scale: b.scale,
                    magnify: b.magnify,
                    clipboard: b.clipboard,
                    sound: b.sound,
                    admin: b.admin,
                };
                self.store.batch(&self.selected, &edit)
            });
            match result {
                Ok(n) => {
                    self.batch = None;
                    self.message = Some(format!("已修改 {n} 筆連線。"));
                    self.save();
                }
                Err(e) => b.error = e,
            }
        } else if r.inner.1 || (!r.backdrop_response.clicked() && r.should_close()) {
            self.batch = None;
        }
    }

    fn restore_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.restore else { return };
        let r = Modal::new(egui::Id::unique("restore")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("還原備份");
            ui.weak(format!("選擇要回復到哪個時間的內容。目前有 {} 筆連線。", self.store.connections.len()));
            ui.add_space(6.0);
            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                for (i, (_, time, count)) in d.backups.iter().enumerate() {
                    ui.radio_value(&mut d.selected, i, format!("{time}　{count} 筆"));
                }
            });
            ui.add_space(6.0);
            ui.weak("整份連線清單都會換成備份的內容。目前的內容會先備份，還原後仍可換回來。");
            ui.add_space(6.0);
            ui.horizontal(|ui| (ui.button("還原").clicked(), ui.button("取消").clicked())).inner
        });
        if r.inner.0 {
            let Some((path, time, _)) = self.restore.take().and_then(|d| d.backups.into_iter().nth(d.selected)) else { return };
            self.message = Some(match self.store.restore(&path) {
                Ok(()) => format!("已還原到 {time} 的內容，共 {} 筆連線。", self.store.connections.len()),
                Err(e) => e,
            });
            self.detach_tabs();
            self.selected.clear();
        } else if r.inner.1 || (!r.backdrop_response.clicked() && r.should_close()) {
            self.restore = None;
        }
    }

    fn export_dialog(&mut self, ctx: &egui::Context) {
        let Some(x) = &mut self.export else { return };
        let mut groups: Vec<&str> = self.store.connections.iter().map(|c| c.group.as_str()).collect();
        groups.sort_unstable();
        groups.dedup();
        let label = |g: Option<&str>| match g {
            None => "全部連線".to_owned(),
            Some("") => "未分組".to_owned(),
            Some(g) => g.to_owned(),
        };
        let r = Modal::new(egui::Id::unique("export")).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.heading("匯出連線");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("範圍");
                egui::ComboBox::from_id_salt("export-group").selected_text(label(x.group.as_deref())).show_ui(ui, |ui| {
                    ui.selectable_value(&mut x.group, None, label(None));
                    for g in groups {
                        ui.selectable_value(&mut x.group, Some(g.to_owned()), label(Some(g)));
                    }
                });
            });
            let count = self.store.in_group(x.group.as_deref()).count();
            let saved = self.store.in_group(x.group.as_deref()).filter(|c| c.password.is_some()).count();
            ui.weak(format!("共 {count} 筆，其中 {saved} 筆有儲存密碼"));
            ui.add_space(6.0);
            ui.checkbox(&mut x.with_passwords, "包含密碼（整個檔案以分享密碼加密）");
            if x.with_passwords {
                let hint = format!("分享密碼（至少 {} 個字元）", share::MIN_PASSPHRASE);
                ui.add(TextEdit::singleline(&mut x.passphrase).password(true).hint_text(hint).desired_width(f32::INFINITY));
                ui.add(TextEdit::singleline(&mut x.again).password(true).hint_text("再輸入一次").desired_width(f32::INFINITY));
                ui.weak("請將檔案與分享密碼分開傳送。取得兩者的人就能取得主機密碼，之後無法收回，只能到主機上更改密碼。");
            } else {
                ui.weak("匯出 JSON，不含密碼，也不加密。");
            }
            if !x.error.is_empty() {
                ui.colored_label(RED, &x.error);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| (ui.add_enabled(count > 0, egui::Button::new("匯出…")).clicked(), ui.button("取消").clicked())).inner
        });
        if r.inner.0 {
            if x.with_passwords {
                if x.passphrase.chars().count() < share::MIN_PASSPHRASE {
                    x.error = format!("分享密碼至少需要 {} 個字元", share::MIN_PASSPHRASE);
                    return;
                }
                if x.passphrase != x.again {
                    x.error = "兩次輸入的分享密碼不同".into();
                    return;
                }
            }
            x.error.clear();
            let ext = if x.with_passwords { share::EXTENSION } else { "json" };
            let picked = rfd::FileDialog::new().add_filter("連線檔", &[ext]).set_file_name(format!("rdp-tabs.{ext}")).save_file();
            let Some(path) = picked else { return };
            let group = x.group.as_deref();
            let result = if x.with_passwords {
                self.store.export_encrypted(&path, group, &x.passphrase)
            } else {
                self.store.export(&path, group).map(|()| Vec::new())
            };
            match result {
                Ok(failed) => {
                    let mut text = format!("已匯出到 {}", path.display());
                    if !failed.is_empty() {
                        text += &format!("\n\n下列連線儲存的密碼無法解開，匯出檔中沒有它們的密碼：\n{}", failed.join("、"));
                    }
                    self.export = None;
                    self.message = Some(text);
                }
                Err(e) => x.error = e,
            }
        } else if r.inner.1 || (!r.backdrop_response.clicked() && r.should_close()) {
            self.export = None;
        }
    }

    fn unlock_dialog(&mut self, ctx: &egui::Context) {
        let Some(u) = &mut self.unlock else { return };
        let r = Modal::new(egui::Id::unique("unlock")).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.heading("匯入加密的連線檔");
            for (name, _) in &u.files {
                ui.weak(name);
            }
            ui.add_space(6.0);
            let pass = ui.add(TextEdit::singleline(&mut u.passphrase).password(true).hint_text("分享密碼").desired_width(f32::INFINITY));
            if std::mem::take(&mut u.focus) {
                pass.request_focus();
            }
            ui.checkbox(&mut u.replace, "已有相同連線時，以檔案中的密碼取代");
            if !u.error.is_empty() {
                ui.colored_label(RED, &u.error);
            }
            ui.add_space(6.0);
            let enter = pass.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let ready = !u.passphrase.is_empty();
            ui.horizontal(|ui| {
                let ok = ui.add_enabled(ready, egui::Button::new("匯入")).clicked();
                (ok || (enter && ready), ui.button("取消").clicked())
            })
            .inner
        });
        if r.inner.0 {
            let (mut total, mut errors) = (Imported::default(), Vec::new());
            // 解不開的檔案留在對話框，讓使用者改用其他分享密碼
            u.files.retain(|(name, data)| match self.store.import_encrypted(data, &u.passphrase, u.replace) {
                Ok(n) => {
                    total.added += n.added;
                    total.updated += n.updated;
                    total.skipped += n.skipped;
                    false
                }
                Err(e) => {
                    errors.push(format!("{name}：{e}"));
                    true
                }
            });
            u.error = errors.join("\n");
            u.focus = true;
            if u.files.is_empty() {
                self.unlock = None;
            }
            if total != Imported::default() {
                let Imported { added, updated, skipped } = total;
                self.message = Some(format!("已匯入 {added} 筆，更新 {updated} 筆的密碼，略過 {skipped} 筆重複或無效的項目。"));
                if added + updated > 0 {
                    self.save();
                }
            } else if self.unlock.is_none() {
                self.message = Some("檔案中沒有連線。".into());
            }
        } else if r.inner.1 || (!r.backdrop_response.clicked() && r.should_close()) {
            self.unlock = None;
        }
    }

    fn check_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.check else { return };
        if let Some((host, port, rx)) = &d.running
            && let Ok(result) = rx.try_recv()
        {
            d.outcome = Some(check_outcome(&result));
            self.checks.insert(0, CheckRecord { title: format!("{}　{host}　連接埠 {port}", backup::now()), result });
            d.running = None;
        }
        let r = Modal::new(egui::Id::unique("check")).show(ctx, |ui| {
            ui.set_width(480.0);
            ui.heading("連線測試");
            ui.weak("從這台電腦測試連不連得到主機的連接埠，不會登入。");
            ui.add_space(6.0);
            let mut enter = false;
            egui::Grid::new("check").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                ui.label("類型");
                ui.horizontal(|ui| {
                    let mut known = false;
                    for (name, port) in CHECK_KINDS {
                        let on = d.port.trim() == port;
                        known |= on;
                        if ui.radio(on, name).clicked() {
                            d.port = port.into();
                        }
                    }
                    if ui.radio(!known, "其它").clicked() && known {
                        d.port.clear();
                    }
                });
                ui.end_row();
                ui.label("主機");
                let host = ui.add(TextEdit::singleline(&mut d.host).hint_text("主機名稱或 IP，可加 :連接埠").desired_width(380.0));
                if std::mem::take(&mut d.focus) {
                    host.request_focus();
                }
                ui.end_row();
                ui.label("連接埠");
                let port = ui.add(TextEdit::singleline(&mut d.port).desired_width(70.0));
                ui.end_row();
                enter = (host.lost_focus() || port.lost_focus()) && ui.input(|i| i.key_pressed(Key::Enter));
            });
            ui.add_space(6.0);
            if d.running.is_some() {
                ui.horizontal(|ui| (ui.spinner(), ui.label("測試中…")));
            } else if !d.error.is_empty() {
                ui.colored_label(RED, &d.error);
            } else if let Some((text, color)) = &d.outcome {
                ui.label(RichText::new(text).heading().strong().color(*color));
            }
            if let Some((host, gateway)) = &d.gateway
                && d.host.trim() == host
            {
                ui.colored_label(AMBER, format!("這筆連線設定了 RD 閘道（{gateway}）。這裡測的是直接連線，不代表經由閘道的結果。"));
            }
            if !self.checks.is_empty() {
                ui.separator();
                egui::ScrollArea::vertical().max_height(220.0).auto_shrink([false, true]).show(ui, |ui| {
                    for record in &self.checks {
                        check_record(ui, record);
                    }
                });
            }
            ui.add_space(6.0);
            let idle = d.running.is_none();
            ui.horizontal(|ui| {
                let ok = ui.add_enabled(idle, egui::Button::new("測試")).clicked();
                (ok || (enter && idle), ui.button("關閉").clicked())
            })
            .inner
        });
        if r.inner.0 {
            d.start(ctx);
        } else if r.inner.1 || (!r.backdrop_response.clicked() && r.should_close()) {
            self.check = None;
        }
    }

    fn editor_dialog(&mut self, ctx: &egui::Context) {
        let Some(e) = &mut self.editor else { return };
        let r = Modal::new(egui::Id::unique("editor")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.heading(if e.conn.id == 0 { "新增連線" } else { "編輯連線" });
            ui.add_space(6.0);
            egui::Grid::new("editor").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                let c = &mut e.conn;
                let row = |ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str| {
                    ui.label(label);
                    ui.add(TextEdit::singleline(value).hint_text(hint).desired_width(320.0));
                    ui.end_row();
                };
                row(ui, "名稱", &mut c.name, "留空則使用主機名稱");
                row(ui, "群組", &mut c.group, "");
                row(ui, "主機", &mut c.host, "主機名稱或 IP");
                row(ui, "連接埠", &mut e.port, "3389");
                row(ui, "帳號", &mut c.username, r"使用者、網域\使用者 或 user@domain");
                if !c.gateway.is_empty() {
                    row(ui, "RD 閘道", &mut c.gateway, "尚未支援");
                }
                ui.label("密碼");
                ui.vertical(|ui| {
                    let hint = if c.password.is_some() { "已儲存，留空則不變更" } else { "留空則每次詢問" };
                    ui.add(TextEdit::singleline(&mut e.password).password(true).hint_text(hint).desired_width(320.0));
                    if c.password.is_some() {
                        ui.checkbox(&mut e.clear_password, "清除已儲存的密碼");
                    }
                });
                ui.end_row();
                ui.label("解析度");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut c.fit_window, "跟隨視窗");
                    ui.add_enabled_ui(!c.fit_window, |ui| {
                        ui.add(egui::DragValue::new(&mut c.width).range(200..=8192));
                        ui.label("×");
                        ui.add(egui::DragValue::new(&mut c.height).range(200..=8192));
                    });
                });
                ui.end_row();
                ui.label("縮放比例");
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("scale").selected_text(scale_text(ctx, c.scale)).show_ui(ui, |ui| {
                        for s in std::iter::once(0).chain(SCALES) {
                            ui.selectable_value(&mut c.scale, s, scale_text(ctx, s));
                        }
                    });
                    ui.add_enabled(c.scale != 0, egui::Checkbox::new(&mut c.magnify, MAGNIFY)).on_hover_text(MAGNIFY_HINT);
                });
                ui.end_row();
                ui.label("選項");
                ui.vertical(|ui| {
                    ui.checkbox(&mut c.clipboard, "共用剪貼簿（文字、圖片與檔案）");
                    ui.checkbox(&mut c.sound, "在本機播放聲音");
                    ui.checkbox(&mut c.admin, "系統管理工作階段（/admin）");
                    ui.checkbox(&mut c.allow_no_nla, "允許不支援 NLA 的主機（較不安全）");
                });
                ui.end_row();
                ui.label("備註");
                ui.add(TextEdit::multiline(&mut c.notes).desired_rows(2).desired_width(320.0));
                ui.end_row();
            });
            if !e.error.is_empty() {
                ui.colored_label(RED, &e.error);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| (ui.button("儲存").clicked(), ui.button("取消").clicked())).inner
        });
        if r.inner.0 {
            match finish_edit(e) {
                Ok(conn) => {
                    self.store.upsert(conn);
                    self.editor = None;
                    self.save();
                }
                Err(err) => e.error = err,
            }
        } else if r.inner.1 || (!r.backdrop_response.clicked() && r.should_close()) {
            self.editor = None;
        }
    }

    fn login_dialog(&mut self, ctx: &egui::Context) {
        let Some(l) = &mut self.login else { return };
        let r = Modal::new(egui::Id::unique("login")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.heading(format!("登入 {}", l.conn.name));
            ui.weak(format!("{}:{}", l.conn.host, l.conn.port));
            ui.add_space(6.0);
            let user = ui.add(TextEdit::singleline(&mut l.username).hint_text(r"帳號（可用 網域\使用者）").desired_width(f32::INFINITY));
            let pass = ui.add(TextEdit::singleline(&mut l.password).password(true).hint_text("密碼").desired_width(f32::INFINITY));
            if std::mem::take(&mut l.focus) {
                if l.username.is_empty() { user.request_focus() } else { pass.request_focus() }
            }
            if l.conn.id != 0 {
                ui.checkbox(&mut l.remember, "記住帳號與密碼（以 Windows DPAPI 加密）");
            }
            ui.add_space(6.0);
            let enter = pass.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let ready = !l.username.trim().is_empty();
            ui.horizontal(|ui| {
                let ok = ui.add_enabled(ready, egui::Button::new("連線")).clicked();
                (ok || (enter && ready), ui.button("取消").clicked())
            })
            .inner
        });
        if r.inner.0 {
            let Some(mut l) = self.login.take() else { return };
            l.conn.username = l.username.trim().to_owned();
            if l.remember {
                match crypto::protect(&l.password) {
                    Ok(p) => {
                        l.conn.password = Some(p);
                        self.store.upsert(l.conn.clone());
                        self.save();
                    }
                    Err(e) => self.message = Some(e),
                }
            }
            self.start(ctx, l.conn, l.password, l.tab);
        } else if r.inner.1 || (!r.backdrop_response.clicked() && r.should_close()) {
            self.login = None;
        }
    }
}

impl CheckDialog {
    fn new(host: String, port: String) -> Self {
        Self { host, port, gateway: None, focus: true, error: String::new(), running: None, outcome: None }
    }

    /// 帶入連線的主機並立即測試。
    fn for_connection(ctx: &egui::Context, c: &Connection) -> Self {
        let mut d = Self::new(c.host.clone(), c.port.to_string());
        d.gateway = (!c.gateway.is_empty()).then(|| (c.host.clone(), c.gateway.clone()));
        d.start(ctx);
        d
    }

    /// 檢查輸入，再到背景執行緒測試。
    fn start(&mut self, ctx: &egui::Context) {
        self.focus = true;
        self.outcome = None;
        let Some((host, typed_port)) = check::parse_address(self.host.trim()) else {
            self.error = "位址格式不對，例如 10.0.0.12 或 db.example.com".into();
            return;
        };
        // 位址後面帶了連接埠就搬到下面的欄位，讓畫面和實際測的一致
        if let Some(port) = typed_port {
            self.host.clone_from(&host);
            self.port = port.to_string();
        }
        let Some(port) = check::parse_port(self.port.trim()) else {
            self.error = "連接埠必須介於 1 到 65535".into();
            return;
        };
        self.error.clear();
        let (tx, rx) = mpsc::channel();
        let (target, wake) = (host.clone(), ctx.clone());
        // 不用 tokio 的 spawn_blocking：關閉程式時 runtime 會等它逾時
        let spawned = thread::Builder::new().name("check".into()).spawn(move || {
            // 失敗代表對話框已關閉，不需處理
            let _ = tx.send(check::check(&target, port));
            wake.request_repaint();
        });
        match spawned {
            Ok(_) => self.running = Some((host, port, rx)),
            Err(e) => self.error = format!("無法開始測試：{e}"),
        }
    }
}

/// 最後測的位址決定整體結果，因為測到通就會停。
fn check_outcome(result: &CheckResult) -> (String, Color32) {
    match result.as_ref().map(|attempts| attempts.last()) {
        Ok(Some(Attempt { outcome, .. })) if outcome.is_open() => (format!("{}　{outcome}", outcome.label()), GREEN),
        Ok(Some(Attempt { outcome, .. })) => (outcome.label().into(), RED),
        Ok(None) | Err(_) => ("查不到這個名稱".into(), RED),
    }
}

fn check_record(ui: &mut egui::Ui, record: &CheckRecord) {
    ui.label(&record.title);
    match &record.result {
        Ok(attempts) => {
            for Attempt { address, outcome } in attempts {
                let color = if outcome.is_open() { GREEN } else { RED };
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(color, outcome.label());
                    ui.weak(format!("{address}　{outcome}"));
                });
            }
        }
        Err(e) => {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(RED, "查不到");
                ui.weak(format!("DNS 找不到這個名稱，可能是打錯字或要先連 VPN（{e}）"));
            });
        }
    }
    ui.add_space(4.0);
}

/// 畫視窗右上角的縮小、放大與關閉鈕，回傳佔用的範圍。
///
/// 放在最上層，對話框開啟時仍可使用，與一般標題列相同。
fn window_buttons(ctx: &egui::Context, height: f32) -> egui::Rect {
    let (maximized, focused) = ctx.input(|i| (i.viewport().maximized == Some(true), i.focused));
    let corner = ctx.content_rect().right_top();
    let area = egui::Rect::from_min_size(corner - egui::vec2(3.0 * WINDOW_BUTTON, 0.0), egui::vec2(3.0 * WINDOW_BUTTON, height));
    egui::Area::new(egui::Id::unique("window-buttons"))
        .order(egui::Order::Tooltip)
        .fixed_pos(area.min)
        .constrain(false)
        .fade_in(false)
        .show(ctx, |ui| {
            let mut left = area.left();
            let mut button = |name: &str, hover: Color32| {
                let rect = egui::Rect::from_min_size(egui::pos2(left, area.top()), egui::vec2(WINDOW_BUTTON, height));
                left += WINDOW_BUTTON;
                let r = ui.allocate_rect(rect, egui::Sense::click());
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
                let v = ui.visuals();
                if r.hovered() {
                    ui.painter().rect_filled(rect, 0.0, hover);
                }
                let color = if r.hovered() { Color32::WHITE } else if focused { v.text_color() } else { v.weak_text_color() };
                (r.clicked(), rect.center(), egui::Stroke::new(1.0, color), ui.painter().clone())
            };
            let gray = Color32::from_white_alpha(28);
            let d = 5.0;

            let (clicked, c, stroke, p) = button("縮到最小", gray);
            p.hline(c.x - d..=c.x + d, c.y, stroke);
            if clicked {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }

            let (clicked, c, stroke, p) = button(if maximized { "還原" } else { "放到最大" }, gray);
            if maximized {
                // 後面那個方框只露出右上兩邊
                p.rect_stroke(egui::Rect::from_min_max(c + egui::vec2(-d, -d + 2.0), c + egui::vec2(d - 2.0, d)), 1.0, stroke, egui::StrokeKind::Middle);
                p.line(vec![c + egui::vec2(-d + 2.0, -d), c + egui::vec2(d, -d), c + egui::vec2(d, d - 2.0)], stroke);
            } else {
                p.rect_stroke(egui::Rect::from_center_size(c, egui::Vec2::splat(2.0 * d)), 1.0, stroke, egui::StrokeKind::Middle);
            }
            if clicked {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
            }

            let (clicked, c, stroke, p) = button("關閉", Color32::from_rgb(196, 43, 28));
            p.line_segment([c + egui::vec2(-d, -d), c + egui::vec2(d, d)], stroke);
            p.line_segment([c + egui::vec2(d, -d), c + egui::vec2(-d, d)], stroke);
            if clicked {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    area
}

/// 畫一個分頁，回傳 (分頁, 關閉鈕) 的回應。
fn tab_button(ui: &mut egui::Ui, name: &str, status: Color32, active: bool) -> (egui::Response, egui::Response) {
    const MAX_TEXT: f32 = 180.0;
    const TEXT_LEFT: f32 = 24.0;
    const CLOSE: f32 = 18.0;
    let font = egui::TextStyle::Button.resolve(ui.style());
    // 過長的名稱以 … 截斷，完整名稱在提示文字中
    let mut job = egui::text::LayoutJob::simple_singleline(name.to_owned(), font, Color32::PLACEHOLDER);
    job.wrap = egui::text::TextWrapping::truncate_at_width(MAX_TEXT);
    let text = ui.painter().layout_job(job);
    let width = (TEXT_LEFT + text.size().x + 8.0 + CLOSE + 7.0).max(110.0);
    let (rect, tab) = ui.allocate_exact_size(egui::vec2(width, TAB_HEIGHT), egui::Sense::click());
    let close_rect = egui::Rect::from_center_size(egui::pos2(rect.right() - 7.0 - CLOSE / 2.0, rect.center().y), egui::Vec2::splat(CLOSE));
    // 後註冊的關閉鈕在上層，點它不會同時選取分頁
    let close = ui.interact(close_rect, tab.id.with("close"), egui::Sense::click());
    tab.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, active, name));
    close.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("關閉 {name}")));

    let v = ui.visuals();
    let p = ui.painter();
    let hovered = tab.hovered() || close.hovered();
    let fill = if active {
        v.widgets.hovered.weak_bg_fill
    } else if hovered {
        v.widgets.inactive.weak_bg_fill
    } else {
        v.widgets.inactive.weak_bg_fill.gamma_multiply(0.5)
    };
    p.rect_filled(rect, 6.0, fill);
    if active {
        let line = egui::Rect::from_min_max(egui::pos2(rect.left() + 8.0, rect.bottom() - 2.0), egui::pos2(rect.right() - 8.0, rect.bottom()));
        p.rect_filled(line, 1.0, v.hyperlink_color);
    }
    if tab.has_focus() {
        p.rect_stroke(rect, 6.0, v.selection.stroke, egui::StrokeKind::Inside);
    }
    p.circle_filled(egui::pos2(rect.left() + 13.0, rect.center().y), 4.0, status);
    let color = if active { v.strong_text_color() } else { v.text_color() };
    p.galley(egui::pos2(rect.left() + TEXT_LEFT, rect.center().y - text.size().y / 2.0), text, color);

    let over = close.hovered() || close.has_focus();
    if over {
        p.rect_filled(close_rect, 4.0, RED);
    }
    let cross = if over { Color32::WHITE } else if hovered || active { color } else { v.weak_text_color() };
    let stroke = egui::Stroke::new(1.5, cross);
    let (c, d) = (close_rect.center(), 4.0);
    p.line_segment([c + egui::vec2(-d, -d), c + egui::vec2(d, d)], stroke);
    p.line_segment([c + egui::vec2(d, -d), c + egui::vec2(-d, d)], stroke);
    (tab, close)
}

fn set_selected(selected: &mut BTreeSet<u64>, ids: impl IntoIterator<Item = u64>, on: bool) {
    for id in ids {
        if on {
            selected.insert(id);
        } else {
            selected.remove(&id);
        }
    }
}

fn scale_text(ctx: &egui::Context, scale: u16) -> String {
    match scale {
        0 => format!("跟隨本機（{}%）", scale_percent(ctx.pixels_per_point())),
        s => format!("{s}%"),
    }
}

fn summary(c: &Connection) -> String {
    let user = if c.username.is_empty() { "（連線時輸入帳號）" } else { &c.username };
    format!("{}:{}\n{user}\n{}", c.host, c.port, c.notes)
}

/// 列出將受影響的連線，包括目前被搜尋條件隱藏的。
fn name_list(ui: &mut egui::Ui, store: &Store, ids: &BTreeSet<u64>) {
    egui::ScrollArea::vertical().id_salt("names").max_height(90.0).show(ui, |ui| {
        let names: Vec<_> = ids.iter().filter_map(|id| store.get(*id)).map(|c| c.name.as_str()).collect();
        ui.weak(names.join("、"));
    });
}

fn connection_row(ui: &mut egui::Ui, c: &Connection, action: &mut Option<Action>) {
    let r = ui.selectable_label(false, &c.name).on_hover_text(summary(c));
    if r.double_clicked() {
        *action = Some(Action::Connect(c.id));
    }
    r.context_menu(|ui| {
        let favorite = if c.favorite { "從我的最愛移除" } else { "加入我的最愛" };
        for (text, make) in [
            ("連線", (|c| Action::Connect(c.id)) as fn(&Connection) -> Action),
            (favorite, |c| Action::Favorite(c.id)),
            ("編輯…", |c| Action::Edit(c.clone())),
            ("連線測試…", |c| Action::Check(c.id)),
            ("建立複本…", |c| Action::Edit(Connection { id: 0, name: format!("{} - 複本", c.name), favorite: false, ..c.clone() })),
            ("刪除…", |c| Action::Delete(c.id)),
        ] {
            if ui.button(text).clicked() {
                *action = Some(make(c));
                ui.close();
            }
        }
    });
}

fn finish_edit(e: &mut Editor) -> Result<Connection, String> {
    let mut c = e.conn.clone();
    c.port = e.port.trim().parse().map_err(|_| "連接埠必須介於 1 到 65535")?;
    c.normalize()?;
    if e.clear_password {
        c.password = None;
    }
    if !e.password.is_empty() {
        c.password = Some(crypto::protect(&e.password)?);
    }
    Ok(c)
}

/// 回傳 true 表示使用者接受憑證，應重新連線。
fn cert_prompt(ui: &mut egui::Ui, tab: &mut Tab, trust: &TrustStore, message: &mut Option<String>) -> bool {
    let Some(cert) = &tab.cert else { return false };
    let mut answer = None;
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.2);
        if cert.changed {
            ui.heading(RichText::new("警告：伺服器憑證已變更").color(RED));
            ui.label("這台主機的憑證與先前信任的不同。可能是憑證更新或主機重灌，也可能有人攔截連線。");
        } else {
            ui.heading("無法驗證伺服器的身分");
            ui.label("這台主機的憑證不是由受信任的機構簽發，使用自簽憑證的主機都會如此。");
        }
        ui.add_space(10.0);
        ui.strong(&cert.server);
        ui.label("SHA-256 指紋：");
        let (a, b) = cert.fingerprint.split_at(cert.fingerprint.len().min(48));
        ui.monospace(a);
        ui.monospace(b);
        ui.weak(&cert.reason);
        ui.add_space(12.0);
        if ui.button("信任並記住").clicked() {
            answer = Some((true, true));
        }
        if ui.button("只信任這一次").clicked() {
            answer = Some((true, false));
        }
        if ui.button("取消連線").clicked() {
            answer = Some((false, false));
        }
    });
    let Some((accept, remember)) = answer else { return false };
    {
        if remember && let Err(e) = trust.trust(&cert.server, &cert.fingerprint) {
            *message = Some(e);
        }
        if accept {
            tab.params.accepted = Some(cert.fingerprint.clone());
        } else {
            tab.status = Status::Ended("已取消連線：未信任伺服器的憑證".into());
        }
        tab.cert = None;
    }
    accept
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        self.poll_update();
        if !self.fullscreen {
            let bar = Panel::top("tabs").show(ui, |ui| self.tab_bar(ui));
            let row = bar.response.rect;
            let buttons = window_buttons(&ctx, row.height() - 1.0);
            // 對話框開啟時分頁與工具鈕都不能點，整列都用來拖曳視窗
            let blank = if self.dialog_open() { [egui::Rangef::new(row.left(), buttons.left()); 2] } else { bar.inner };
            titlebar::set_drag_areas(blank.map(|x| egui::Rect::from_x_y_ranges(x, row.y_range()) * ctx.pixels_per_point()));
            if self.show_list {
                let right = Panel::left("list").default_size(230.0).show(ui, |ui| self.list(ui)).response.rect.right();
                // 標題列已經畫好，清單寬度改變時要重畫才能對齊
                if self.list_right != right {
                    self.list_right = right;
                    ctx.request_repaint();
                }
            }
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| self.content(ui));
        if self.fullscreen {
            // 滑鼠移到最上緣時顯示工具列
            let id = egui::Id::unique("fullscreen-bar");
            let shown = ctx.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
            let limit = if shown { TAB_HEIGHT + 18.0 } else { 2.0 };
            let show = ctx.input(|i| i.pointer.latest_pos().is_some_and(|p| p.y <= limit) && !i.pointer.any_down() || shown && i.pointer.latest_pos().is_some_and(|p| p.y <= limit));
            ctx.data_mut(|d| d.insert_temp(id, show));
            if show {
                egui::Area::new(id).order(egui::Order::Foreground).fixed_pos([0.0, 0.0]).show(&ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_width(ctx.content_rect().width() - 16.0);
                        self.tab_bar(ui);
                    });
                });
            }
        }
        self.dialogs(&ctx);
    }
}
