//! Just enough of MongoDB for the driver: it finds what the test put there, and keeps the writes.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

use mongodb::bson::{doc, Bson, Document};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const HEADER: usize = 16;
const MESSAGE: i32 = 2013;

#[derive(Default)]
pub struct Collections {
    /// Returned whole, whatever the filter is.
    pub saved: HashMap<&'static str, Vec<Document>>,
    /// The collection and the filter of every search.
    pub searches: Vec<(String, Document)>,
    /// The collection and the content of every update.
    pub updates: Vec<(String, Document)>,
}

pub type Shared = Arc<Mutex<Collections>>;

/// Returns the address for `MONGO_URL`.
pub async fn start(collections: &Shared) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("mongodb://{}/dotabod", listener.local_addr().unwrap());
    let collections = Arc::clone(collections);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            stream.set_nodelay(true).unwrap();
            tokio::spawn(serve(stream, Arc::clone(&collections)));
        }
    });
    address
}

async fn serve(mut stream: TcpStream, collections: Shared) -> io::Result<()> {
    loop {
        let mut header = [0; HEADER];
        stream.read_exact(&mut header).await?;
        let length = i32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let mut content = vec![0; length - HEADER];
        stream.read_exact(&mut content).await?;
        // After the flags comes the kind of the section, and only one kind is in use here.
        assert_eq!(content[4], 0);
        let command = Document::from_reader(&content[5..]).unwrap();
        let reply = collections.lock().unwrap().answer(&command).to_vec().unwrap();
        let length = (HEADER + 5 + reply.len()) as i32;
        let answer = [
            &length.to_le_bytes(),
            &[0; 4],
            &header[4..8],
            &MESSAGE.to_le_bytes(),
            &[0; 5],
            &reply[..],
        ];
        stream.write_all(&answer.concat()).await?;
    }
}

impl Collections {
    fn answer(&mut self, command: &Document) -> Document {
        let (name, collection) = command.iter().next().unwrap();
        let collection = collection.as_str().unwrap_or_default().to_owned();
        match name.as_str() {
            "find" => {
                let found = self.saved.get(collection.as_str()).cloned().unwrap_or_default();
                let found: Vec<_> = found.into_iter().map(Bson::Document).collect();
                let name = format!("dotabod.{collection}");
                self.searches.push((collection, command.get_document("filter").unwrap().clone()));
                doc! { "ok": 1, "cursor": { "id": 0_i64, "ns": name, "firstBatch": found } }
            }
            "update" => {
                let updates = command.get_array("updates").unwrap();
                for update in updates {
                    let update = update.as_document().unwrap().clone();
                    self.updates.push((collection.clone(), update));
                }
                doc! { "ok": 1, "n": updates.len() as i32, "nModified": 0 }
            }
            _ => doc! {
                "ok": 1,
                "helloOk": true,
                "isWritablePrimary": true,
                "ismaster": true,
                "maxBsonObjectSize": 16_777_216,
                "maxMessageSizeBytes": 48_000_000,
                "maxWriteBatchSize": 100_000,
                "minWireVersion": 0,
                "maxWireVersion": 21,
            },
        }
    }
}
