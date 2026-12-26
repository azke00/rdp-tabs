//! 把圖示與版本資訊嵌進 exe。

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    winresource::WindowsResource::new()
        .set_icon("assets/icon.ico")
        .set("ProductName", "RDP Tabs")
        .set("FileDescription", "RDP Tabs")
        .compile()
        .expect("無法嵌入圖示");
}
