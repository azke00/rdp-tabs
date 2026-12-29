//! 連線設定的自動備份：每次存檔前把舊檔複製到 `backups` 資料夾。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use windows_sys::Win32::System::SystemInformation::GetLocalTime;

/// 保留最近幾份，另外最近幾天每天各留最後一份，
/// 避免短時間內多次存檔把較早的備份全部擠掉
const KEEP_RECENT: usize = 10;
const KEEP_DAYS: usize = 14;

const PREFIX: &str = "connections-";
const SUFFIX: &str = ".json";

pub fn create(file: &Path) -> io::Result<()> {
    if !file.exists() {
        return Ok(());
    }
    let dir = folder(file);
    fs::create_dir_all(&dir)?;
    let stamp = stamp();
    fs::copy(file, dir.join(format!("{PREFIX}{stamp}{SUFFIX}")))?;
    for stamp in expired(&stamps(&dir)) {
        fs::remove_file(dir.join(format!("{PREFIX}{stamp}{SUFFIX}")))?;
    }
    Ok(())
}

/// 由新到舊的 (路徑, 顯示用時間)。
pub fn list(file: &Path) -> Vec<(PathBuf, String)> {
    let dir = folder(file);
    stamps(&dir)
        .into_iter()
        .map(|s| (dir.join(format!("{PREFIX}{s}{SUFFIX}")), label(&s)))
        .collect()
}

/// 顯示用的目前時間。
pub fn now() -> String {
    label(&stamp())
}

/// 目前時間，格式為檔名使用的 `YYYYMMDD-HHMMSS-mmm`。
fn stamp() -> String {
    // SAFETY: SYSTEMTIME 為純數值結構，由系統填入。
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}-{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

fn label(s: &str) -> String {
    format!("{}-{}-{} {}:{}:{}", &s[..4], &s[4..6], &s[6..8], &s[9..11], &s[11..13], &s[13..15])
}

fn folder(file: &Path) -> PathBuf {
    file.with_file_name("backups")
}

/// 只認得本程式產生的檔名，使用者自行放入的檔案不會列出也不會刪除。
fn stamps(dir: &Path) -> Vec<String> {
    let mut list: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some(e.file_name().to_str()?.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?.to_owned()))
        .filter(|s| s.len() == 19 && s.bytes().enumerate().all(|(i, b)| if i == 8 || i == 15 { b == b'-' } else { b.is_ascii_digit() }))
        .collect();
    list.sort_unstable_by(|a, b| b.cmp(a));
    list
}

/// `stamps` 由新到舊排列。
fn expired(stamps: &[String]) -> Vec<&String> {
    let (mut day, mut days) = ("", 0);
    stamps
        .iter()
        .enumerate()
        .filter(|(i, s)| {
            let first_of_day = s[..8] != *day;
            if first_of_day {
                day = &s[..8];
                days += 1;
            }
            *i >= KEEP_RECENT && !(first_of_day && days <= KEEP_DAYS)
        })
        .map(|(_, s)| s)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_recent_and_daily() {
        // 今天存檔 30 次，之前 20 天每天 2 次
        let mut all: Vec<String> = (0..30).map(|i| format!("20261224-1000{i:02}-000")).collect();
        for d in 1..=20 {
            all.extend([format!("202611{d:02}-090000-000"), format!("202611{d:02}-180000-000")]);
        }
        all.sort_unstable_by(|a, b| b.cmp(a));
        let gone = expired(&all);
        let kept: Vec<_> = all.iter().filter(|s| !gone.contains(s)).collect();
        assert_eq!(kept.len(), 10 + 13);
        assert_eq!(kept[0], "20261224-100029-000");
        assert!(kept[10..].iter().all(|s| s.ends_with("-180000-000")));
        assert_eq!(kept[22], "20261108-180000-000");
    }
}
