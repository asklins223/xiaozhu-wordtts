//! 浏览器连接断开的统一判定。

pub(crate) fn is_disconnect_error(error: &anyhow::Error) -> bool {
    // Windows 的 WSAECONNRESET/WSAECONNABORTED 文案随系统语言变化，必须按类型判断。
    let typed = error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
            use std::io::ErrorKind::*;
            matches!(
                io.kind(),
                ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof | NotConnected
            )
        }) || cause
            .downcast_ref::<tungstenite::Error>()
            .is_some_and(|ws| {
                matches!(
                    ws,
                    tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed
                ) || matches!(
                    ws,
                    tungstenite::Error::Protocol(
                        tungstenite::error::ProtocolError::ResetWithoutClosingHandshake
                    )
                )
            })
    });
    if typed {
        return true;
    }
    let text = format!("{error:#}").to_lowercase();
    [
        "cdp",
        "connection reset",
        "connection closed",
        "closed connection",
        "connection aborted",
        "broken pipe",
        "unexpected end of file",
        "unexpected eof",
        "early eof",
        "websocket",
        "browser",
        "chromium",
        "session with given id not found",
        "target closed",
        "浏览器已关闭",
        "时断开",
        "已断开",
        "连接外部浏览器",
        "连接浏览器调试端口",
        "浏览器调试端口",
        "浏览器进程在调试端口就绪前退出",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}
