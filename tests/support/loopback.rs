use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::Value;
use sigmie::engine::{Client, Engine};

pub(crate) struct Request {
    pub(crate) line: String,
    pub(crate) headers: Vec<String>,
    pub(crate) body: String,
}

impl Request {
    pub(crate) fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect("JSON request body")
    }

    pub(crate) fn ndjson(&self) -> Vec<Value> {
        assert!(
            self.headers
                .iter()
                .any(|header| header == "content-type: application/x-ndjson\r\n")
        );
        assert!(self.body.ends_with('\n'));
        self.body
            .lines()
            .map(|line| serde_json::from_str(line).expect("NDJSON request line"))
            .collect()
    }
}

pub(crate) fn read_request(stream: &mut TcpStream) -> Request {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
            break;
        }
        headers.push(header);
    }
    let size = headers
        .iter()
        .filter_map(|header| header.split_once(':'))
        .find_map(|(name, size)| name.eq_ignore_ascii_case("content-length").then_some(size))
        .map_or(0, |size| size.trim().parse().unwrap());
    let mut body = vec![0; size];
    reader.read_exact(&mut body).unwrap();
    Request {
        line: line.trim_end().into(),
        headers,
        body: String::from_utf8(body).unwrap(),
    }
}

pub(crate) fn fixture(engine: Engine, responses: &[(u16, &str)]) -> (Client, JoinHandle<Vec<Request>>) {
    let responses = responses
        .iter()
        .map(|(status, body)| (*status, "", body.as_bytes().to_vec()))
        .collect();
    fixture_with_headers(engine, responses)
}

pub(crate) fn fixture_with_headers(
    engine: Engine,
    responses: Vec<(u16, &'static str, Vec<u8>)>,
) -> (Client, JoinHandle<Vec<Request>>) {
    let (endpoint, server) = serve(responses);
    (Client::new(&endpoint, engine).unwrap(), server)
}

pub(crate) fn serve(responses: Vec<(u16, &'static str, Vec<u8>)>) -> (String, JoinHandle<Vec<Request>>) {
    let len = responses.len();
    let mut replies = responses.into_iter();
    serve_requests(len, move |_| replies.next().unwrap())
}

pub(crate) fn serve_requests(
    count: usize,
    mut reply: impl FnMut(&Request) -> (u16, &'static str, Vec<u8>) + Send + 'static,
) -> (String, JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        (0..count).map(|_| {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            let (status, headers, body) = reply(&request);
            let reason = match status {
                200 => "OK",
                201 => "Created",
                204 => "No Content",
                307 => "Temporary Redirect",
                400 => "Bad Request",
                403 => "Forbidden",
                500 => "Internal Server Error",
                502 => "Bad Gateway",
                404 => "Not Found",
                413 => "Content Too Large",
                429 => "Too Many Requests",
                503 => "Unavailable",
                _ => panic!("unexpected fixture status"),
            };
            write!(stream, "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n", body.len()).unwrap();
            stream.write_all(&body).unwrap();
            request
        }).collect()
    });
    (endpoint, server)
}
