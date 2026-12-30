//! A small MongoDB that only finds documents.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use bson::{deserialize_from_document, serialize_to_document, Document};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The only kind of message that current clients send.
const OP_MSG: i32 = 2013;

#[derive(Default)]
pub struct Data {
    pub collections: HashMap<&'static str, Vec<Value>>,
    pub requests: usize,
}

pub type Collections = Arc<Mutex<Data>>;

pub async fn listen() -> (Collections, String) {
    let collections = Collections::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("mongodb://{}/test", listener.local_addr().unwrap());
    let data = Arc::clone(&collections);
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(serve(socket, Arc::clone(&data)));
        }
    });
    (collections, url)
}

async fn serve(mut socket: TcpStream, data: Collections) -> std::io::Result<()> {
    socket.set_nodelay(true)?;
    loop {
        let length = socket.read_i32_le().await?;
        let request = socket.read_i32_le().await?;
        let mut rest = vec![0; usize::try_from(length).unwrap() - 8];
        socket.read_exact(&mut rest).await?;
        // The ID it answers, the kind of message, flags, and the kind of section.
        let command = Document::from_reader(&rest[13..]).unwrap();
        let command: Value = deserialize_from_document(command).unwrap();
        let answer = serialize_to_document(&answer(&command, &data)).unwrap().to_vec().unwrap();
        let mut reply = Vec::new();
        for number in [i32::try_from(answer.len()).unwrap() + 21, 0, request, OP_MSG, 0] {
            reply.extend(number.to_le_bytes());
        }
        reply.push(0);
        reply.extend(answer);
        socket.write_all(&reply).await?;
    }
}

fn answer(command: &Value, data: &Collections) -> Value {
    let Some(collection) = command["find"].as_str() else {
        return json!({
            "isWritablePrimary": true, "maxBsonObjectSize": 16_777_216,
            "maxMessageSizeBytes": 48_000_000, "maxWireVersion": 21, "maxWriteBatchSize": 100_000,
            "minWireVersion": 0, "ok": 1.0
        });
    };
    let mut data = data.lock().unwrap();
    data.requests += 1;
    let documents = data.collections.get(collection).into_iter().flatten();
    let found: Vec<_> =
        documents.filter(|document| matches(document, &command["filter"])).collect();
    json!({ "cursor": { "firstBatch": found, "id": 0, "ns": format!("test.{collection}") }, "ok": 1.0 })
}

fn matches(document: &Value, filter: &Value) -> bool {
    filter.as_object().into_iter().flatten().all(|(path, wanted)| {
        let actual = path.split('.').fold(document, |value, key| &value[key]);
        match wanted["$in"].as_array() {
            Some(any) => any.contains(actual),
            None => wanted == actual,
        }
    })
}
