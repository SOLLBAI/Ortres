//! The window against a server on 127.0.0.1. Recorded transports ask nothing over HTTP, so only
//! this fails when a request waits on the window's executor, which has no tokio runtime.

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio_tungstenite::tungstenite::{Message, accept};

use crate::{live, open_app_window};

/// Answers one connection and tells `asked` the path of its request.
fn answer(mut stream: TcpStream, asked: &UnboundedSender<String>) {
    let mut head = [0; 8192];
    // Looks without taking, so the WebSocket handshake still finds its request.
    let (length, path) = loop {
        let Ok(seen @ 1..) = stream.peek(&mut head) else {
            return;
        };
        let text = String::from_utf8_lossy(&head[..seen]);
        if let Some(end) = text.find("\r\n\r\n") {
            let path = text.split([' ', '?']).nth(1).unwrap_or_default();
            break (end + 4, path.to_owned());
        }
        std::thread::yield_now();
    };
    if path == "/ws" {
        return configure(stream);
    }
    let body = match path.as_str() {
        "/.well-known/t3/environment" => {
            json!({"environmentId": "e", "label": "Test", "orchestrationProtocolVersion": 2})
        }
        "/api/auth/websocket-ticket/rpc" => json!({"ticket": "ticket"}),
        _ => json!({}),
    }
    .to_string();
    stream.read_exact(&mut head[..length]).unwrap();
    let size = body.len();
    let reply =
        format!("HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {size}\r\n\r\n{body}");
    let _ = stream.write_all(reply.as_bytes());
    let _ = asked.send(path);
}

/// Sends the configuration, with which the app counts as connected, and answers nothing else.
fn configure(stream: TcpStream) {
    let mut socket = accept(stream).unwrap();
    while let Ok(message) = socket.read() {
        let Message::Text(text) = message else {
            continue;
        };
        let request: Value = serde_json::from_str(&text).unwrap();
        let reply = if request["_tag"] == "Ping" {
            json!({"_tag": "Pong"})
        } else if request["tag"] == "subscribeServerConfig" {
            let config = json!({"environment": {"environmentId": "e", "label": "Test"}});
            json!({"_tag": "Chunk", "requestId": request["id"], "values": [
                {"version": 1, "type": "snapshot", "config": config}
            ]})
        } else {
            continue;
        };
        let _ = socket.send(Message::text(reply.to_string()));
    }
}

#[gpui_kit::test]
async fn a_started_app_asks_its_server_over_http(cx: &mut TestAppContext) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, mut asked) = unbounded_channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let sender = sender.clone();
            std::thread::spawn(move || answer(stream, &sender));
        }
    });
    // The answers come from other threads, in real time.
    cx.executor().allow_parking();
    let opening = cx.update(|cx| {
        gpui_kit::init(cx);
        live::use_session(cx, &address, "token").unwrap();
        open_app_window(cx)
    });
    let (window, _) = opening.await.unwrap();
    while asked.recv().await.unwrap() != "/api/m3-plugins" {}
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.remove_window();
    })
    .unwrap();
}
