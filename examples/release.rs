//! 發佈新版用的工具，不會上傳任何東西。
//!
//! - 只做一次：`cargo run --example release -- keygen` 產生簽章金鑰
//! - 每次發佈：`cargo run --example release -- pack "更新說明"` 編譯並簽署要上傳的檔案

use std::{env, fs, io::Write as _, path::{Path, PathBuf}, process::Command};

use ed25519_dalek::SigningKey;
use rdp_tabs::{
    crypto::{from_hex, to_hex},
    update::{CURRENT, EXE_NAME, INFO_NAME, REPO, Release, parse_public_key},
};

type Result<T> = std::result::Result<T, String>;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["keygen"] => keygen(),
        ["pack", notes] => pack(notes),
        _ => Err("用法：release keygen，或 release pack \"更新說明\"".into()),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

/// 在專案之外，不會被提交
fn private_path() -> Result<PathBuf> {
    let home = env::var_os("USERPROFILE").ok_or("找不到使用者資料夾")?;
    Ok(Path::new(&home).join(".rdp-tabs").join("update_key.private"))
}

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// 從檔案讀取，不用編譯時的內容：剛產生金鑰時兩者可能不同
fn public_text() -> Result<String> {
    let path = root().join("assets/update_key.pub");
    fs::read_to_string(&path).map_err(|e| format!("無法讀取 {}：{e}", path.display()))
}

fn keygen() -> Result<()> {
    let private = private_path()?;
    if !public_text()?.trim().is_empty() {
        return Err("assets/update_key.pub 已經有公鑰。換掉它之後，已發出去的版本都無法再自動更新。".into());
    }
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).map_err(|e| e.to_string())?;
    let key = SigningKey::from_bytes(&seed);
    fs::create_dir_all(private.parent().unwrap()).map_err(|e| e.to_string())?;
    // 已經存在時失敗，不覆寫舊的私鑰
    fs::File::create_new(&private)
        .and_then(|mut f| f.write_all(to_hex(&seed).as_bytes()))
        .map_err(|e| format!("無法建立 {}：{e}", private.display()))?;
    fs::write(root().join("assets/update_key.pub"), to_hex(key.verifying_key().as_bytes()) + "\n").map_err(|e| e.to_string())?;
    println!("私鑰：{}", private.display());
    println!("公鑰：assets/update_key.pub（需要提交）");
    println!("請另外備份私鑰。遺失後，已發出去的版本都無法再自動更新；外流則會讓別人能簽署更新。");
    Ok(())
}

fn pack(notes: &str) -> Result<()> {
    let private = private_path()?;
    let seed = fs::read_to_string(&private).map_err(|e| format!("無法讀取私鑰 {}：{e}", private.display()))?;
    let seed = from_hex(seed.trim()).and_then(|s| s.try_into().ok()).ok_or("私鑰的格式錯誤")?;
    let key = SigningKey::from_bytes(&seed);
    if parse_public_key(&public_text()?) != Some(key.verifying_key()) {
        return Err("私鑰與 assets/update_key.pub 不是同一組，簽出來的更新不會被接受".into());
    }
    let changes = run("git", &["status", "--short"])?;
    if !changes.is_empty() {
        return Err(format!("還有未提交的變更，請先提交，才能從標籤找回發佈的原始碼：\n{changes}"));
    }
    let tag = format!("v{CURRENT}");
    if !run("git", &["tag", "--list", &tag])?.is_empty() {
        return Err(format!("{tag} 已經發佈過，請先修改 Cargo.toml 的 version 並提交"));
    }

    let built = Command::new(env!("CARGO")).args(["build", "--release", "--bin", "rdp-tabs"]).current_dir(root()).status();
    if !built.map_err(|e| format!("無法執行 cargo：{e}"))?.success() {
        return Err("編譯失敗".into());
    }
    let target = env::var_os("CARGO_TARGET_DIR").map_or_else(|| root().join("target"), PathBuf::from);
    let exe = fs::read(target.join("release").join(EXE_NAME)).map_err(|e| format!("無法讀取編譯結果：{e}"))?;
    let info = Release::new(CURRENT, &exe, notes).sign(&key)?;
    let dir = target.join("publish");
    fs::create_dir_all(&dir)
        .and_then(|()| fs::write(dir.join(EXE_NAME), &exe))
        .and_then(|()| fs::write(dir.join(INFO_NAME), info))
        .map_err(|e| format!("無法寫入 {}：{e}", dir.display()))?;

    println!("\n{tag} 已準備好。接下來：");
    println!("1. 把這個提交推送到 main，再執行 git tag {tag} 與 git push origin {tag}");
    println!("2. 開啟 {REPO}/releases/new?tag={tag}&title={tag}");
    println!("3. 上傳 {} 裡的 {EXE_NAME} 與 {INFO_NAME}，兩個都要，再發佈", dir.display());
    Ok(())
}

fn run(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program).args(args).current_dir(root()).output().map_err(|e| format!("無法執行 {program}：{e}"))?;
    if !output.status.success() {
        return Err(format!("{program} 失敗：{}", String::from_utf8_lossy(&output.stderr)));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned())
}
