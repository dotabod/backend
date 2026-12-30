//! A small PostgREST that keeps its tables in memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::header::CONTENT_RANGE;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use dotabod_common::database::Database;
use serde_json::{json, Value};

#[derive(Default)]
pub struct Tables {
    rows: HashMap<String, Vec<Value>>,
    /// Every request that wrote something: the method, table, `Prefer` header and body.
    pub writes: Vec<(String, String, String, Value)>,
    /// The next answers, in place of the real ones.
    pub failures: Vec<(u16, &'static str)>,
    pub reads: usize,
}

pub type Shared = Arc<Mutex<Tables>>;

impl Tables {
    pub fn insert(&mut self, table: &str, rows: impl IntoIterator<Item = Value>) {
        self.rows.entry(table.to_owned()).or_default().extend(rows);
    }

    pub fn change(&mut self, table: &str, id: &str, column: &str, value: Value) {
        let rows = self.rows.get_mut(table).into_iter().flatten();
        rows.into_iter().find(|row| row["id"] == id).unwrap()[column] = value;
    }

    pub fn all(&self, table: &str) -> Vec<Value> {
        self.rows.get(table).cloned().unwrap_or_default()
    }

    pub fn row(&self, table: &str, id: &str) -> Value {
        let rows = self.rows.get(table).into_iter().flatten();
        rows.into_iter().find(|row| row["id"] == id).cloned().unwrap_or_default()
    }
}

pub async fn start() -> (Shared, Arc<Database>) {
    let (tables, url) = listen().await;
    (tables, Arc::new(Database::new(&url, "secret").unwrap()))
}

pub async fn listen() -> (Shared, String) {
    let tables = Shared::default();
    let app = Router::new().fallback(answer).with_state(Arc::clone(&tables));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (tables, url)
}

async fn answer(State(tables): State<Shared>, request: Request) -> Response {
    let table = request.uri().path().trim_start_matches("/rest/v1/").to_owned();
    let query = request.uri().query().unwrap_or_default();
    let url = reqwest::Url::parse(&format!("http://localhost/?{query}")).unwrap();
    let query: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    let prefer = request.headers().get("prefer").map_or("", |value| value.to_str().unwrap());
    let (method, prefer) = (request.method().clone(), prefer.to_owned());
    let body = to_bytes(request.into_body(), 1_000_000).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();

    let mut tables = tables.lock().unwrap();
    let is_read = matches!(method, Method::GET | Method::HEAD);
    if is_read {
        tables.reads += 1;
    } else {
        tables.writes.push((method.to_string(), table.clone(), prefer.clone(), body.clone()));
    }
    if !tables.failures.is_empty() {
        let (status, body) = tables.failures.remove(0);
        return (StatusCode::from_u16(status).unwrap(), body).into_response();
    }
    let rows = tables.rows.entry(table).or_default();
    if method == Method::POST {
        rows.extend(body.as_array().cloned().unwrap_or_else(|| vec![body]));
        return (StatusCode::CREATED, "[{}]").into_response();
    }
    let mut found: Vec<&mut Value> = rows.iter_mut().filter(|row| matches(row, &query)).collect();
    if method == Method::PATCH {
        for row in &mut found {
            row.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
        }
    }
    found.sort_by_key(|row| (row["created_at"].to_string(), row["id"].to_string()));
    let count = format!("*/{}", found.len());
    let limit = query.iter().find(|(key, _)| key == "limit").map(|(_, limit)| limit.parse());
    found.truncate(limit.map_or(1000, Result::unwrap));
    ([(CONTENT_RANGE, count)], json!(found).to_string()).into_response()
}

fn matches(row: &Value, query: &[(String, String)]) -> bool {
    query.iter().filter(|(key, _)| !["select", "order", "limit"].contains(&&**key)).all(
        |(key, condition)| {
            let (operator, expected) = condition.split_once('.').unwrap();
            let actual = row[key].as_str().map_or_else(|| row[key].to_string(), str::to_owned);
            match operator {
                "not" => expected != format!("is.{actual}"),
                "ilike" => actual.to_lowercase() == expected.to_lowercase(),
                "eq" | "is" => actual == expected,
                "neq" => actual != expected,
                "gte" => *actual >= *expected,
                "lt" => *actual < *expected,
                "lte" => *actual <= *expected,
                "in" => expected.trim_matches(['(', ')']).split(',').any(|one| one == actual),
                other => panic!("unknown operator {other}"),
            }
        },
    )
}
