use std::{
    ffi::c_void,
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    ptr,
    sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

use serde::{de::DeserializeOwned, Deserialize};
use serde_json::json;
use tauri::Url;
use windows_sys::Win32::Networking::WinHttp::*;

use crate::network::with_http_worker;

const PREFIX: &str = "/api/v1";
const HELPERS: &str = concat!(include_str!("../../../scripts/windows-http.ps1"), "\n", r#"
[Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
while ($null -ne ($line = [Console]::ReadLine()))
{
    $reply = @{ Status = 0 }
    try
    {
        $request = ConvertFrom-Json -InputObject $line
        if ($request.Method -eq 'PROXY')
        {
            $reply = @{ Status = 200; Text = (Get-LiteProxy ([uri]$request.Url)) }
        }
        else
        {
            $headers = @{ Authorization = ('Bearer ' + $request.Secret); Accept = 'application/json' }
            if ($request.Body) { $headers['Content-Type'] = 'application/json; charset=utf-8' }
            $reply = Invoke-LiteHttpRequest -Uri $request.Url -Method $request.Method -Headers $headers -Body $request.Body -TimeoutMs 8000
        }
    }
    catch {}
    $json = ConvertTo-Json -Compress -InputObject $reply
    [Console]::WriteLine((ConvertTo-Json -Compress -InputObject $json))
}
"#);

#[derive(Deserialize)]
struct Reply
{
    #[serde(rename = "Status")]
    status: u16,
    #[serde(rename = "Text")]
    text: Option<String>,
}

fn exchange(base: &str, method: &str, path: &str, secret: &str, body: Option<&str>) -> Result<Reply, String>
{
    let input = json!({
        "Url": format!("{base}{PREFIX}{path}"), "Method": method, "Secret": secret, "Body": body,
    });
    with_http_worker(HELPERS, Instant::now() + Duration::from_secs(12), |worker| worker.request_json(&input))
        .and_then(|reply| serde_json::from_value(reply).ok()).ok_or_else(|| "unreachable".into())
}

pub(crate) fn request<T: DeserializeOwned>(
    base: &str, method: &str, path: &str, secret: &str, body: Option<&str>,
) -> Result<T, String>
{
    let reply = exchange(base, method, path, secret, body)?;
    match reply.status
    {
        200 => serde_json::from_str::<T>(reply.text.as_deref().unwrap_or_default()).map_err(|_| "incompatible".into()),
        401 => Err("unauthorized".into()),
        403 => Err("titlesUnavailable".into()),
        404 => Err("incompatible".into()),
        409 => Err("conflict".into()),
        413 => Err("tooLarge".into()),
        0 => Err("unreachable".into()),
        _ => Err("serverError".into()),
    }
}

pub(crate) struct Stream
{
    pub events: mpsc::Receiver<u64>,
    cancel: Arc<AtomicBool>,
}

impl Stream
{
    pub fn start(base: String, secret: String) -> Self
    {
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let (sender, events) = mpsc::channel();
        thread::spawn(move || {
            let proxy = exchange(&base, "PROXY", "/stats/stream", "", None);
            let Ok(Reply { status: 200, text: route }) = proxy else { return };
            if stop.load(Ordering::Relaxed) { return; }
            let Ok(url) = format!("{base}{PREFIX}/stats/stream").parse::<Url>() else { return };
            let proxy = route.as_deref().filter(|value| *value != "DIRECT").map(str::parse::<Url>).transpose();
            let Ok(proxy) = proxy else { return };
            let mut lines = Lines::new(sender);
            if let Some(proxy) = proxy.as_ref().filter(|url| url.scheme() != "http" || !url.username().is_empty() || url.password().is_some())
            {
                curl_stream(&url, &secret, proxy, &stop, &mut lines);
            }
            else
            {
                winhttp_stream(&url, &secret, route.as_deref() == Some("DIRECT"), proxy.as_ref(), &stop, &mut lines);
            }
        });
        Self { events, cancel }
    }
}

impl Drop for Stream
{
    fn drop(&mut self) { self.cancel.store(true, Ordering::Relaxed); }
}

struct Lines
{
    pending: Vec<u8>,
    revision: Option<u64>,
    sender: mpsc::Sender<u64>,
}

impl Lines
{
    fn new(sender: mpsc::Sender<u64>) -> Self { Self { pending: Vec::new(), revision: None, sender } }

    fn push(&mut self, bytes: &[u8]) -> bool
    {
        for &byte in bytes
        {
            if byte != b'\n'
            {
                if self.pending.len() == 4096 { return false; }
                self.pending.push(byte);
                continue;
            }
            let line = self.pending.strip_suffix(b"\r").unwrap_or(&self.pending);
            if line.is_empty()
            {
                if let Some(revision) = self.revision.take()
                {
                    if self.sender.send(revision).is_err() { return false; }
                }
            }
            else if let Some(value) = line.strip_prefix(b"data:")
            {
                self.revision = std::str::from_utf8(value).ok().and_then(|value| value.trim().parse().ok());
            }
            self.pending.clear();
        }
        true
    }
}

struct Handle(*mut c_void);

impl Handle
{
    fn new(handle: *mut c_void) -> Option<Self> { (!handle.is_null()).then_some(Self(handle)) }
}

impl Drop for Handle
{
    fn drop(&mut self) { unsafe { WinHttpCloseHandle(self.0); } }
}

fn wide(value: &str) -> Vec<u16> { value.encode_utf16().chain([0]).collect() }

fn winhttp_stream(
    url: &Url, secret: &str, direct: bool, proxy: Option<&Url>, stop: &AtomicBool, lines: &mut Lines,
) -> Option<()>
{
    let proxy_address = proxy.map(|proxy| wide(&format!("{}:{}", proxy.host_str().unwrap_or_default(), proxy.port().unwrap_or(80))));
    let access = if proxy_address.is_some() { WINHTTP_ACCESS_TYPE_NAMED_PROXY }
        else if direct { WINHTTP_ACCESS_TYPE_NO_PROXY } else { WINHTTP_ACCESS_TYPE_DEFAULT_PROXY };
    let headers = wide(&format!("Accept: text/event-stream\r\nAuthorization: Bearer {secret}\r\n"));
    let host = wide(url.host_str()?);
    let port = url.port_or_known_default()?;
    let path = wide(url.path());
    let agent = wide("Token Monitor Lite");
    // This reader owns the handles. Its receive deadline bounds a stalled stream after cancellation.
    unsafe {
        let session = Handle::new(WinHttpOpen(agent.as_ptr(), access, proxy_address.as_ref().map_or(ptr::null(), |s| s.as_ptr()), ptr::null(), 0))?;
        if WinHttpSetTimeouts(session.0, 8_000, 8_000, 8_000, 45_000) == 0 { return None; }
        let connection = Handle::new(WinHttpConnect(session.0, host.as_ptr(), port, 0))?;
        let flags = if url.scheme() == "https" { WINHTTP_FLAG_SECURE } else { 0 };
        let request = Handle::new(WinHttpOpenRequest(connection.0, ptr::null(), path.as_ptr(), ptr::null(), ptr::null(), ptr::null(), flags))?;
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        if WinHttpSetOption(request.0, WINHTTP_OPTION_REDIRECT_POLICY, (&policy as *const u32).cast(), 4) == 0
            || WinHttpSendRequest(request.0, headers.as_ptr(), u32::MAX, ptr::null(), 0, 0, 0) == 0
            || WinHttpReceiveResponse(request.0, ptr::null_mut()) == 0
        {
            return None;
        }
        let mut status = 0u32;
        let mut length = 4u32;
        if WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, ptr::null(),
            (&mut status as *mut u32).cast(), &mut length, ptr::null_mut()) == 0 || status != 200
        {
            return None;
        }
        let mut content_type = [0u16; 128];
        let mut length = std::mem::size_of_val(&content_type) as u32;
        if WinHttpQueryHeaders(request.0, WINHTTP_QUERY_CONTENT_TYPE, ptr::null(), content_type.as_mut_ptr().cast(),
            &mut length, ptr::null_mut()) == 0
            || !String::from_utf16_lossy(&content_type[..length as usize / 2]).starts_with("text/event-stream")
        {
            return None;
        }
        let mut buffer = [0u8; 4096];
        while !stop.load(Ordering::Relaxed)
        {
            let mut available = 0;
            if WinHttpQueryDataAvailable(request.0, &mut available) == 0 || available == 0 { break; }
            let mut count = 0;
            if WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), available.min(buffer.len() as u32), &mut count) == 0
                || count == 0 || !lines.push(&buffer[..count as usize])
            {
                break;
            }
        }
    }
    Some(())
}

