fn main() {
    println!("cargo:rerun-if-changed=assets/parlo.ico");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon_with_id("assets/parlo.ico", "1")
        .set("ProductName", "Parlo")
        .set("FileDescription", "Parlo")
        .compile()
        .expect("embedding the icon needs the Windows SDK");
}
