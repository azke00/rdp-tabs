//! 連線資料模型與儲存。

use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{backup, crypto, share};

pub const DEFAULT_PORT: u16 = 3389;
const DEFAULT_SIZE: (u16, u16) = (1600, 900);

// 與預設相同的欄位不寫入 JSON，讀取時補回預設值。
// 因此更改預設值會連帶影響已省略該欄位的既有檔案。
fn is_true(b: &bool) -> bool {
    *b
}
fn is_false(b: &bool) -> bool {
    !*b
}
fn is_zero(n: &u16) -> bool {
    *n == 0
}
fn is_default_port(n: &u16) -> bool {
    *n == DEFAULT_PORT
}
fn is_default_width(n: &u16) -> bool {
    *n == DEFAULT_SIZE.0
}
fn is_default_height(n: &u16) -> bool {
    *n == DEFAULT_SIZE.1
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Connection {
    pub id: u64,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub group: String,
    pub host: String,
    #[serde(skip_serializing_if = "is_default_port")]
    pub port: u16,
    /// 可寫成 `網域\使用者` 或 `user@domain`
    #[serde(skip_serializing_if = "String::is_empty")]
    pub username: String,
    /// 以 DPAPI 加密的密碼（十六進位）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// 尚未支援；保留欄位是為了不讓需要閘道的連線默默改成直連。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub gateway: String,
    /// 遠端解析度跟隨分頁大小；否則使用 width x height
    #[serde(skip_serializing_if = "is_true")]
    pub fit_window: bool,
    #[serde(skip_serializing_if = "is_default_width")]
    pub width: u16,
    #[serde(skip_serializing_if = "is_default_height")]
    pub height: u16,
    /// 遠端的縮放比例（百分比）；0 表示跟隨本機
    #[serde(skip_serializing_if = "is_zero")]
    pub scale: u16,
    /// 指定比例時不要求主機縮放，改為把畫面放大顯示；任何主機都有效，但文字較模糊
    #[serde(skip_serializing_if = "is_false")]
    pub magnify: bool,
    #[serde(skip_serializing_if = "is_true")]
    pub clipboard: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub sound: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub admin: bool,
    /// 允許不支援 NLA 的主機（較不安全）
    #[serde(skip_serializing_if = "is_false")]
    pub allow_no_nla: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub notes: String,
    /// 個人設定，不會匯出
    #[serde(skip_serializing_if = "is_false")]
    pub favorite: bool,
}

impl Default for Connection {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            group: String::new(),
            host: String::new(),
            port: DEFAULT_PORT,
            username: String::new(),
            password: None,
            gateway: String::new(),
            fit_window: true,
            width: DEFAULT_SIZE.0,
            height: DEFAULT_SIZE.1,
            scale: 0,
            magnify: false,
            clipboard: true,
            sound: false,
            admin: false,
            allow_no_nla: false,
            notes: String::new(),
            favorite: false,
        }
    }
}

impl Connection {
    /// 去除前後空白並檢查欄位。
    pub fn normalize(&mut self) -> Result<(), String> {
        for s in [&mut self.name, &mut self.group, &mut self.host, &mut self.username, &mut self.gateway] {
            *s = s.trim().to_owned();
            if s.chars().any(char::is_control) {
                return Err("欄位不可包含換行或控制字元".into());
            }
        }
        if self.host.is_empty() {
            return Err("請輸入主機名稱或 IP".into());
        }
        if self.host.contains(char::is_whitespace) {
            return Err("主機位址不可包含空白".into());
        }
        if self.port == 0 {
            return Err("連接埠必須介於 1 到 65535".into());
        }
        if !(200..=8192).contains(&self.width) || !(200..=8192).contains(&self.height) {
            return Err("解析度必須介於 200 到 8192".into());
        }
        if self.scale != 0 && !(100..=500).contains(&self.scale) {
            return Err("縮放比例必須介於 100 到 500".into());
        }
        if self.name.is_empty() {
            self.name = self.host.clone();
        }
        Ok(())
    }

    pub fn matches(&self, needle_lower: &str) -> bool {
        needle_lower.is_empty()
            || [&self.name, &self.group, &self.host, &self.username, &self.notes]
                .iter()
                .any(|s| s.to_lowercase().contains(needle_lower))
    }

