//! Stands in for the APIs of other companies in tests.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, StatusCode, Uri};
use axum::Router;
use serde_json::Value;

#[derive(Clone)]
pub struct Request {
    pub path: String,
    pub headers: HeaderMap,
    pub body: String,
}

pub struct FakeApi {
    pub url: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl FakeApi {
    /// Gives each answer once, in this order. Later requests get an error.
    pub async fn start(answers: impl IntoIterator<Item = (u16, Value)>) -> Self {
        let answers = Arc::new(Mutex::new(answers.into_iter().collect::<VecDeque<_>>()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&requests);
        let app =
            Router::new().fallback(async move |uri: Uri, headers: HeaderMap, body: String| {
                let request = Request { path: uri.path().to_owned(), headers, body };
                log.lock().expect("the log").push(request);
                let answer = answers.lock().expect("the answers").pop_front();
                let (status, body) = answer.unwrap_or((400, Value::Null));
                (StatusCode::from_u16(status).expect("a status"), body.to_string())
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
        let url = format!("http://{}", listener.local_addr().expect("an address"));
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self { url, requests }
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().expect("the log").clone()
    }
}
