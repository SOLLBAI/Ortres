#![allow(dead_code)]

//! The JSON request that the auth services read, from a request axum took: what Node's
//! `IncomingMessage` and Effect's `HttpServerRequest` hold for the same bytes. Where Node picks
//! one of two credentials that disagree, this refuses the request.
//!
//! The JSON holds the caller's credentials: never log it.

use std::fmt;
use std::net::IpAddr;

use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Uri, Version};
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use crate::net::canonical;

/// Node keeps the first `authorization` and `host`, and joins `dpop` into a proof that cannot
/// be valid. Whoever is in front of this server may have read another one of them.
const SINGLE: [&str; 3] = ["authorization", "dpop", "host"];

/// The headers a Node server keeps only the first of, besides those in [`SINGLE`].
const FIRST_WINS: [&str; 15] = [
    "age",
    "content-type",
    "etag",
    "expires",
    "from",
    "if-modified-since",
    "if-unmodified-since",
    "last-modified",
    "location",
    "max-forwards",
    "proxy-authorization",
    "referer",
    "retry-after",
    "server",
    "user-agent",
];

/// Why a request is answered with 400 before any credential is read. It names no value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestRefusal {
    /// More than one of a header that may come once.
    Repeated(&'static str),
    /// Two `Cookie` headers give one cookie different values.
    ConflictingCookies,
    MissingHost,
    /// Neither a path nor an `http` or `https` URL for the host the request names.
    Target,
}

impl fmt::Display for RequestRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Repeated(name) => write!(f, "The request has more than one {name} header."),
            Self::ConflictingCookies => f.write_str("The request's Cookie headers disagree."),
            Self::MissingHost => f.write_str("The request has no Host header."),
            Self::Target => f.write_str("The request target is not valid."),
        }
    }
}

impl std::error::Error for RequestRefusal {}

/// `peer` is the address the connection came from, never one that a header names. `tls` is
/// whether this server itself ended the connection's TLS.
pub fn node_request(parts: &Parts, peer: IpAddr, tls: bool) -> Result<Value, RequestRefusal> {
    let headers = node_headers(&parts.headers)?;
    let host = headers.get("host").and_then(Value::as_str);
    if host.is_none() && parts.version > Version::HTTP_10 {
        return Err(RequestRefusal::MissingHost);
    }
    let connection = if tls { "https" } else { "http" };
    let target = Target::read(&parts.uri, host, connection)?;
    Ok(json!({
        "method": parts.method.as_str(),
        "url": target.url,
        "originalUrl": target.original_url,
        "protocol": target.protocol,
        "source": { "remoteAddress": canonical(peer).to_string() },
        "headers": headers,
    }))
}

struct Target {
    url: String,
    original_url: String,
    protocol: &'static str,
}

impl Target {
    fn read(
        uri: &Uri,
        host: Option<&str>,
        connection: &'static str,
    ) -> Result<Self, RequestRefusal> {
        let url = uri
            .path_and_query()
            .map(|path| path.as_str().to_owned())
            .filter(|path| path.starts_with('/'))
            .ok_or(RequestRefusal::Target)?;
        let Some(scheme) = uri.scheme_str() else {
            // `CONNECT host:port` has an authority alone.
            if uri.authority().is_some() {
                return Err(RequestRefusal::Target);
            }
            return Ok(Self {
                original_url: match host {
                    Some(host) => format!("{connection}://{host}{url}"),
                    None => url.clone(),
                },
                url,
                protocol: connection,
            });
        };
        let protocol = match scheme {
            "http" => "http",
            "https" => "https",
            _ => return Err(RequestRefusal::Target),
        };
        // Node takes the target's authority over `Host`; a DPoP proof is bound to that name.
        let authority = uri.authority().ok_or(RequestRefusal::Target)?.as_str();
        if !host.is_some_and(|host| host.eq_ignore_ascii_case(authority)) {
            return Err(RequestRefusal::Target);
        }
        Ok(Self {
            url,
            original_url: uri.to_string(),
            protocol,
        })
    }
}