    fn same_target(&self, o: &Self) -> bool {
        self.name == o.name
            && self.host.eq_ignore_ascii_case(&o.host)
            && self.port == o.port
            && self.username.eq_ignore_ascii_case(&o.username)
    }
}

/// 解析 `host`、`host:port`、`[ipv6]:port` 或純 IPv6。
pub fn parse_address(s: &str) -> Result<(String, u16), String> {
    let s = s.trim();
    let port = |p: &str| match p.parse::<u16>() {
        Ok(p) if p > 0 => Ok(p),
        _ => Err(format!("連接埠無效：{p}")),
    };
    if let Some(rest) = s.strip_prefix('[') {
        let (host, tail) = rest.split_once(']').ok_or("IPv6 位址缺少 ]")?;
        return match tail.strip_prefix(':') {
            Some(p) => Ok((host.into(), port(p)?)),
            None if tail.is_empty() => Ok((host.into(), DEFAULT_PORT)),
            None => Err("位址格式無效".into()),
        };
    }
    match s.split_once(':') {
        Some((host, p)) if !p.contains(':') => Ok((host.into(), port(p)?)),
        _ => Ok((s.into(), DEFAULT_PORT)),
    }
}

#[derive(Default, Serialize, Deserialize)]
struct FileData {
    version: u32,
    connections: Vec<Connection>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Imported {
    pub added: usize,
    pub updated: usize,
    pub skipped: usize,
}

/// 批次修改；None 表示不變更。
#[derive(Default)]
pub struct Batch {
    pub group: Option<String>,
    pub username: Option<String>,
    /// 內層為 DPAPI 密文；Some(None) 表示清除
    pub password: Option<Option<String>>,
    pub fit_window: Option<bool>,
    pub scale: Option<u16>,
    pub magnify: Option<bool>,
    pub clipboard: Option<bool>,
    pub sound: Option<bool>,
    pub admin: Option<bool>,
}

pub struct Store {
    path: PathBuf,
    pub connections: Vec<Connection>,
}

impl Store {
    /// 檔案不存在時視為空清單；讀取或解析失敗則回傳錯誤，不會動到原檔。
    pub fn load(path: PathBuf) -> Result<Self, String> {
        let connections = match fs::read_to_string(&path) {
            Ok(text) => {
                serde_json::from_str::<FileData>(&text)
                    .map_err(|e| format!("無法解析 {}：{e}", path.display()))?
                    .connections
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(format!("無法讀取 {}：{e}", path.display())),
        };
        Ok(Self { path, connections })
    }

    pub fn save(&self) -> Result<(), String> {
        let text = to_text(&FileData { version: 1, connections: self.connections.clone() })?;
        if fs::read(&self.path).is_ok_and(|old| old == text.as_bytes()) {
            return Ok(());
        }
        // 備份失敗仍要存檔，否則會遺失使用者剛做的修改
        let backup = backup::create(&self.path);
        write_file(&self.path, text.as_bytes())?;
        backup.map_err(|e| format!("設定已儲存，但無法備份舊的設定檔：{e}"))
    }

    /// 由新到舊的 (路徑, 時間, 連線數)；無法讀取的備份不列出。
    pub fn backups(&self) -> Vec<(PathBuf, String, usize)> {
        backup::list(&self.path)
            .into_iter()
            .filter_map(|(p, time)| Self::load(p.clone()).ok().map(|s| (p, time, s.connections.len())))
            .collect()
    }

    /// 還原備份。目前的設定會先備份，因此可以再還原回來。
    pub fn restore(&mut self, backup: &Path) -> Result<(), String> {
        if !backup.exists() {
            return Err("找不到備份檔".into());
        }
        self.connections = Self::load(backup.to_owned())?.connections;
        self.save()
    }

    /// 全部檢查通過後才套用，不會只改到一部分。
    pub fn batch(&mut self, ids: &BTreeSet<u64>, edit: &Batch) -> Result<usize, String> {
        let mut changed = Vec::new();
        for c in self.connections.iter().filter(|c| ids.contains(&c.id)) {
            let mut c = c.clone();
            let set = |slot: &mut bool, value: Option<bool>| *slot = value.unwrap_or(*slot);
            set(&mut c.fit_window, edit.fit_window);
            c.scale = edit.scale.unwrap_or(c.scale);
            set(&mut c.magnify, edit.magnify);
            set(&mut c.clipboard, edit.clipboard);
            set(&mut c.sound, edit.sound);
            set(&mut c.admin, edit.admin);
            if let Some(g) = &edit.group {
                c.group.clone_from(g);
            }
            if let Some(u) = &edit.username {
                c.username.clone_from(u);
            }
            if let Some(p) = &edit.password {
                c.password.clone_from(p);
            }
            c.normalize().map_err(|e| format!("「{}」：{e}", c.name))?;
            changed.push(c);
        }
        let count = changed.len();
        for c in changed {
            self.upsert(c);
        }
        Ok(count)
    }

    pub fn get(&self, id: u64) -> Option<&Connection> {
        self.connections.iter().find(|c| c.id == id)
    }

    /// id 為 0 時新增，否則取代既有項目。回傳最終 id。
    pub fn upsert(&mut self, mut c: Connection) -> u64 {
        if c.id == 0 {
            c.id = self.connections.iter().map(|c| c.id).max().unwrap_or(0) + 1;
        }
        let id = c.id;
        match self.connections.iter_mut().find(|x| x.id == id) {
            Some(slot) => *slot = c,
            None => self.connections.push(c),
        }
        id
    }

    pub fn remove(&mut self, id: u64) {
        self.connections.retain(|c| c.id != id);
    }

    /// 要匯出的連線；`group` 為 None 時是全部。
    pub fn in_group<'a>(&'a self, group: Option<&'a str>) -> impl Iterator<Item = &'a Connection> {
        self.connections.iter().filter(move |c| group.is_none_or(|g| c.group == g))
    }

    /// 匯出不含密碼（DPAPI 密文換了電腦或使用者也無法使用）。
    pub fn export(&self, path: &Path, group: Option<&str>) -> Result<(), String> {
        let connections = self.in_group(group).map(|c| Connection { password: None, favorite: false, ..c.clone() }).collect();
        write_json(path, &FileData { version: 1, connections })
    }

    /// 連同密碼匯出成以分享密碼加密的檔案。回傳密碼無法解開、因此未附密碼的連線名稱。
    pub fn export_encrypted(&self, path: &Path, group: Option<&str>, passphrase: &str) -> Result<Vec<String>, String> {
        let mut failed = Vec::new();
        let connections = self
            .in_group(group)
            .map(|c| {
                // 只有在加密檔內，password 欄位才是明文
                let password = c.password.as_deref().and_then(|p| {
                    crypto::unprotect(p).map_err(|_| failed.push(c.name.clone())).ok()
                });
                Connection { password, favorite: false, ..c.clone() }
            })
            .collect();
        let plain = serde_json::to_vec(&FileData { version: 1, connections }).map_err(|e| e.to_string())?;
        write_file(path, &share::seal(&plain, passphrase)?)?;
        Ok(failed)
    }

    /// 匯入加密檔，密碼改以本機使用者的 DPAPI 加密。
    /// 已有相同連線時只處理密碼：原本沒有就補上；已有則在 `replace` 時才取代。
    pub fn import_encrypted(&mut self, file: &[u8], passphrase: &str, replace: bool) -> Result<Imported, String> {
        let plain = share::open(file, passphrase)?;
        let mut data: FileData = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
        // 全部加密成功後才更動清單，避免只匯入一半
        for c in &mut data.connections {
            c.password = c.password.as_deref().map(crypto::protect).transpose()?;
        }
        let mut result = Imported::default();
        for mut c in data.connections {
            c.id = 0;
            c.favorite = false;
            if c.normalize().is_err() {
                result.skipped += 1;
            } else if let Some(old) = self.connections.iter_mut().find(|x| x.same_target(&c)) {
                if c.password.is_some() && (replace || old.password.is_none()) {
                    old.password = c.password;
                    result.updated += 1;
                } else {
                    result.skipped += 1;
                }
            } else {
                self.upsert(c);
                result.added += 1;
            }
        }
        Ok(result)
    }

    /// 也可讀取 rdp-manager 匯出的 JSON。
    pub fn import_json(&mut self, path: &Path) -> Result<(usize, usize), String> {
        let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
        let data: FileData = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        Ok(self.merge(data.connections))
    }

    /// 回傳 (新增, 略過)。重複或欄位無效的項目會略過。
    pub fn merge(&mut self, list: Vec<Connection>) -> (usize, usize) {
        let (mut added, mut skipped) = (0, 0);
        for mut c in list {
            c.id = 0;
            c.password = None;
            c.favorite = false;
            if c.normalize().is_err() || self.connections.iter().any(|x| x.same_target(&c)) {
                skipped += 1;
            } else {
                self.upsert(c);
                added += 1;
            }
        }
        (added, skipped)
    }
}

/// 先寫入暫存檔再取代，避免中途失敗毀損資料。
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<(), String> {
    write_file(path, to_text(value)?.as_bytes())
}

fn to_text(value: &impl Serialize) -> Result<String, String> {
    serde_json::to_string_pretty(value).map_err(|e| e.to_string())
}

fn write_file(path: &Path, data: &[u8]) -> Result<(), String> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, data)
        .and_then(|()| fs::rename(&tmp, path))
        .map_err(|e| format!("無法寫入 {}：{e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(name: &str, host: &str) -> Connection {
        Connection { name: name.into(), host: host.into(), ..Default::default() }
    }

    #[test]
    fn addresses() {
        assert_eq!(parse_address(" srv ").unwrap(), ("srv".into(), 3389));
        assert_eq!(parse_address("srv:3390").unwrap(), ("srv".into(), 3390));
        assert_eq!(parse_address("[::1]:3390").unwrap(), ("::1".into(), 3390));
        assert_eq!(parse_address("fe80::1").unwrap(), ("fe80::1".into(), 3389));
        for bad in ["srv:0", "srv:99999", "srv:x", "[::1", "[::1]x"] {
            assert!(parse_address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rejects_invalid_fields() {
        assert!(conn("a", "").normalize().is_err());
        assert!(conn("a", "x y").normalize().is_err());
        assert!(conn("a\r\nb", "x").normalize().is_err());
        for (scale, ok) in [(0, true), (99, false), (100, true), (500, true), (501, false)] {
            assert_eq!(Connection { scale, ..conn("a", "x") }.normalize().is_ok(), ok, "{scale}");
        }
    }

    #[test]
    fn json_omits_defaults() {
        let c = Connection { id: 1, ..conn("n", "h") };
        assert_eq!(serde_json::to_string(&c).unwrap(), r#"{"id":1,"name":"n","host":"h"}"#);
        assert_eq!(serde_json::from_str::<Connection>(r#"{"id":1,"name":"n","host":"h"}"#).unwrap(), c);
        // 每個欄位都與預設不同時，存檔再讀回必須完全相同
        let c = Connection {
            id: 2,
            name: "n".into(),
            group: "g".into(),
            host: "h".into(),
            port: 3390,
            username: "u".into(),
            password: Some("AB".into()),
            gateway: "gw".into(),
            fit_window: false,
            width: 800,
            height: 600,
            scale: 150,
            magnify: true,
            clipboard: false,
            sound: true,
            admin: true,
            allow_no_nla: true,
            notes: "x".into(),
            favorite: true,
        };
        let text = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Connection>(&text).unwrap(), c);
    }

    #[test]
    fn save_load_export_import() {
        let dir = std::env::temp_dir().join(format!("rdptabs-model-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("connections.json");
        let mut s = Store::load(file.clone()).unwrap();
        let mut c = conn("財務主機", "10.0.0.5");
        c.password = Some("abcd".into());
        let id = s.upsert(c);
        s.save().unwrap();
        s.save().unwrap(); // 覆寫既有檔案
        let loaded = Store::load(file.clone()).unwrap();
        assert_eq!(loaded.connections, s.connections);

        let out = dir.join("export.json");
        s.export(&out, None).unwrap();
        assert!(!fs::read_to_string(&out).unwrap().contains("abcd"));
        assert_eq!(s.import_json(&out).unwrap(), (0, 1));
        s.remove(id);
        assert_eq!(s.import_json(&out).unwrap(), (1, 0));

        // rdp-manager 的格式：多出的欄位忽略，閘道保留
        fs::write(&out, r#"{"version":1,"connections":[{"name":"n","host":"h","gateway":"gw","fullscreen":true,"audio":"Off"}]}"#).unwrap();
        assert_eq!(s.import_json(&out).unwrap(), (1, 0));
        assert_eq!(s.connections.last().unwrap().gateway, "gw");

        fs::write(&file, "{broken").unwrap();
        assert!(Store::load(file.clone()).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{broken");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn encrypted_sharing() {
        let dir = std::env::temp_dir().join(format!("rdptabs-share-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut a = Store::load(dir.join("a.json")).unwrap();
        let with = |name: &str, group: &str, password: Option<&str>| Connection {
            group: group.into(),
            username: "u".into(),
            password: password.map(|p| crypto::protect(p).unwrap()),
            ..conn(name, "h")
        };
        a.upsert(with("一", "財務", Some("P@ss 密碼")));
        a.upsert(with("二", "財務", None));
        a.upsert(with("三", "其他", Some("other-secret")));
        a.upsert(Connection { password: Some("00FF".into()), ..with("壞", "財務", None) });

        let out = dir.join("out.rdptabs");
        let pass = "分享密碼-1234567";
        assert_eq!(a.export_encrypted(&out, Some("財務"), pass).unwrap(), ["壞"]);
        let file = fs::read(&out).unwrap();
        let text = String::from_utf8_lossy(&file);
        assert!(!text.contains("P@ss") && !text.contains("財務"));

        let mut b = Store::load(dir.join("b.json")).unwrap();
        assert!(b.import_encrypted(&file, "wrong", true).is_err());
        assert!(b.connections.is_empty());
        assert_eq!(b.import_encrypted(&file, pass, false).unwrap(), Imported { added: 3, ..Default::default() });
        let plain = |s: &Store, i: usize| s.connections[i].password.as_deref().map(|p| crypto::unprotect(p).unwrap());
        assert_eq!(plain(&b, 0).as_deref(), Some("P@ss 密碼"));
        assert_eq!(plain(&b, 1), None);

        // 已有密碼時不取代，除非使用者要求；沒有密碼時補上
        b.connections[0].password = Some(crypto::protect("mine").unwrap());
        b.connections[0].notes = "我的備註".into();
        assert_eq!(b.import_encrypted(&file, pass, false).unwrap(), Imported { skipped: 3, ..Default::default() });
        assert_eq!(plain(&b, 0).as_deref(), Some("mine"));
        assert_eq!(b.import_encrypted(&file, pass, true).unwrap(), Imported { updated: 1, skipped: 2, ..Default::default() });
        assert_eq!(plain(&b, 0).as_deref(), Some("P@ss 密碼"));
        assert_eq!(b.connections[0].notes, "我的備註");
        b.connections[0].password = None;
        assert_eq!(b.import_encrypted(&file, pass, false).unwrap().updated, 1);
        assert_eq!(b.connections.len(), 3);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn batch_edit_backup_and_restore() {
        let dir = std::env::temp_dir().join(format!("rdptabs-batch-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut s = Store::load(dir.join("connections.json")).unwrap();
        for i in 1..=3 {
            s.upsert(Connection { username: "old".into(), password: Some("AA".into()), sound: true, ..conn(&format!("c{i}"), "h") });
        }
        s.save().unwrap();
        assert!(s.backups().is_empty());
        s.save().unwrap(); // 內容沒變就不產生備份
        assert!(s.backups().is_empty());
        let original = s.connections.clone();

        let edit = Batch { username: Some(" new ".into()), password: Some(Some("BB".into())), sound: Some(false), scale: Some(150), ..Default::default() };
        assert_eq!(s.batch(&BTreeSet::from([1, 3, 99]), &edit).unwrap(), 2);
        assert_eq!(s.connections[1], original[1]);
        for i in [0, 2] {
            let expected = Connection { username: "new".into(), password: Some("BB".into()), sound: false, scale: 150, ..original[i].clone() };
            assert_eq!(s.connections[i], expected);
        }
        let before = s.connections.clone();
        assert!(s.batch(&BTreeSet::from([1, 2]), &Batch { group: Some("a\nb".into()), ..Default::default() }).is_err());
        assert_eq!(s.connections, before);
        assert_eq!(s.batch(&BTreeSet::from([2]), &Batch { password: Some(None), ..Default::default() }).unwrap(), 1);
        assert_eq!(s.connections[1].password, None);

        s.save().unwrap();
        let list = s.backups();
        assert_eq!((list.len(), list[0].2), (1, 3));
        let changed = s.connections.clone();
        s.restore(&list[0].0).unwrap();
        assert_eq!(s.connections, original);
        assert_eq!(Store::load(dir.join("connections.json")).unwrap().connections, original);
        // 還原前的狀態也有備份
        s.restore(&s.backups()[0].0.clone()).unwrap();
        assert_eq!(s.connections, changed);
        fs::remove_dir_all(&dir).unwrap();
    }
}
