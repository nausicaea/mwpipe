//! A fake HTTP server for RunPod and the TTS servers on a pod, for the tests of the scripts.

/// A fake HTTP server for RunPod and LocalAI. It answers "METHOD /path" from a table (a route with several
/// answers gives them in order, and then the last one again), sets the cookie `session=admin` or `session=user`
/// on a sign-in, and logs each request as "METHOD /path [cookie] [authorization] body".
pub struct FakeHttp {
    pub url: String,
    requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    pub idempotency_keys: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl FakeHttp {
    pub fn start(answers: Vec<(String, u16, String)>) -> FakeHttp {
        use std::collections::{HashMap, VecDeque};
        use std::io::{BufRead, BufReader, Read, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut table: HashMap<String, VecDeque<(u16, String)>> = HashMap::new();
        for (route, code, body) in answers {
            table.entry(route).or_default().push_back((code, body));
        }
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = requests.clone();
        let idempotency_keys = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let ids = idempotency_keys.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut parts = line.split_whitespace();
                let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
                let (mut length, mut cookie, mut auth, mut agent) = (0, String::new(), String::new(), String::new());
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    let (name, value) = header.split_once(':').unwrap_or((header, ""));
                    match name.to_ascii_lowercase().as_str() {
                        "content-length" => length = value.trim().parse().unwrap_or(0),
                        "cookie" => cookie = format!("[{}] ", value.trim()),
                        "authorization" => auth = format!("[{}] ", value.trim()),
                        "idempotency-key" => ids.lock().unwrap().push(value.trim().to_string()),
                        "user-agent" => agent = value.trim().to_string(),
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let route = format!("{method} {path}");
                log.lock().unwrap().push(format!("{route} {cookie}{auth}{}", String::from_utf8_lossy(&body)));
                let (code, answer) = match table.get_mut(&route) {
                    // as the proxy of RunPod (Cloudflare, error 1010)
                    _ if agent.starts_with("Python-urllib") => (403, CLOUDFLARE_1010.to_string()),
                    Some(list) if list.len() > 1 => list.pop_front().unwrap(),
                    Some(list) => list[0].clone(),
                    None => (404, r#"{"error":"not found"}"#.to_string()),
                };
                // status 0: close the connection without an answer
                if code == 0 {
                    continue;
                }
                let location = if code == 302 { format!("Location: {answer}\r\n") } else { String::new() };
                let session = match path.rsplit_once("/api/auth/") {
                    Some((_, "login")) if code == 200 => "Set-Cookie: session=admin; Path=/; Secure; HttpOnly\r\n",
                    Some((_, "register")) if code == 201 => "Set-Cookie: session=user; Path=/; Secure; HttpOnly\r\n",
                    _ => "",
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                     Connection: close\r\n{location}{session}\r\n{answer}",
                    answer.len()
                );
            }
        });
        FakeHttp { url, requests, idempotency_keys }
    }

    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

/// The answer of the proxy of RunPod to the default User-Agent of urllib.
pub const CLOUDFLARE_1010: &str = r#"{"title":"Error 1010: Access denied","status":403,"detail":"The site owner has blocked access based on your browser's signature."}"#;

/// The voices.toml before the script runs.
pub const OLD_CONFIG: &str = "[tts]\nendpoint = \"https://old111-8080.proxy.runpod.net/v1\"\nname = \"runpod\"\n";
/// The answer of RunPod when no GPU is free.
pub const BUSY: &str = r#"{"detail":"There are no longer any instances available","status":400}"#;

/// The JSON body of the first request to `route`.
pub fn request_body(requests: &[String], route: &str) -> serde_json::Value {
    let line = requests.iter().find(|l| l.starts_with(&format!("{route} "))).unwrap_or_else(|| panic!("{requests:?}"));
    let body = &line[line.find('{').unwrap_or_else(|| panic!("{line}"))..];
    serde_json::from_str(body).unwrap()
}