fn node_headers(headers: &HeaderMap) -> Result<Map<String, Value>, RequestRefusal> {
    for name in SINGLE {
        if headers.get_all(name).iter().nth(1).is_some() {
            return Err(RequestRefusal::Repeated(name));
        }
    }
    let mut read = Map::new();
    for name in headers.keys() {
        let mut values = headers.get_all(name).iter().map(text);
        let value = match name.as_str() {
            "cookie" => cookies(&values.collect::<Vec<_>>())?,
            name if FIRST_WINS.contains(&name) => values.next().unwrap_or_default(),
            _ => values.collect::<Vec<_>>().join(", "),
        };
        read.insert(name.as_str().to_owned(), Value::String(value));
    }
    Ok(read)
}

/// Node reads a header's bytes as Latin-1, so every value is text and none is refused for them.
fn text(value: &HeaderValue) -> String {
    let text: String = value.as_bytes().iter().copied().map(char::from).collect();
    text.trim_matches([' ', '\t']).to_owned()
}

/// Node joins them. A browser sends one, in which the first of two cookies of a name counts; a
/// second header that gives a name another value was added by something else.
fn cookies(headers: &[String]) -> Result<String, RequestRefusal> {
    let mut seen: Vec<(&str, &str)> = Vec::new();
    for header in headers {
        let mut own: Vec<(&str, &str)> = Vec::new();
        for (name, value) in header.split(';').filter_map(|pair| pair.split_once('=')) {
            let (name, value) = (js_trim(name), js_trim(value));
            if !own.iter().any(|(known, _)| *known == name) {
                own.push((name, value));
            }
        }
        let conflicts = own.iter().any(|(name, value)| {
            seen.iter()
                .any(|(known, earlier)| known == name && earlier != value)
        });
        if conflicts {
            return Err(RequestRefusal::ConflictingCookies);
        }
        seen.append(&mut own);
    }
    Ok(headers.join("; "))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use axum::http::Request;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::request_url::request_url;

    const PEER: &str = "203.0.113.9";

    fn parts(target: &str, headers: &[(&str, &str)]) -> Parts {
        let mut request = Request::builder().uri(target);
        for (name, value) in headers {
            let value = HeaderValue::from_bytes(value.as_bytes()).unwrap();
            request = request.header(*name, value);
        }
        request.body(()).unwrap().into_parts().0
    }

    fn read(target: &str, headers: &[(&str, &str)]) -> Result<Value, RequestRefusal> {
        node_request(&parts(target, headers), PEER.parse().unwrap(), false)
    }

    /// The headers beside `host`.
    fn header(headers: &[(&str, &str)], name: &str) -> Result<Value, RequestRefusal> {
        let all = [&[("host", "first")][..], headers].concat();
        read("/", &all).map(|request| request["headers"][name].clone())
    }

    #[test]
    fn reads_an_ordinary_request() {
        let request = read(
            "/api/auth?x=1",
            &[
                ("Host", "ortres.example:8443"),
                ("Authorization", "Bearer a"),
            ],
        );
        assert_eq!(
            request.unwrap(),
            json!({
                "method": "GET",
                "url": "/api/auth?x=1",
                "originalUrl": "http://ortres.example:8443/api/auth?x=1",
                "protocol": "http",
                "source": { "remoteAddress": PEER },
                "headers": { "host": "ortres.example:8443", "authorization": "Bearer a" },
            })
        );
    }

    #[test]
    fn takes_the_protocol_from_the_connection_or_the_proxy() {
        let url = |headers: &[(&str, &str)], tls: bool| {
            let parts = parts("/x", headers);
            let request = node_request(&parts, PEER.parse().unwrap(), tls).unwrap();
            request_url(&request).unwrap().to_string()
        };
        let host = ("host", "h");
        let https = ("x-forwarded-proto", "https");
        assert_eq!(url(&[host], false), "http://h/x");
        assert_eq!(url(&[host], true), "https://h/x");
        assert_eq!(url(&[host, https], false), "https://h/x");
        // Node joins them, and "https, https" is not "https".
        assert_eq!(url(&[host, https, https], false), "http://h/x");
    }

    #[test]
    fn refuses_a_repeated_credential_even_when_both_agree() {
        for name in SINGLE {
            for second in ["a", "b", ""] {
                let headers = [("host", "a"), (name, "a"), (name, second)];
                let headers = if name == "host" {
                    &headers[1..]
                } else {
                    &headers[..]
                };
                assert_eq!(read("/", headers), Err(RequestRefusal::Repeated(name)));
            }
        }
    }

    #[test]
    fn joins_cookie_headers_that_agree_and_refuses_the_others() {
        let cookies = |values: &[&str]| {
            let headers: Vec<_> = values.iter().map(|value| ("cookie", *value)).collect();
            header(&headers, "cookie")
        };
        assert_eq!(cookies(&["a=1", "b=2; c=3"]), Ok(json!("a=1; b=2; c=3")));
        assert_eq!(cookies(&["a=1", "a=1"]), Ok(json!("a=1; a=1")));
        assert_eq!(cookies(&["", "a=1"]), Ok(json!("; a=1")));
        // One header, as a browser sends it: the first counts, as in Node.
        assert_eq!(cookies(&["a=1; a=2"]), Ok(json!("a=1; a=2")));
        for refused in [&["a=1", "a=2"], &["a=1", "b=1;  a = 2"], &["a=1", "a="]] {
            assert_eq!(cookies(refused), Err(RequestRefusal::ConflictingCookies));
        }
    }

    #[test]
    fn repeats_the_other_headers_as_node_does() {
        let twice = |name: &str| header(&[(name, "1"), (name, "2")], name).unwrap();
        for name in FIRST_WINS {
            assert_eq!(twice(name), json!("1"), "{name}");
        }
        for name in [
            "x-forwarded-for",
            "x-forwarded-host",
            "origin",
            "sec-fetch-site",
        ] {
            assert_eq!(twice(name), json!("1, 2"), "{name}");
        }
    }

    #[test]
    fn reads_values_as_latin_1_without_the_padding() {
        assert_eq!(
            header(&[("user-agent", "caf\u{e9}")], "user-agent"),
            Ok(json!("caf\u{c3}\u{a9}"))
        );
        assert_eq!(header(&[("dpop", " \ta ")], "dpop"), Ok(json!("a")));
    }

    #[test]
    fn needs_a_host_from_http_1_1_on() {
        assert_eq!(read("/", &[]), Err(RequestRefusal::MissingHost));
        let mut old = parts("/x", &[]);
        old.version = Version::HTTP_10;
        let request = node_request(&old, PEER.parse().unwrap(), false).unwrap();
        assert_eq!(request["originalUrl"], "/x");
        assert_eq!(
            request_url(&request).unwrap().as_str(),
            "http://localhost/x"
        );
    }

    #[test]
    fn takes_an_absolute_target_only_for_the_host_it_names() {
        let host = [("host", "h:9")];
        let request = read("http://H:9/x?y", &host).unwrap();
        assert_eq!(request["url"], "/x?y");
        assert_eq!(request_url(&request).unwrap().as_str(), "http://h:9/x?y");
        for refused in ["http://other:9/x", "http://h/x", "ftp://h:9/x", "h:9", "*"] {
            assert_eq!(
                read(refused, &host),
                Err(RequestRefusal::Target),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_path_cannot_replace_the_host() {
        let request = read("//other/x", &[("host", "h")]).unwrap();
        assert_eq!(request["url"], "//other/x");
        assert_eq!(request_url(&request).unwrap().host_str(), Some("h"));
    }

    #[test]
    fn names_the_peer_of_the_connection_whatever_the_headers_say() {
        let parts = parts("/", &[("host", "h"), ("x-forwarded-for", "127.0.0.1")]);
        let mapped = "::ffff:203.0.113.9".parse().unwrap();
        let request = node_request(&parts, mapped, false).unwrap();
        assert_eq!(request["source"], json!({ "remoteAddress": PEER }));
    }
}
