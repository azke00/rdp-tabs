//! 自動更新：從 GitHub Releases 查詢新版，下載並驗證後換掉執行檔。
//!
//! 是否可信只看簽章。版本資訊以發佈金鑰簽署，內含執行檔的雜湊，
//! 所以儲存庫或網路被動手腳時，頂多收不到更新，不會換上別人的程式。

use std::{
    error::Error,
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
    ptr,
    time::Duration,
};

use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

use crate::crypto::{from_hex, to_hex};

/// 必須是公開的儲存庫，否則使用者的電腦讀不到
pub const REPO: &str = "https://github.com/azke00/rdp-tabs";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// 每次發佈都要附上的兩個檔案
pub const EXE_NAME: &str = "rdp-tabs.exe";
pub const INFO_NAME: &str = "latest.json";

/// 由 `examples/release.rs` 產生；空白時不檢查更新
const PUBLIC_KEY: &str = include_str!("../assets/update_key.pub");
const MAX_INFO: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    pub size: u64,
    pub sha256: String,
    pub notes: String,
}

/// `latest.json` 的內容。簽章的對象是 `release` 的原文，不受 JSON 排版影響。
#[derive(Serialize, Deserialize)]
struct Signed {
    release: String,
    signature: String,
}

impl Release {
    pub fn new(version: &str, exe: &[u8], notes: &str) -> Self {
        Self { version: version.into(), size: exe.len() as u64, sha256: to_hex(&Sha256::digest(exe)), notes: notes.into() }
    }

    pub fn sign(&self, key: &SigningKey) -> Result<String, String> {
        let release = serde_json::to_string(self).map_err(|e| e.to_string())?;
        let signature = to_hex(&key.sign(release.as_bytes()).to_bytes());
        serde_json::to_string_pretty(&Signed { release, signature }).map_err(|e| e.to_string())
    }

    pub fn verify(text: &[u8], key: &VerifyingKey) -> Result<Self, String> {
        let bad = |_| "版本資訊的格式錯誤".to_owned();
        let signed: Signed = serde_json::from_slice(text).map_err(bad)?;
        from_hex(&signed.signature)
            .and_then(|s| Signature::from_slice(&s).ok())
            .filter(|s| key.verify_strict(signed.release.as_bytes(), s).is_ok())
            .ok_or("版本資訊的簽章不正確")?;
        serde_json::from_str(&signed.release).map_err(bad)
    }
}

/// 更新的來源與驗證用的公鑰
#[derive(Clone)]
pub struct Source {
    pub url: String,
    pub key: VerifyingKey,
}

impl Source {
    /// 尚未設定公鑰時為 None。
    pub fn official() -> Option<Self> {
        Some(Self { url: REPO.into(), key: public_key()? })
    }

    /// 有比 `current` 新的版本時回傳它。會等待網路，不可在介面執行緒呼叫。
    pub fn check(&self, current: &str) -> Result<Option<Release>, String> {
        let text = fetch(&format!("{}/releases/latest/download/{INFO_NAME}", self.url), MAX_INFO, |_| {})?;
        let release = Release::verify(&text, &self.key)?;
        let (new, current) = (parse_version(&release.version), parse_version(current));
        Ok((new.ok_or("版本資訊的版號錯誤")? > current.ok_or("目前的版號錯誤")?).then_some(release))
    }

    /// 下載並驗證執行檔，放在 `exe` 旁邊等待 `swap`。`progress` 收到已下載的位元組數。
    pub fn download(&self, release: &Release, exe: &Path, progress: impl FnMut(u64)) -> Result<(), String> {
        let url = format!("{}/releases/download/v{}/{EXE_NAME}", self.url, release.version);
        let data = fetch(&url, release.size, progress)?;
        if to_hex(&Sha256::digest(&data)) != release.sha256 {
            return Err("下載的檔案與發佈的內容不符，沒有更新".into());
        }
        let path = staged(exe);
        File::create(&path)
            // 先確實寫入磁碟，避免換檔後斷電留下不完整的執行檔
            .and_then(|mut f| f.write_all(&data).and_then(|()| f.sync_all()))
            .map_err(|e| {
                let _ = fs::remove_file(&path);
                format!("無法寫入 {}：{e}", path.display())
            })
    }
}

