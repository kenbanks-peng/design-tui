//! A private loopback preview; no filesystem paths or untrusted scripts are served.
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use color_eyre::eyre::{Context, Result};

struct State {
    version: u64,
    html: String,
}

pub struct Server {
    url: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    pub fn start() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").wrap_err("Could not start live preview")?;
        listener.set_nonblocking(true)?;
        let host = listener.local_addr()?.to_string();
        // tempfile supplies a random capability path without adding another dependency.
        let token = tempfile::Builder::new().prefix("design-").tempdir()?;
        let prefix = format!(
            "/{}/",
            token
                .path()
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        );
        let url = format!("http://{host}{prefix}");
        let state = Arc::new(Mutex::new(State {
            version: 0,
            html: String::new(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let shared = state.clone();
        let stopped = stop.clone();
        let worker = thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = serve(&mut stream, &host, &prefix, &shared);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            url,
            state,
            stop,
            worker: Some(worker),
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn publish(&self, html: String) {
        if let Ok(mut state) = self.state.lock() {
            state.version += 1;
            state.html = html;
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn serve(
    stream: &mut TcpStream,
    host: &str,
    prefix: &str,
    state: &Mutex<State>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_millis(250)))?;
    stream.set_write_timeout(Some(Duration::from_millis(500)))?;
    let mut request = Vec::new();
    let mut buffer = [0; 1024];
    while request.len() < 8192 && !request.windows(4).any(|v| v == b"\r\n\r\n") {
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..read]);
    }
    let request = String::from_utf8_lossy(&request);
    let mut lines = request.lines();
    let first = lines.next().unwrap_or_default();
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
    let headers: Vec<_> = lines.filter_map(|line| line.split_once(':')).collect();
    let header = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
    };
    if method != "GET"
        || header("host") != Some(host)
        || header("origin").is_some_and(|v| v != format!("http://{host}"))
        || !path.starts_with(prefix)
    {
        return respond(stream, "404 Not Found", "text/plain", "Not found");
    }
    let route = &path[prefix.len()..];
    if route == "live.js" {
        return respond(
            stream,
            "200 OK",
            "text/javascript; charset=utf-8",
            include_str!("live.js"),
        );
    }
    let Ok(state) = state.lock() else {
        return Ok(());
    };
    if route.starts_with("state?") {
        if route == format!("state?version={}", state.version) {
            return respond(stream, "204 No Content", "application/json", "");
        }
        let json = serde_json::json!({"version": state.version, "html": state.html}).to_string();
        respond(stream, "200 OK", "application/json", &json)
    } else if route.is_empty() {
        let html = state
            .html
            .replace(
                "style-src 'unsafe-inline';",
                "style-src 'unsafe-inline'; script-src 'self'; connect-src 'self';",
            )
            .replace("</body>", "<script src=\"live.js\" defer></script></body>");
        respond(stream, "200 OK", "text/html; charset=utf-8", &html)
    } else {
        respond(stream, "404 Not Found", "text/plain", "Not found")
    }
}

fn respond(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_updates_and_limits_requests_to_private_origin_and_path() {
        let server = Server::start().unwrap();
        let client = reqwest::blocking::Client::new();
        server.publish(crate::preview::render("one", "# One"));
        let page = client.get(server.url()).send().unwrap().text().unwrap();
        assert!(page.contains("one — Design preview"));
        assert!(page.contains("script-src 'self'"));
        assert!(page.contains("src=\"live.js\""));
        assert_eq!(
            client
                .get(format!("{}state?version=1", server.url()))
                .send()
                .unwrap()
                .status(),
            204
        );
        server.publish(crate::preview::render("two", "# Two"));
        let data: serde_json::Value = client
            .get(format!("{}state?version=1", server.url()))
            .send()
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(data["version"], 2);
        assert!(
            data["html"]
                .as_str()
                .unwrap()
                .contains("two — Design preview")
        );
        for request in [
            client.get(server.url()).header("Host", "evil.test"),
            client
                .get(server.url())
                .header("Origin", "https://evil.test"),
            client.post(server.url()),
            client.get(format!("{}../../etc/passwd", server.url())),
        ] {
            assert_eq!(request.send().unwrap().status(), 404);
        }
    }
}
