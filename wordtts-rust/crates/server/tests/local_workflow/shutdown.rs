use super::*;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::process::ExitStatus;

fn terminate(pid: u32) -> Result<()> {
    let status = Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .status()?;
    ensure!(status.success(), "无法向子进程发送 SIGTERM");
    Ok(())
}

fn wait_exit(child: &mut Child, timeout: Duration) -> Result<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        ensure!(Instant::now() < deadline, "后端没有在 {timeout:?} 内退出");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn connect(endpoint: &Endpoint) -> Result<TcpStream> {
    let stream = TcpStream::connect(endpoint.address)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    Ok(stream)
}

fn read_response(stream: &mut TcpStream) -> Result<String> {
    let mut data = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        let read = stream.read(&mut buffer)?;
        ensure!(read > 0, "连接提前关闭");
        data.extend_from_slice(&buffer[..read]);
        let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if data.len() >= end + 4 + length {
            return Ok(String::from_utf8_lossy(&data).into_owned());
        }
    }
}

#[test]
fn closing_client_connections_keeps_the_backend_resident() -> Result<()> {
    let mut server = Server::start()?;
    let endpoint = server.endpoint.clone().context("缺少 endpoint")?;
    {
        let mut stream = connect(&endpoint)?;
        let request = format!(
            "GET /api/v1/health HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
            endpoint.address, endpoint.token
        );
        stream.write_all(request.as_bytes())?;
        let response = read_response(&mut stream)?;
        ensure!(response.contains("\"version\""), "健康检查响应异常");
    }
    std::thread::sleep(Duration::from_millis(250));
    ensure!(
        server.child.as_mut().unwrap().try_wait()?.is_none(),
        "客户端断开后后端不应退出"
    );
    ensure!(
        server.directory.path().join(ENDPOINT_FILE).is_file(),
        "常驻服务不应清理 endpoint.json"
    );
    let health: Health = json(server.get("/health")?)?;
    ensure!(health.version == API_VERSION, "常驻服务不可用");
    Ok(())
}

#[test]
fn sigterm_stops_idle_backend_and_releases_the_data_directory() -> Result<()> {
    let mut server = Server::start()?;
    let endpoint_file = server.directory.path().join(ENDPOINT_FILE);
    ensure!(endpoint_file.is_file(), "endpoint.json 未写入");
    let started = Instant::now();
    terminate(server.child.as_ref().unwrap().id())?;
    let status = wait_exit(server.child.as_mut().unwrap(), Duration::from_secs(10))?;
    server.child = None;
    ensure!(status.success(), "空闲后端退出状态异常: {status}");
    ensure!(
        started.elapsed() < Duration::from_secs(5),
        "空闲后端退出过慢"
    );
    ensure!(!endpoint_file.exists(), "退出后 endpoint.json 未清理");
    server.restart()?;
    let health: Health = json(server.get("/health")?)?;
    ensure!(health.version == API_VERSION, "同目录重启后健康检查异常");
    Ok(())
}

#[test]
fn sigterm_closes_an_idle_keep_alive_connection() -> Result<()> {
    let mut server = Server::start()?;
    let endpoint = server.endpoint.clone().context("缺少 endpoint")?;
    let mut stream = connect(&endpoint)?;
    let request = format!(
        "GET /api/v1/health HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nConnection: keep-alive\r\n\r\n",
        endpoint.address, endpoint.token
    );
    stream.write_all(request.as_bytes())?;
    let response = read_response(&mut stream)?;
    ensure!(response.contains("\"version\""), "keep-alive 响应异常");
    let endpoint_file = server.directory.path().join(ENDPOINT_FILE);
    terminate(server.child.as_ref().unwrap().id())?;
    let status = wait_exit(server.child.as_mut().unwrap(), Duration::from_secs(10))?;
    server.child = None;
    ensure!(status.success(), "空闲 KeepAlive 时退出状态异常: {status}");
    ensure!(!endpoint_file.exists(), "退出后 endpoint.json 未清理");
    let mut buffer = [0_u8; 64];
    let read = stream.read(&mut buffer).unwrap_or(0);
    ensure!(read == 0, "SIGTERM 后 keep-alive 连接未关闭");
    server.restart()?;
    Ok(())
}

#[test]
fn sigterm_bounds_an_unfinished_request_and_releases_the_data_directory() -> Result<()> {
    let mut server = Server::start()?;
    let endpoint = server.endpoint.clone().context("缺少 endpoint")?;
    let mut stream = connect(&endpoint)?;
    let request = format!(
        "POST /api/v1/jobs?filename=slow.docx HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/octet-stream\r\nContent-Length: 65536\r\nConnection: keep-alive\r\n\r\n",
        endpoint.address, endpoint.token
    );
    stream.write_all(request.as_bytes())?;
    stream.write_all(b"PK\x03\x04partial")?;
    stream.flush()?;
    std::thread::sleep(Duration::from_millis(300));
    let endpoint_file = server.directory.path().join(ENDPOINT_FILE);
    let started = Instant::now();
    terminate(server.child.as_ref().unwrap().id())?;
    // 超时分支退出前仍持有 server.lock：同目录第二个实例必须被拒绝。
    let second = Command::new(env!("CARGO_BIN_EXE_wordtts-server"))
        .env("WORDTTS_DATA_DIR", server.directory.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()?;
    ensure!(!second.status.success(), "旧进程退出前锁必须保持");
    ensure!(
        String::from_utf8_lossy(&second.stderr).contains("已有 WordTTS 后端运行"),
        "第二个实例的失败原因异常: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let status = wait_exit(server.child.as_mut().unwrap(), Duration::from_secs(15))?;
    server.child = None;
    ensure!(
        started.elapsed() < Duration::from_secs(12),
        "在途请求时后端退出超时（在途客户端仍未断开）"
    );
    ensure!(status.success(), "在途请求时退出状态异常: {status}");
    ensure!(!endpoint_file.exists(), "退出后 endpoint.json 未清理");
    server.restart()?;
    let health: Health = json(server.get("/health")?)?;
    ensure!(health.version == API_VERSION, "同目录重启后健康检查异常");
    let _ = stream.shutdown(Shutdown::Both);
    Ok(())
}
