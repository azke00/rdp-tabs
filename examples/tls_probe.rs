//! 只做 TLS 交握，檢查用戶端能否與指定的加密套件相容：`tls_probe <連接埠>`
use std::sync::Arc;

#[tokio::main]
async fn main() {
    let port = std::env::args().nth(1).expect("連接埠");
    let tcp = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}")).await.unwrap();
    let accept = Arc::new(|_: &[u8], _: &str, reason: &str| {
        println!("callback: {reason}");
        true
    });
    match ironrdp_tls::upgrade_with_certificate_validation_callback_for_endpoint(tcp, "localhost", "localhost:0", accept).await {
        Ok(_) => println!("OK"),
        Err(e) => println!("FAILED: {e}"),
    }
}
