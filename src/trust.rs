//! 無法由系統信任鏈驗證的伺服器憑證（多數 RDP 主機使用自簽憑證），
//! 由使用者確認後記住 SHA-256 指紋；日後指紋改變會再次警告。

use std::{collections::BTreeMap, fs, io, path::PathBuf, sync::Mutex};

use sha2::{Digest, Sha256};

pub fn fingerprint(der: &[u8]) -> String {
    Sha256::digest(der).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Trusted,
    Unknown,
    /// 曾信任過另一張憑證
    Changed,
}

pub struct TrustStore {
    path: PathBuf,
    known: Mutex<BTreeMap<String, String>>,
}

impl TrustStore {
    pub fn load(path: PathBuf) -> Result<Self, String> {
        let known = match fs::read_to_string(&path) {
            Ok(t) => serde_json::from_str(&t).map_err(|e| format!("無法解析 {}：{e}", path.display()))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(format!("無法讀取 {}：{e}", path.display())),
        };
        Ok(Self { path, known: Mutex::new(known) })
    }

    pub fn check(&self, server: &str, fingerprint: &str) -> Verdict {
        match self.known.lock().unwrap().get(&server.to_lowercase()) {
            Some(f) if f == fingerprint => Verdict::Trusted,
            Some(_) => Verdict::Changed,
            None => Verdict::Unknown,
        }
    }

    pub fn trust(&self, server: &str, fingerprint: &str) -> Result<(), String> {
        let mut known = self.known.lock().unwrap();
        known.insert(server.to_lowercase(), fingerprint.to_owned());
        crate::model::write_json(&self.path, &*known)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_and_detects_change() {
        let path = std::env::temp_dir().join(format!("rdptabs-trust-{}.json", std::process::id()));
        let (a, b) = (fingerprint(b"a"), fingerprint(b"b"));
        let s = TrustStore::load(path.clone()).unwrap();
        assert_eq!(s.check("Srv:3389", &a), Verdict::Unknown);
        s.trust("Srv:3389", &a).unwrap();
        let s = TrustStore::load(path.clone()).unwrap();
        assert_eq!(s.check("srv:3389", &a), Verdict::Trusted);
        assert_eq!(s.check("srv:3389", &b), Verdict::Changed);
        assert_eq!(s.check("srv:3390", &a), Verdict::Unknown);
        fs::remove_file(path).unwrap();
    }
}
