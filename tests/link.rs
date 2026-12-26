//! Talks to the real listener the way the phone page does.

use std::{net::SocketAddr, path::Path, sync::Arc, time::Duration};

use futures_util::{SinkExt as _, StreamExt as _};
use scan2pc::{
    hub::{Hub, Phase, TransferView},
    link,
};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

struct Pc {
    hub: Arc<Hub>,
    address: SocketAddr,
    folder: tempfile::TempDir,
}

impl Pc {
    async fn start() -> Self {
        let folder = tempfile::tempdir().expect("temp dir");
        let hub = Arc::new(Hub::new("TEST-PC".to_owned(), folder.path().to_owned()));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(link::serve(listener, Arc::clone(&hub)));
        Self {
            hub,
            address,
            folder,
        }
    }

    fn only_transfer(&self) -> TransferView {
        let mut transfers = self.hub.transfers();
        assert_eq!(transfers.len(), 1);
        transfers.remove(0)
    }

    fn names(&self) -> Vec<String> {
        list(self.folder.path())
    }
}

fn list(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(folder)
        .expect("list")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("utf-8")
        })
        .collect();
    names.sort();
    names
}

struct Phone(WebSocketStream<MaybeTlsStream<TcpStream>>);

impl Phone {
    async fn connect(pc: &Pc, hello: Value) -> (Self, Value) {
        let (socket, _) = connect_async(format!("ws://{}/link", pc.address))
            .await
            .expect("connect");
        let mut phone = Self(socket);
        phone.tell(hello).await;
        let answer = phone.hear().await;
        (phone, answer)
    }

    async fn pair(pc: &Pc) -> (Self, String) {
        let code = pc.hub.pair_code();
        let hello = json!({"type": "hello", "pair": code.as_str(), "device": "iPhone"});
        let (phone, welcome) = Self::connect(pc, hello).await;
        assert_eq!(welcome["type"], "welcome");
        assert_eq!(welcome["pc"], "TEST-PC");
        let session = welcome["session"].as_str().expect("session").to_owned();
        (phone, session)
    }

    async fn tell(&mut self, message: Value) {
        let message = Message::text(message.to_string());
        self.0.send(message).await.expect("send");
    }

    async fn send_bytes(&mut self, bytes: &[u8]) {
        let message = Message::binary(bytes.to_vec());
        self.0.send(message).await.expect("send");
    }

    async fn next(&mut self) -> Option<Value> {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(5), self.0.next())
                .await
                .expect("an answer in time");
            match message {
                Some(Ok(Message::Text(text))) => {
                    return Some(serde_json::from_str(&text).expect("json"));
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => return None,
                Some(Ok(_)) => {}
            }
        }
    }

    async fn hear(&mut self) -> Value {
        self.next().await.expect("still connected")
    }

    async fn expect(&mut self, kind: &str) -> Value {
        let message = self.hear().await;
        assert_eq!(message["type"], kind, "{message}");
        message
    }

    async fn offer(&mut self, files: &[(&str, usize)]) {
        let files: Vec<_> = files
            .iter()
            .map(|(name, size)| json!({"name": name, "size": size}))
            .collect();
        self.tell(json!({"type": "offer", "files": files})).await;
        self.expect("waiting").await;
    }
}

#[tokio::test]
async fn files_arrive_intact() {
    let pc = Pc::start().await;
    let (mut phone, _) = Phone::pair(&pc).await;
    let video: Vec<u8> = (0..1_500_000_u32).map(|n| (n % 251) as u8).collect();
    phone
        .offer(&[("../clip.mov", video.len()), ("empty.txt", 0)])
        .await;
    assert_eq!(pc.only_transfer().device, "iPhone");
    assert!(pc.names().is_empty(), "nothing is written before an answer");

    pc.hub.accept(pc.only_transfer().id);
    phone.expect("accepted").await;
    phone.tell(json!({"type": "file", "index": 0})).await;
    phone.expect("progress").await;
    let mut sent = 0;
    for chunk in video.chunks(512 * 1024) {
        phone.send_bytes(chunk).await;
        sent += chunk.len();
        assert_eq!(phone.expect("progress").await["received"], sent);
    }
    phone.expect("saved").await;
    phone.tell(json!({"type": "file", "index": 1})).await;
    phone.expect("progress").await;
    phone.expect("saved").await;
    phone.expect("completed").await;

    assert_eq!(pc.names(), ["clip.mov", "empty.txt"]);
    let saved = std::fs::read(pc.folder.path().join("clip.mov")).expect("read");
    assert!(saved == video);
    let transfer = pc.only_transfer();
    assert_eq!(transfer.phase, Phase::Completed);
    assert_eq!(transfer.received, transfer.total);
}

