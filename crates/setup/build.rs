use std::{env, fs, io, path::PathBuf};

use xz2::write::XzEncoder;

fn main() {
    println!("cargo:rerun-if-env-changed=WORDTTS_SETUP_PAYLOAD");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let payload = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("setup-payload.xz");
    if let Some(path) = env::var_os("WORDTTS_SETUP_PAYLOAD") {
        let path = fs::canonicalize(path).expect("找不到 Velopack 安装组件");
        println!("cargo:rerun-if-changed={}", path.display());
        let mut input = fs::File::open(path).expect("无法读取 Velopack 安装组件");
        let output = fs::File::create(&payload).expect("无法写入压缩安装组件");
        let mut compressed = XzEncoder::new(output, 6);
        io::copy(&mut input, &mut compressed).expect("无法压缩 Velopack 安装组件");
        compressed.finish().expect("无法写入压缩安装组件");
    } else {
        // 普通构建和卸载向导不携带安装组件。
        fs::write(&payload, []).expect("无法初始化安装组件");
    }
    println!(
        "cargo:rustc-env=WORDTTS_SETUP_PAYLOAD_PATH={}",
        payload.display()
    );

    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("../desktop/assets/wordtts.ico")
        .compile()
        .expect("无法嵌入安装程序图标");
}
