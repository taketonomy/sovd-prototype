//! Helpers shared by the end-to-end tests.

use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::net::TcpListener;

/// Starts a server on a free port, 50 times faster than real time.
pub fn start(adapter_url: Option<&str>) -> String {
    let adapter_url = adapter_url.map(str::to_owned);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            let options = sovd_prototype::Options {
                speed: 50.0,
                adapter_url,
            };
            sovd_prototype::serve(listener, options).await.unwrap();
        });
    });
    format!("http://{}", rx.recv().unwrap())
}

pub fn call(method: &str, url: &str, body: Option<Value>) -> (u16, Value) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let request = ureq::http::Request::builder().method(method).uri(url);
    let mut response = match body {
        Some(body) => agent.run(
            request
                .header("content-type", "application/json")
                .body(body.to_string())
                .unwrap(),
        ),
        None => agent.run(request.body(()).unwrap()),
    }
    .unwrap();
    let text = response.body_mut().read_to_string().unwrap();
    let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
    (response.status().as_u16(), value)
}

pub fn get(url: &str) -> Value {
    let (status, body) = call("GET", url, None);
    assert_eq!(status, 200, "{url}: {body}");
    body
}

/// Polls until `done` accepts the response.
pub fn wait_for(url: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let body = get(url);
        if done(&body) {
            return body;
        }
        assert!(Instant::now() < deadline, "timed out on {url}: {body}");
        std::thread::sleep(Duration::from_millis(50));
    }
}