pub fn public_key() -> Option<VerifyingKey> {
    parse_public_key(PUBLIC_KEY)
}

pub fn parse_public_key(text: &str) -> Option<VerifyingKey> {
    VerifyingKey::from_bytes(&from_hex(text.trim())?.try_into().ok()?).ok()
}

/// 換上 `download` 準備好的執行檔，原本的留作 `.old.exe`。
///
/// Windows 不能覆寫執行中的程式，但可以改名，因此不必先關閉程式。
pub fn swap(exe: &Path) -> Result<(), String> {
    let (new, old) = (staged(exe), exe.with_extension("old.exe"));
    let result = fs::rename(exe, &old).and_then(|()| {
        fs::rename(&new, exe).inspect_err(|_| {
            let _ = fs::rename(&old, exe);
        })
    });
    result.map_err(|e| {
        let _ = fs::remove_file(&new);
        format!("無法替換 {}：{e}。請關閉其他 RDP Tabs 視窗，並確認您能寫入這個資料夾。", exe.display())
    })
}

/// 以預設瀏覽器開啟下載頁。
pub fn open_download_page() {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, url) = (wide("open"), wide(&format!("{REPO}/releases/latest")));
    // SAFETY: 兩個字串都以 0 結尾，且在呼叫期間有效；其餘參數可為空。
    unsafe { ShellExecuteW(ptr::null_mut(), verb.as_ptr(), url.as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL) };
}

fn staged(exe: &Path) -> PathBuf {
    exe.with_extension("new")
}

/// 只接受 `主.次.修`，與 Cargo.toml 的寫法相同。
fn parse_version(text: &str) -> Option<[u32; 3]> {
    let parts: Vec<u32> = text.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    parts.try_into().ok()
}

fn fetch(url: &str, limit: u64, mut progress: impl FnMut(u64)) -> Result<Vec<u8>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let client = reqwest::Client::builder()
            .user_agent("rdp-tabs")
            .connect_timeout(Duration::from_secs(10))
            // 不限制總時間，網路慢時仍能下載完
            .read_timeout(Duration::from_secs(30))
            .build()
            .map_err(describe)?;
        let mut response = client.get(url).send().await.and_then(|r| r.error_for_status()).map_err(describe)?;
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(describe)? {
            data.extend_from_slice(&chunk);
            if data.len() as u64 > limit {
                return Err("下載的檔案比預期的大".into());
            }
            progress(data.len() as u64);
        }
        Ok(data)
    })
}

/// reqwest 的訊息只有最外層，真正的原因在 source 裡。
fn describe(e: reqwest::Error) -> String {
    if let Some(status) = e.status() {
        return format!("下載失敗：伺服器回應 {status}");
    }
    if e.is_timeout() {
        return "下載失敗：連線逾時".into();
    }
    let mut cause: &dyn Error = &e;
    while let Some(next) = cause.source() {
        cause = next;
    }
    format!("下載失敗：{cause}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(parse_version("0.10.0") > parse_version("0.9.9"));
        assert!(parse_version("1.0.0") > parse_version("0.99.99"));
        for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "v1.2.3", "1.2.3-rc1", "1.2.3/.."] {
            assert_eq!(parse_version(bad), None, "{bad}");
        }
        assert!(parse_version(CURRENT).is_some());
    }

    #[test]
    fn rejects_altered_or_foreign_release() {
        let (key, other) = (SigningKey::from_bytes(&[1; 32]), SigningKey::from_bytes(&[2; 32]));
        let release = Release::new("1.2.3", b"exe", "修正「貼上」");
        let text = release.sign(&key).unwrap();
        assert_eq!(Release::verify(text.as_bytes(), &key.verifying_key()).unwrap(), release);
        assert!(Release::verify(text.as_bytes(), &other.verifying_key()).is_err());
        let altered = text.replace("1.2.3", "1.2.4");
        assert_ne!(altered, text);
        assert!(Release::verify(altered.as_bytes(), &key.verifying_key()).is_err());
        assert!(Release::verify(b"<html>", &key.verifying_key()).is_err());
    }

    #[test]
    fn bundled_key_is_blank_or_valid() {
        assert!(PUBLIC_KEY.trim().is_empty() || public_key().is_some());
    }
}
