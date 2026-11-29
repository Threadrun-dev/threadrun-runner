//! TCP services the egress policy allows (databases, caches…) are forwarded into the sandbox: their clients don't
//! use HTTP proxies and the sandbox network has no other way out. Each `host:port` gets a local listener on the
//! same port (127.0.0.1, else another loopback address); every connection is tunnelled through the control
//! plane's egress proxy, which checks the policy again and logs it on the thread.
use anyhow::{Result, bail};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub struct Forwards {
    /// The egress proxy (`http://[user:pass@]host:port`), from the sandbox's `HTTPS_PROXY`.
    proxy: String,
    map: BTreeMap<String, (SocketAddr, tokio::task::AbortHandle)>,
}

impl Default for Forwards {
    fn default() -> Self {
        let url = std::env::var("HTTPS_PROXY").or_else(|_| std::env::var("https_proxy")).unwrap_or_default();
        Self::new(&url)
    }
}

impl Forwards {
    pub fn new(proxy: &str) -> Self {
        Self { proxy: proxy.into(), map: BTreeMap::new() }
    }

    /// Makes the forwards match `targets` (comma-separated `host:port`); returns the changes as log lines, or
    /// `None` when nothing changed.
    pub async fn apply(&mut self, targets: &str) -> Option<Vec<String>> {
        let want: Vec<&str> = targets.split(',').map(str::trim).filter(|t| !t.is_empty()).collect();
        let mut lines = vec![];
        self.map.retain(|target, (local, task)| {
            let keep = want.contains(&target.as_str());
            if !keep {
                task.abort();
                lines.push(format!("Stopped forwarding {local} → {target}"));
            }
            keep
        });
        let new: Vec<&str> = want.into_iter().filter(|t| !self.map.contains_key(*t)).collect();
        for target in new {
            match listen(target).await {
                Ok((listener, local)) => {
                    let task = tokio::spawn(accept(listener, target.to_string(), self.proxy.clone())).abort_handle();
                    lines.push(format!("{target} is reachable at {local} (forwarded through the egress proxy)"));
                    self.map.insert(target.to_string(), (local, task));
                }
                Err(e) => lines.push(format!("Couldn't forward {target}: {e:#}")),
            }
        }
        (!lines.is_empty()).then_some(lines)
    }

    /// What the agent needs to know to use the forwards.
    pub fn note(&self) -> Option<String> {
        if self.map.is_empty() {
            return None;
        }
        let list: Vec<String> = self.map.iter().map(|(t, (l, _))| format!("- {t} → {l}")).collect();
        Some(format!(
            "[Network: this sandbox reaches these services only through local forwards. Connect to the local \
             address (keep credentials and database names); the remote address is not reachable directly. For \
             MongoDB add directConnection=true.]\n{}",
            list.join("\n")
        ))
    }
}

/// The same port on 127.0.0.1, else on another loopback address, else any free port.
async fn listen(target: &str) -> Result<(TcpListener, SocketAddr)> {
    let Some(port) = target.rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok()) else { bail!("not host:port") };
    for n in 1..=9u8 {
        if let Ok(l) = TcpListener::bind((std::net::Ipv4Addr::new(127, 0, 0, n), port)).await {
            let local = l.local_addr()?;
            return Ok((l, local));
        }
    }
    let l = TcpListener::bind("127.0.0.1:0").await?;
    let local = l.local_addr()?;
    Ok((l, local))
}

async fn accept(listener: TcpListener, target: String, proxy: String) {
    while let Ok((conn, _)) = listener.accept().await {
        let (target, proxy) = (target.clone(), proxy.clone());
        tokio::spawn(async move {
            if let Err(e) = tunnel(conn, &target, &proxy).await {
                eprintln!("forward to {target}: {e:#}");
            }
        });
    }
}

/// `http://user:pass@host:port` → (`host:port`, the `Proxy-Authorization` header).
fn parse_proxy(url: &str) -> (String, String) {
    let rest = url.trim_start_matches("http://").trim_end_matches('/');
    match rest.rsplit_once('@') {
        Some((user, addr)) => {
            let basic = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, user);
            (addr.to_string(), format!("Proxy-Authorization: Basic {basic}\r\n"))
        }
        None => (rest.to_string(), String::new()),
    }
}

async fn tunnel(mut local: TcpStream, target: &str, proxy: &str) -> Result<()> {
    let (addr, auth) = parse_proxy(proxy);
    let mut up = TcpStream::connect(addr).await?;
    up.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{auth}\r\n").as_bytes()).await?;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0u8; 1];
        if up.read(&mut byte).await? == 0 || head.len() > 8192 {
            bail!("the egress proxy closed the connection");
        }
        head.push(byte[0]);
    }
    if !head.starts_with(b"HTTP/1.1 200") {
        bail!("{}", String::from_utf8_lossy(&head).lines().next().unwrap_or_default());
    }
    tokio::io::copy_bidirectional(&mut local, &mut up).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake egress proxy that allows one target and answers with an echo server's bytes.
    #[tokio::test]
    async fn forwards_through_the_proxy_and_follow_the_policy() {
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_addr = echo.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = echo.accept().await {
                tokio::spawn(async move {
                    let (mut r, mut w) = s.split();
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
            }
        });
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            while let Ok((s, _)) = proxy.accept().await {
                tokio::spawn(async move {
                    let mut s = tokio::io::BufReader::new(s);
                    let mut line = String::new();
                    tokio::io::AsyncBufReadExt::read_line(&mut s, &mut line).await.unwrap();
                    let mut rest = String::new();
                    while tokio::io::AsyncBufReadExt::read_line(&mut s, &mut rest).await.unwrap() > 2 {
                        rest.clear();
                    }
                    let mut s = s.into_inner();
                    if line.contains("db.example:27017") {
                        s.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.unwrap();
                        let mut up = TcpStream::connect(echo_addr).await.unwrap();
                        let _ = tokio::io::copy_bidirectional(&mut s, &mut up).await;
                    } else {
                        s.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await.unwrap();
                    }
                });
            }
        });
        let mut f = Forwards::new(&proxy_addr);
        let lines = f.apply("db.example:27017, blocked.example:5432").await.unwrap();
        assert_eq!(lines.len(), 2, "{lines:?}");
        let local = f.map["db.example:27017"].0;
        assert_eq!(local.port(), 27017, "the same port, so only the host changes in a connection string");
        let mut c = TcpStream::connect(local).await.unwrap();
        c.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        c.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");
        let mut blocked = TcpStream::connect(f.map["blocked.example:5432"].0).await.unwrap();
        let mut out = vec![];
        let _ = blocked.read_to_end(&mut out).await;
        assert!(out.is_empty(), "a target the proxy refuses gets a closed connection");
        assert!(f.note().unwrap().contains("db.example:27017 → 127.0.0."));
        assert_eq!(f.apply("db.example:27017").await.unwrap().len(), 1, "the removed target stops");
        assert!(f.apply("db.example:27017").await.is_none(), "unchanged");
        assert_eq!(parse_proxy("http://tok:@threadrun:3128").0, "threadrun:3128");
        assert_eq!(parse_proxy("http://tok:@threadrun:3128").1, "Proxy-Authorization: Basic dG9rOg==\r\n");
    }
}
