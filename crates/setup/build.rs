use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=WORDTTS_SETUP_PAYLOAD");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let payload = if let Some(path) = env::var_os("WORDTTS_SETUP_PAYLOAD") {
        let path = fs::canonicalize(path).expect("找不到 Velopack 安装组件");
        assert!(path.is_file(), "Velopack 安装组件必须是文件");
        println!("cargo:rerun-if-changed={}", path.display());
        path
    } else {
        // 普通工作区构建只编译向导，打包脚本另行嵌入安装组件。
        let path = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("empty-payload");
        fs::write(&path, []).expect("无法初始化安装组件");
        path
    };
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
