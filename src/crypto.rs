//! 以 Windows DPAPI 保護密碼：只有同一台電腦上的同一個 Windows 使用者能解開。

use std::{fmt::Write, ptr, slice};

use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};

pub fn protect(password: &str) -> Result<String, String> {
    let plain: Vec<u8> = password.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let data = run(plain, true).map_err(|e| format!("密碼加密失敗：{e}"))?;
    Ok(to_hex(&data))
}

pub fn unprotect(hex: &str) -> Result<String, String> {
    let bad = || "已儲存的密碼格式錯誤".to_owned();
    let plain = run(from_hex(hex).ok_or_else(bad)?, false).map_err(|e| format!("無法解開已儲存的密碼：{e}"))?;
    let units: Vec<u16> = plain.chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
    String::from_utf16(&units).map_err(|_| bad())
}

pub fn to_hex(data: &[u8]) -> String {
    let mut hex = String::with_capacity(data.len() * 2);
    for b in data {
        let _ = write!(hex, "{b:02X}");
    }
    hex
}

pub fn from_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.is_ascii() || hex.len() % 2 != 0 {
        return None;
    }
    (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).collect()
}

fn run(mut data: Vec<u8>, encrypt: bool) -> std::io::Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_mut_ptr() };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: ptr::null_mut() };
    // SAFETY: input 指向有效緩衝區；成功時 output 由系統配置，複製後以 LocalFree 釋放。
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &input, ptr::null(), ptr::null(), ptr::null(), ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN, &mut output,
            )
        } else {
            CryptUnprotectData(
                &input, ptr::null_mut(), ptr::null(), ptr::null(), ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN, &mut output,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let result = slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let hex = protect("P@ss 密碼").unwrap();
        assert_eq!(unprotect(&hex).unwrap(), "P@ss 密碼");
    }

    #[test]
    fn rejects_garbage() {
        for bad in ["zz", "abc", "00FF", "密碼"] {
            assert!(unprotect(bad).is_err(), "{bad}");
        }
    }
}
