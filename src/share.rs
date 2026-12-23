//! 以「分享密碼」加密的連線檔，用來把連線連同密碼交給其他人。
//!
//! 格式：`MAGIC`（含版本）、16 位元組 salt、12 位元組 nonce、AES-256-GCM 密文。
//! 金鑰由分享密碼經 Argon2id 導出。參數固定於版本中，不從檔案讀取，
//! 以免惡意檔案指定過大的記憶體用量。

use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::{Aead, Payload},
};
use argon2::{Algorithm, Argon2, Params, Version};

pub const EXTENSION: &str = "rdptabs";
/// 檔案可能被長期離線猜測，因此要求較長的分享密碼
pub const MIN_PASSPHRASE: usize = 12;

const MAGIC: &[u8] = b"RDPTABS\x01";
const SALT: usize = 16;
const NONCE: usize = 12;
const HEADER: usize = MAGIC.len() + SALT + NONCE;

pub fn is_encrypted(file: &[u8]) -> bool {
    // 不比對版本位元組，讓較新版本的檔案能得到明確的錯誤訊息
    file.starts_with(&MAGIC[..MAGIC.len() - 1])
}

pub fn seal(plain: &[u8], passphrase: &str) -> Result<Vec<u8>, String> {
    let mut file = MAGIC.to_vec();
    file.resize(HEADER, 0);
    getrandom::fill(&mut file[MAGIC.len()..]).map_err(|e| format!("無法產生亂數：{e}"))?;
    let (cipher, nonce) = cipher(&file, passphrase)?;
    let data = cipher
        .encrypt(&nonce.into(), Payload { msg: plain, aad: &file })
        .map_err(|_| "加密失敗")?;
    file.extend(data);
    Ok(file)
}

pub fn open(file: &[u8], passphrase: &str) -> Result<Vec<u8>, String> {
    if !is_encrypted(file) || file.len() < HEADER {
        return Err("不是有效的加密連線檔".into());
    }
    if !file.starts_with(MAGIC) {
        return Err("此檔案由較新的版本建立，請更新 RDP Tabs".into());
    }
    let (header, data) = file.split_at(HEADER);
    let (cipher, nonce) = cipher(header, passphrase)?;
    cipher
        .decrypt(&nonce.into(), Payload { msg: data, aad: header })
        .map_err(|_| "分享密碼錯誤，或檔案已損毀".into())
}

fn cipher(header: &[u8], passphrase: &str) -> Result<(Aes256Gcm, [u8; NONCE]), String> {
    let (salt, nonce) = header[MAGIC.len()..].split_at(SALT);
    let mut key = [0u8; 32];
    Params::new(64 * 1024, 3, 1, Some(key.len()))
        .and_then(|p| Argon2::new(Algorithm::Argon2id, Version::V0x13, p).hash_password_into(passphrase.as_bytes(), salt, &mut key))
        .map_err(|e| format!("無法導出金鑰：{e}"))?;
    let nonce = nonce.try_into().map_err(|_| "檔案格式錯誤")?;
    Ok((Aes256Gcm::new(&key.into()), nonce))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_tampering() {
        let file = seal("機密 secret".as_bytes(), "correct horse 電池").unwrap();
        assert!(is_encrypted(&file));
        assert!(!file.windows(6).any(|w| w == b"secret"));
        assert_eq!(open(&file, "correct horse 電池").unwrap(), "機密 secret".as_bytes());
        assert!(open(&file, "correct horse").is_err());
        // salt、nonce、密文、驗證碼任何一處被改都要拒絕
        for i in [MAGIC.len(), MAGIC.len() + SALT, HEADER, file.len() - 1] {
            let mut bad = file.clone();
            bad[i] ^= 1;
            assert!(open(&bad, "correct horse 電池").is_err(), "byte {i}");
        }
        for n in [0, 8, HEADER, file.len() - 1] {
            assert!(open(&file[..n], "correct horse 電池").is_err(), "len {n}");
        }
        // 每次的 salt 與 nonce 都不同
        assert_ne!(file, seal("機密 secret".as_bytes(), "correct horse 電池").unwrap());
    }

    #[test]
    fn newer_version_is_reported() {
        let mut file = seal(b"x", "p").unwrap();
        file[MAGIC.len() - 1] = 2;
        assert!(is_encrypted(&file));
        assert!(open(&file, "p").unwrap_err().contains("較新"));
    }
}