fn curl_stream(url: &Url, secret: &str, proxy: &Url, stop: &AtomicBool, lines: &mut Lines)
{
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    let Some(system_root) = std::env::var_os("SystemRoot") else { return };
    let curl = PathBuf::from(system_root).join("System32/curl.exe");
    let mut routes = vec![proxy.as_str().to_string()];
    if proxy.scheme() == "socks5" { routes.push(proxy.as_str().replacen("socks5:", "socks5h:", 1)); }
    for route in routes
    {
        if stop.load(Ordering::Relaxed) { return; }
        let child = Command::new(&curl).args([
            "-q", "--config", "-", "--silent", "--fail", "--no-buffer", "--connect-timeout", "8", "--noproxy", "", "--", url.as_str()
        ]).env("HTTPS_PROXY", route).env_remove("NO_PROXY").creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
        let Ok(mut child) = child else { return };
        let mut input = child.stdin.take().expect("curl stdin");
        let escaped = secret.replace('\\', "\\\\").replace('"', "\\\"");
        let sent = writeln!(input, "header = \"Authorization: Bearer {escaped}\"\nheader = \"Accept: text/event-stream\"");
        drop(input);
        let mut output = child.stdout.take().expect("curl stdout");
        let (sender, receiver) = mpsc::sync_channel(2);
        let reader = thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(size) = output.read(&mut buffer)
            {
                if size == 0 || sender.send(buffer[..size].to_vec()).is_err() { break; }
            }
        });
        let mut received = false;
        let mut last = Instant::now();
        while sent.is_ok() && !stop.load(Ordering::Relaxed) && last.elapsed() < Duration::from_secs(45)
        {
            match receiver.recv_timeout(Duration::from_secs(1))
            {
                Ok(bytes) =>
                {
                    received = true;
                    last = Instant::now();
                    if !lines.push(&bytes) { break; }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        drop(receiver);
        let _ = child.kill();
        let _ = child.wait();
        let _ = reader.join();
        if received { return; }
    }
}

#[cfg(test)]
mod tests
{
    use super::*;

    #[test]
    fn sse_revisions_wait_for_the_event_boundary()
    {
        let (tx, rx) = mpsc::channel();
        let mut lines = Lines::new(tx);
        assert!(lines.push(b": hb\n\nevent: revision\r\ndata: 12\r"));
        assert!(rx.try_recv().is_err());
        assert!(lines.push(b"\n\r\ndata: 13\n\n"));
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [12, 13]);
    }

    #[test]
    fn native_reader_streams_a_loopback_revision()
    {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api/v1/stats/stream", listener.local_addr().unwrap()).parse().unwrap();
        let server = thread::spawn(move || {
            let (mut connection, _) = listener.accept().unwrap();
            connection.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut headers = [0; 4096];
            let _ = connection.read(&mut headers).unwrap();
            connection.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: revision\ndata: 7\n\n").unwrap();
        });
        let (tx, rx) = mpsc::channel();
        winhttp_stream(&url, "a-test-only-token", true, None, &AtomicBool::new(false), &mut Lines::new(tx)).unwrap();
        assert_eq!(rx.try_recv().unwrap(), 7);
        server.join().unwrap();
    }

    #[test]
    fn shared_proxy_worker_sends_the_hub_key_and_consent_body()
    {
        use std::{io::{BufRead, BufReader}, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut connection, _) = listener.accept().unwrap();
            connection.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(&mut connection);
            let mut headers = String::new();
            loop
            {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" { break; }
                headers.push_str(&line);
            }
            let mut body = [0; 17];
            reader.read_exact(&mut body).unwrap();
            assert!(headers.starts_with("PUT /api/v1/devices/test/title-consent HTTP/1.1"));
            assert!(headers.to_ascii_lowercase().contains("authorization: bearer a-test-only-token"));
            assert_eq!(&body, br#"{"enabled":false}"#);
            connection.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 14\r\nConnection: close\r\n\r\n{\"grant\":null}").unwrap();
        });
        let reply: serde_json::Value = request(&url, "PUT", "/devices/test/title-consent",
            "a-test-only-token", Some(r#"{"enabled":false}"#)).unwrap();
        assert_eq!(reply, json!({ "grant": null }));
        server.join().unwrap();
    }
}
