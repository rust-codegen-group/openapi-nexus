use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

pub fn spawn_incomplete_success_body_server() -> String {
    spawn_incomplete_body_server("200 OK")
}

pub fn spawn_incomplete_body_server(status: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("test server should bind");
    let addr = listener
        .local_addr()
        .expect("test server address should be readable");
    thread::spawn(move || {
        let (mut stream, _) = listener
            .accept()
            .expect("test server should accept one request");
        let mut request = [0_u8; 4096];
        let _ = stream.read(&mut request);
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/octet-stream\r\nX-Request-Id: typed-response-test\r\nRetry-After: 120\r\nContent-Length: 999999\r\nConnection: close\r\n\r\n"
        );
        stream
            .write_all(response.as_bytes())
            .expect("test response headers should be written");
    });
    format!("http://{addr}")
}
