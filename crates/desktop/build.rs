#[cfg(windows)]
fn main() {
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("assets/wordtts.ico");
    resource.set("ProductName", "小猪 WordTTS");
    resource.set("FileDescription", "小猪 WordTTS");
    resource.compile().expect("嵌入 Windows 图标和版本信息失败");
}

#[cfg(not(windows))]
fn main() {}
