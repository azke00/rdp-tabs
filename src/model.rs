//! 連線資料模型與儲存。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 3389;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Connection {
    pub id: u64,
    pub name: String,
    pub group: String,
    pub host: String,
    pub port: u16,
    /// 可寫成 `網域\使用者` 或 `user@domain`
    pub username: String,
    /// 以 DPAPI 加密的密碼（十六進位）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// 尚未支援；保留欄位是為了不讓需要閘道的連線默默改成直連。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub gateway: String,
    /// 遠端解析度跟隨分頁大小；否則使用 width x height
    pub fit_window: bool,
    pub width: u16,
    pub height: u16,
    pub clipboard: bool,
    pub sound: bool,
    pub admin: bool,
    /// 允許不支援 NLA 的主機（較不安全）
    pub allow_no_nla: bool,
    pub notes: String,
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
            width: 1600,
            height: 900,
            clipboard: true,
            sound: true,
            admin: false,
            allow_no_nla: false,
            notes: String::new(),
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
        write_json(&self.path, &FileData { version: 1, connections: self.connections.clone() })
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

    /// 匯出不含密碼（DPAPI 密文換了電腦或使用者也無法使用）。
    pub fn export(&self, path: &Path) -> Result<(), String> {
        let mut connections = self.connections.clone();
        connections.iter_mut().for_each(|c| c.password = None);
        write_json(path, &FileData { version: 1, connections })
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
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text)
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
        s.export(&out).unwrap();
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
}
