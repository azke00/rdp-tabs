//! 自動更新的測試：以本機的 HTTP 伺服器代替發佈儲存庫，並實際替換執行中的程式。

use std::{
    collections::HashMap,
    fs,
    io::{BufRead as _, BufReader, Write as _},
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
};

use ed25519_dalek::SigningKey;
use rdp_tabs::update::{self, Release, Source};

const EXE: &[u8] = b"new version";

fn key() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}

/// 依路徑回應固定內容，其餘回 404。
fn serve(files: impl Into<HashMap<&'static str, Vec<u8>>>) -> Source {
    let files = files.into();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let lines: Vec<String> = BufReader::new(&stream).lines().map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
            let path = lines[0].split(' ').nth(1).unwrap();
            let (status, body) = files.get(path).map_or(("404 Not Found", &[][..]), |b| ("200 OK", b));
            let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(body);
        }
    });
    Source { url, key: key().verifying_key() }
}

fn publish(release: &Release, signer: &SigningKey, exe: &[u8]) -> Source {
    serve([
        ("/releases/latest/download/latest.json", release.sign(signer).unwrap().into_bytes()),
        ("/releases/download/v1.2.0/rdp-tabs.exe", exe.to_vec()),
    ])
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rdptabs-update-{name}-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn offers_only_newer_signed_releases() {
    let release = Release::new("1.2.0", EXE, "說明");
    let source = publish(&release, &key(), EXE);
    assert_eq!(source.check("1.1.9").unwrap(), Some(release.clone()));
    assert_eq!(source.check("1.2.0").unwrap(), None);
    assert_eq!(source.check("1.10.0").unwrap(), None);

    let forged = publish(&release, &SigningKey::from_bytes(&[8; 32]), EXE);
    assert!(forged.check("1.1.9").unwrap_err().contains("簽章"));
    assert!(serve([]).check("1.1.9").unwrap_err().contains("404"), "還沒有任何發佈");
}

#[test]
fn downloads_only_the_signed_file() {
    let dir = folder("download");
    let exe = dir.join("rdp-tabs.exe");
    fs::write(&exe, "old version").unwrap();
    let release = Release::new("1.2.0", EXE, "");

    for (altered, reason) in [(&b"bad version"[..], "不符"), (b"new", "不符"), (b"new version plus more", "比預期的大")] {
        let e = publish(&release, &key(), altered).download(&release, &exe, |_| {}).unwrap_err();
        assert!(e.contains(reason), "{e}");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "不留下未驗證的檔案");
    }

    let mut received = 0;
    publish(&release, &key(), EXE).download(&release, &exe, |n| received = n).unwrap();
    assert_eq!(received, EXE.len() as u64);
    assert_eq!(fs::read(&exe).unwrap(), b"old version", "swap 之前不更動執行檔");
    update::swap(&exe).unwrap();
    assert_eq!(fs::read(&exe).unwrap(), EXE);
    assert_eq!(fs::read(dir.join("rdp-tabs.old.exe")).unwrap(), b"old version");

    assert!(update::swap(&exe).is_err(), "沒有準備好的新版");
    assert_eq!(fs::read(&exe).unwrap(), EXE, "失敗時維持原狀");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn replaces_a_running_program() {
    let dir = folder("running");
    let exe = dir.join("rdp-tabs.exe");
    // 會一直等待標準輸入的系統程式
    fs::copy(PathBuf::from(std::env::var_os("WINDIR").unwrap()).join(r"System32\sort.exe"), &exe).unwrap();
    let start = |path: &PathBuf| -> Child { Command::new(path).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap() };
    let release = Release::new("1.2.0", EXE, "");
    let source = publish(&release, &key(), EXE);

    let mut running = start(&exe);
    source.download(&release, &exe, |_| {}).unwrap();
    update::swap(&exe).unwrap();
    assert_eq!(fs::read(&exe).unwrap(), EXE);
    assert!(running.try_wait().unwrap().is_none(), "執行中的舊版不受影響");

    // 舊版還在執行時不能再換一次，且不可弄丟目前的執行檔
    source.download(&release, &exe, |_| {}).unwrap();
    assert!(update::swap(&exe).unwrap_err().contains("關閉其他"));
    assert_eq!(fs::read(&exe).unwrap(), EXE);
    assert!(!dir.join("rdp-tabs.new").exists());

    drop(running.stdin.take());
    running.wait().unwrap();
    source.download(&release, &exe, |_| {}).unwrap();
    update::swap(&exe).unwrap();
    fs::remove_dir_all(dir).unwrap();
}
