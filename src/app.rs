//! 主視窗：連線清單、分頁與對話框。

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::Arc,
};

use eframe::egui::{self, Align, Color32, Key, Layout, Modal, Panel, RichText, TextEdit};

use crate::{
    crypto, keyboard,
    model::{Connection, Imported, Store, parse_address},
    rdpfile,
    session::{Event, Params, Session, valid_size},
    share,
    trust::TrustStore,
    view::{Shortcut, View, scale_percent},
};

const RED: Color32 = Color32::from_rgb(220, 80, 70);
const AMBER: Color32 = Color32::from_rgb(220, 160, 50);
const GREEN: Color32 = Color32::from_rgb(70, 180, 100);
const TAB_HEIGHT: f32 = 30.0;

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
    /// 確認憑證後用來重新連線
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
    delete: Option<u64>,
    message: Option<String>,
    show_list: bool,
    fullscreen: bool,
    grab_focus: bool,
    /// 遠端畫面區域的大小（實體像素），用於決定新連線的解析度
    area: (f32, f32),
}

enum Action {
    Connect(u64),
    Edit(Connection),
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
            delete: None,
            message: None,
            show_list: true,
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
    }

    fn save(&mut self) {
        if let Err(e) = self.store.save() {
            self.message = Some(e);
        }
    }

    fn dialog_open(&self) -> bool {
        self.editor.is_some()
            || self.login.is_some()
            || self.export.is_some()
            || self.unlock.is_some()
            || self.delete.is_some()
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
        let size = if conn.fit_window { valid_size(self.area.0, self.area.1) } else { valid_size(conn.width.into(), conn.height.into()) };
        let params = Params {
            host: conn.host.clone(),
            port: conn.port,
            username: conn.username.clone(),
            password,
            width: size.0,
            height: size.1,
            scale: scale_percent(ctx.pixels_per_point()),
            keyboard_layout: keyboard::layout(),
            clipboard: conn.clipboard,
            sound: conn.sound,
            admin: conn.admin,
            allow_no_nla: conn.allow_no_nla,
            accepted: None,
        };
        self.launch(ctx, conn, params, tab);
    }

    fn launch(&mut self, ctx: &egui::Context, conn: Connection, params: Params, tab: Option<u64>) {
        let size = (params.width, params.height);
        let wake = ctx.clone();
        let result = Session::start(self.runtime.handle(), params.clone(), Arc::clone(&self.trust), move || wake.request_repaint());
        let (status, session) = match result {
            Ok(s) => (Status::Connecting, Some(s)),
            Err(e) => (Status::Ended(format!("{e:#}")), None),
        };
        let index = tab.and_then(|k| self.tabs.iter().position(|t| t.key == k));
        let key = index.map_or(self.next_key, |i| self.tabs[i].key);
        let new = Tab { key, conn, params, status, session, view: View::new(size), cert: None };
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
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    }

    fn poll(&mut self, ctx: &egui::Context) {
        for tab in &mut self.tabs {
            let Some(session) = &tab.session else { continue };
            let (mut ended, mut cert) = (false, None);
            while let Ok(event) = session.events.try_recv() {
                match event {
                    Event::Connected => tab.status = Status::Connected,
                    Event::Reconnecting { attempt, max } => tab.status = Status::Reconnecting(attempt, max),
                    Event::Pointer(p) => tab.view.set_pointer(ctx, &p),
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
            });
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
        let mut action = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if groups.is_empty() {
                ui.weak(if needle.is_empty() { "尚無連線，請按「新增」。" } else { "沒有符合的連線。" });
            }
            for (group, mut items) in groups {
                items.sort_by_key(|c| c.name.to_lowercase());
                let title = if group.is_empty() { "未分組" } else { group };
                egui::CollapsingHeader::new(title).id_salt(("group", group)).default_open(true).show(ui, |ui| {
                    for c in items {
                        let user = if c.username.is_empty() { "（連線時輸入帳號）" } else { &c.username };
                        let r = ui
                            .selectable_label(false, &c.name)
                            .on_hover_text(format!("{}:{}\n{user}\n{}", c.host, c.port, c.notes));
                        if r.double_clicked() {
                            action = Some(Action::Connect(c.id));
                        }
                        r.context_menu(|ui| {
                            if ui.button("連線").clicked() {
                                action = Some(Action::Connect(c.id));
                                ui.close();
                            }
                            if ui.button("編輯…").clicked() {
                                action = Some(Action::Edit(c.clone()));
                                ui.close();
                            }
                            if ui.button("建立複本…").clicked() {
                                let name = format!("{} - 複本", c.name);
                                action = Some(Action::Edit(Connection { id: 0, name, ..c.clone() }));
                                ui.close();
                            }
                            if ui.button("刪除…").clicked() {
                                action = Some(Action::Delete(c.id));
                                ui.close();
                            }
                        });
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
            Some(Action::Delete(id)) => self.delete = Some(id),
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

    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let (mut select, mut close) = (None, None);
        ui.horizontal(|ui| {
            ui.set_min_height(TAB_HEIGHT);
            if ui.selectable_label(self.show_list, "清單").on_hover_text("顯示或隱藏連線清單").clicked() {
                self.show_list = !self.show_list;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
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
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    egui::ScrollArea::horizontal().show(ui, |ui| {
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
                });
            });
        });
        if let Some(i) = select {
            self.select(i);
        }
        if let Some(i) = close {
            self.close_tab(&ctx, i);
        }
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
                    .push_id(key, |ui| tab.view.show(ui, session, tab.conn.fit_window, grab, enabled))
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
        if let Some(id) = self.delete {
            let name = self.store.get(id).map(|c| c.name.clone()).unwrap_or_default();
            let r = Modal::new(egui::Id::unique("delete")).show(ctx, |ui| {
                ui.label(format!("確定要刪除「{name}」？"));
                ui.add_space(8.0);
                ui.horizontal(|ui| (ui.button("刪除").clicked(), ui.button("取消").clicked())).inner
            });
            if r.inner.0 {
                self.store.remove(id);
                self.save();
            }
            if r.inner.0 || r.inner.1 || r.should_close() {
                self.delete = None;
            }
            return;
        }
        self.editor_dialog(ctx);
        self.login_dialog(ctx);
        self.export_dialog(ctx);
        self.unlock_dialog(ctx);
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
        if !self.fullscreen {
            Panel::top("tabs").show(ui, |ui| self.tab_bar(ui));
            if self.show_list {
                Panel::left("list").default_size(230.0).show(ui, |ui| self.list(ui));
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