#[tokio::test]
async fn strangers_are_turned_away() {
    let pc = Pc::start().await;
    let code = pc.hub.pair_code();
    for hello in [
        json!({"type": "hello"}),
        json!({"type": "hello", "pair": "guess", "session": "guess"}),
    ] {
        let (_, answer) = Phone::connect(&pc, hello).await;
        assert_eq!(answer["type"], "denied");
    }
    // A used code is worthless too.
    let hello = json!({"type": "hello", "pair": code.as_str()});
    let (_phone, answer) = Phone::connect(&pc, hello.clone()).await;
    assert_eq!(answer["type"], "welcome");
    let (_, answer) = Phone::connect(&pc, hello).await;
    assert_eq!(answer["type"], "denied");
}

#[tokio::test]
async fn nothing_is_saved_without_an_answer() {
    let pc = Pc::start().await;
    let (mut phone, _) = Phone::pair(&pc).await;
    phone.offer(&[("a.txt", 3)]).await;
    phone.tell(json!({"type": "file", "index": 0})).await;
    phone.send_bytes(b"abc").await;
    pc.hub.reject(pc.only_transfer().id);
    phone.expect("rejected").await;
    assert!(pc.names().is_empty());
    // The same phone may ask again.
    phone.offer(&[("b.txt", 1)]).await;
}

#[tokio::test]
async fn a_dropped_transfer_resumes() {
    let pc = Pc::start().await;
    let (mut phone, session) = Phone::pair(&pc).await;
    phone.offer(&[("a.txt", 8)]).await;
    pc.hub.accept(pc.only_transfer().id);
    phone.expect("accepted").await;
    phone.tell(json!({"type": "file", "index": 0})).await;
    phone.expect("progress").await;
    phone.send_bytes(b"half").await;
    phone.expect("progress").await;

    // The old connection is left open, as when a phone changes networks.
    let hello = json!({"type": "hello", "session": session});
    let (mut again, welcome) = Phone::connect(&pc, hello).await;
    assert_eq!(welcome["resume"]["accepted"], true);
    assert_eq!(welcome["resume"]["received"], json!([4]));
    assert!(phone.next().await.is_none(), "the old connection is closed");

    again.tell(json!({"type": "file", "index": 0})).await;
    again.expect("progress").await;
    again.send_bytes(b"done").await;
    again.expect("progress").await;
    again.expect("saved").await;
    again.expect("completed").await;
    let saved = std::fs::read_to_string(pc.folder.path().join("a.txt")).expect("read");
    assert_eq!(saved, "halfdone");
}

#[tokio::test]
async fn cancelling_removes_unfinished_files() {
    for phone_cancels in [true, false] {
        let pc = Pc::start().await;
        let (mut phone, _) = Phone::pair(&pc).await;
        phone.offer(&[("a.txt", 8)]).await;
        let id = pc.only_transfer().id;
        pc.hub.accept(id);
        phone.expect("accepted").await;
        phone.tell(json!({"type": "file", "index": 0})).await;
        phone.expect("progress").await;
        assert_eq!(pc.names().len(), 1);
        if phone_cancels {
            phone.tell(json!({"type": "cancel"})).await;
        } else {
            pc.hub.cancel(id);
        }
        phone.expect("cancelled").await;
        // An answer to a later request shows that the clean-up is over.
        phone.offer(&[("b.txt", 1)]).await;
        assert!(pc.names().is_empty());
    }
}

#[tokio::test]
async fn cancelling_while_disconnected_removes_unfinished_files() {
    let pc = Pc::start().await;
    let (mut phone, session) = Phone::pair(&pc).await;
    phone.offer(&[("a.txt", 8)]).await;
    let id = pc.only_transfer().id;
    pc.hub.accept(id);
    phone.expect("accepted").await;
    phone.tell(json!({"type": "file", "index": 0})).await;
    phone.expect("progress").await;
    phone.0.close(None).await.expect("close");
    while phone.next().await.is_some() {}
    tokio::time::sleep(Duration::from_millis(200)).await;
    pc.hub.cancel(id);
    assert!(pc.names().is_empty());
    let hello = json!({"type": "hello", "session": session});
    let (_, welcome) = Phone::connect(&pc, hello).await;
    assert_eq!(welcome["resume"], Value::Null);
}

#[tokio::test]
async fn sending_too_much_fails_the_transfer() {
    let pc = Pc::start().await;
    let (mut phone, _) = Phone::pair(&pc).await;
    phone.offer(&[("a.txt", 2)]).await;
    pc.hub.accept(pc.only_transfer().id);
    phone.expect("accepted").await;
    phone.tell(json!({"type": "file", "index": 0})).await;
    phone.expect("progress").await;
    phone.send_bytes(b"abc").await;
    phone.expect("failed").await;
    phone.offer(&[("b.txt", 1)]).await;
    assert!(pc.names().is_empty());
}
