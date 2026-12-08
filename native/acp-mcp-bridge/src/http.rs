//! A minimal blocking HTTP/1.1 client: one POST per connection to M3 Code's local
//! MCP endpoint, which is always plain `http://`. The response body streams, so
//! SSE events reach the agent as they arrive.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    host: String,
    port: u16,
    path: String,
    host_header: String,
}

pub fn parse_endpoint(url: &str) -> Result<Endpoint, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("unsupported MCP endpoint {url:?}: only http:// is supported"))?;
    let (authority, path) = match rest.find(['/', '?']) {
        Some(index) if rest.as_bytes()[index] == b'/' => {
            (&rest[..index], rest[index..].to_string())
        }
        Some(index) => (&rest[..index], format!("/{}", &rest[index..])),
        None => (rest, "/".to_string()),
    };
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let end = bracketed
            .find(']')
            .ok_or_else(|| format!("invalid MCP endpoint {url:?}"))?;
        let port = bracketed[end + 1..].strip_prefix(':');
        (bracketed[..end].to_string(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host.to_string(), Some(port)),
            None => (authority.to_string(), None),
        }
    };
    let port = match port {
        Some(port) => port
            .parse::<u16>()
            .map_err(|_| format!("invalid port in MCP endpoint {url:?}"))?,
        None => 80,
    };
    if host.is_empty() {
        return Err(format!("invalid MCP endpoint {url:?}"));
    }
    Ok(Endpoint {
        host,
        port,
        path,
        host_header: authority.to_string(),
    })
}

pub struct Response {
    pub status: u16,
    headers: Vec<(String, String)>,
    pub body: Box<dyn Read + Send>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub fn post(endpoint: &Endpoint, headers: &[(&str, &str)], body: &[u8]) -> io::Result<Response> {
    let addresses = (endpoint.host.as_str(), endpoint.port).to_socket_addrs()?;
    let mut last_error = io::Error::new(io::ErrorKind::NotFound, "no address for MCP endpoint");
    let mut stream = None;
    for address in addresses {
        match TcpStream::connect(address) {
            Ok(connected) => {
                stream = Some(connected);
                break;
            }
            Err(error) => last_error = error,
        }
    }
    let mut stream = stream.ok_or(last_error)?;
    stream.set_nodelay(true).ok();

    let mut head = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: {}\r\n",
        endpoint.path,
        endpoint.host_header,
        body.len()
    );
    for (name, value) in headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let mut request = head.into_bytes();
    request.extend_from_slice(body);
    stream.write_all(&request)?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    loop {
        let (status, headers) = read_head(&mut reader)?;
        // An interim 1xx response precedes the real one.
        if (100..200).contains(&status) {
            continue;
        }
        let chunked = headers.iter().any(|(key, value)| {
            key.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
        });
        let length = headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse::<u64>().ok());
        let body: Box<dyn Read + Send> = if status == 204 || status == 304 {
            Box::new(io::empty())
        } else if chunked {
            Box::new(ChunkedReader::new(reader))
        } else if let Some(length) = length {
            Box::new(reader.take(length))
        } else {
            Box::new(reader)
        };
        return Ok(Response {
            status,
            headers,
            body,
        });
    }
}

fn read_line(reader: &mut impl BufRead) -> io::Result<String> {
    let mut line = Vec::new();
    if reader.read_until(b'\n', &mut line)? == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "MCP endpoint closed the connection",
        ));
    }
    while matches!(line.last(), Some(b'\n' | b'\r')) {
        line.pop();
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

fn read_head(reader: &mut impl BufRead) -> io::Result<(u16, Vec<(String, String)>)> {
    let status_line = read_line(reader)?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid HTTP status line {status_line:?}"),
            )
        })?;
    let mut headers = Vec::new();
    loop {
        let line = read_line(reader)?;
        if line.is_empty() {
            return Ok((status, headers));
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
}

/// Decodes a `Transfer-Encoding: chunked` body as it streams.
struct ChunkedReader<R> {
    inner: R,
    remaining: u64,
    done: bool,
}

impl<R: BufRead> ChunkedReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            remaining: 0,
            done: false,
        }
    }
}

impl<R: BufRead> Read for ChunkedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let line = read_line(&mut self.inner)?;
            let size = line.split(';').next().unwrap_or("").trim();
            self.remaining = u64::from_str_radix(size, 16).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid chunk size {size:?}"),
                )
            })?;
            if self.remaining == 0 {
                // Trailers end with an empty line.
                while !read_line(&mut self.inner)?.is_empty() {}
                self.done = true;
                return Ok(0);
            }
        }
        let limit = buf
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        let read = self.inner.read(&mut buf[..limit])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "MCP endpoint closed the connection mid-chunk",
            ));
        }
        self.remaining -= read as u64;
        if self.remaining == 0 {
            read_line(&mut self.inner)?;
        }
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_endpoints() {
        let endpoint = parse_endpoint("http://127.0.0.1:4317/mcp").unwrap();
        assert_eq!(endpoint.host, "127.0.0.1");
        assert_eq!(endpoint.port, 4317);
        assert_eq!(endpoint.path, "/mcp");
        assert_eq!(endpoint.host_header, "127.0.0.1:4317");

        let endpoint = parse_endpoint("http://[::1]:9/mcp?x=1").unwrap();
        assert_eq!(endpoint.host, "::1");
        assert_eq!(endpoint.port, 9);
        assert_eq!(endpoint.path, "/mcp?x=1");

        let endpoint = parse_endpoint("http://localhost").unwrap();
        assert_eq!(endpoint.port, 80);
        assert_eq!(endpoint.path, "/");

        assert!(parse_endpoint("https://127.0.0.1/mcp").is_err());
        assert!(parse_endpoint("http://127.0.0.1:x/mcp").is_err());
    }

    #[test]
    fn decodes_chunked_bodies() {
        let raw = b"4\r\nWiki\r\n5;ext=1\r\npedia\r\n0\r\nTrailer: x\r\n\r\n";
        let mut body = String::new();
        ChunkedReader::new(&raw[..])
            .read_to_string(&mut body)
            .unwrap();
        assert_eq!(body, "Wikipedia");
    }
}
