//! 手動試用：`cargo run --example test_server`，再以本程式連到 127.0.0.1:33890。
//! 帳號密碼定義在 tests/support/mod.rs。只接受本機連線。

#[path = "../tests/support/mod.rs"]
mod support;

fn main() {
    let (addr, log) = support::spawn(([127, 0, 0, 1], 33890).into());
    println!("listening on {addr}");
    loop {
        std::thread::sleep(std::time::Duration::from_millis(200));
        for line in log.lock().unwrap().drain(..) {
            println!("{line}");
        }
    }
}
