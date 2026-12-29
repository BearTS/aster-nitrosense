use super::*;
use crate::companion::desk::{PhoneGamePage, Transfer};
use futures::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

#[derive(Clone, Default)]
struct Fake { asked: Arc<Mutex<Vec<String>>>, shown: Arc<Mutex<Vec<Option<String>>>> }

fn sample(id: &str, name: &str) -> PhoneGame {
    PhoneGame { id: id.into(), name: name.into(), source: "gog".into(), installed: false, can_install: true, size_bytes: Some(5), playtime_minutes: 3 }
}

fn row(id: &str, percent: f32) -> PhoneInstall {
    PhoneInstall { id: id.into(), name: Some("Hades".into()), state: "downloading".into(), percent, downloaded: 1, total: 2, update: false,
        queue_position: None, phase: None, error_code: None, can_pause: false, can_resume: false, can_cancel: true }
}

impl Fake { fn note(&self, what: String) { self.asked.lock().unwrap().push(what); } }

impl Desk for Fake {
    async fn library(&self) -> Arc<Vec<PhoneGame>> {
        let mut games = vec![sample("gog:1", "Hades"), sample("gog:2", "Hollow Knight")];
        games.extend((0..70).map(|n| sample(&format!("gog:x{n}"), &format!("Filler {n}"))));
        Arc::new(games)
    }
    async fn catalog(&self, _: Option<String>) -> Arc<Vec<PhoneGame>> { Arc::default() }
    async fn game(&self, id: String) -> Option<PhoneGamePage> {
        (id == "gog:1").then(|| PhoneGamePage { game: sample("gog:1", "Hades"), description: Some("Escape".into()) })
    }
    async fn art(&self, id: String) -> Option<(Vec<u8>, &'static str)> { (id == "gog:1").then(|| (vec![1, 2], "image/jpeg")) }
    async fn installs(&self) -> Vec<PhoneInstall> { vec![row("gog:1", 10.0)] }
    async fn row(&self, transfer: Transfer) -> Option<PhoneInstall> { Some(row(&transfer.id, transfer.percent)) }
    async fn install(&self, id: String) -> Result<(), Refused> {
        self.note(format!("install {id}"));
        if id == "gog:1" { Ok(()) } else { Err(Refused::NotAllowed) }
    }
    async fn step(&self, id: String, step: Step) -> Result<(), Refused> { self.note(format!("{step:?} {id}")); Ok(()) }
    fn pairing_changed(&self, code: Option<String>) { self.shown.lock().unwrap().push(code); }
}

struct Pc { at: SocketAddr, desk: Fake, gate: Arc<Gate>, feed: broadcast::Sender<Feed>, stop: watch::Sender<bool>, task: tokio::task::JoinHandle<()>, http: reqwest::Client }

async fn pc() -> Pc {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("aster-companion-server-{}-{serial}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("companion.json");
    let _ = std::fs::remove_file(&file);
    let gate = Arc::new(Gate { settings: Settings::new(file), pairing: Mutex::new(Pairing::new(Instant::now())) });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let (feed, _) = broadcast::channel(8);
    let (stop, stopped) = watch::channel(false);
    let desk = Fake::default();
    let shared = Shared::new(desk.clone(), gate.clone(), feed.clone(), stopped, at, |path| match path {
        "/" => Some((b"<p>page", "text/html; charset=utf-8")),
        "/assets/a.js" => Some((b"1", "text/javascript")),
        _ => None,
    });
    let task = tokio::spawn(run(listener, shared));
    Pc { at, desk, gate, feed, stop, task, http: reqwest::Client::builder().no_proxy().build().unwrap() }
}

impl Pc {
    fn origin(&self) -> String { format!("http://{}", self.at) }

    fn ask(&self, method: &str, path: &str) -> reqwest::RequestBuilder {
        self.http.request(method.parse().unwrap(), format!("{}{path}", self.origin())).header("origin", self.origin())
    }

    fn token(&self) -> (String, String) {
        let (device, token) = pairing::new_device("Phone", 0).unwrap();
        let id = device.id.clone();
        assert!(self.gate.settings.add(device).unwrap());
        (id, token)
    }

    async fn socket(&self, origin: Option<&str>) -> Result<Socket, tokio_tungstenite::tungstenite::Error> {
        let mut request = format!("ws://{}/api/feed", self.at).into_client_request().unwrap();
        if let Some(origin) = origin { request.headers_mut().insert("origin", origin.parse().unwrap()); }
        tokio_tungstenite::connect_async(request).await.map(|(socket, _)| socket)
    }

    async fn live(&self, token: &str) -> Socket {
        let mut socket = self.socket(Some(&self.origin())).await.unwrap();
        socket.send(Message::Text(format!(r#"{{"type":"hello","token":"{token}"}}"#).into())).await.unwrap();
        socket
    }
}

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

/// The next JSON message, or None once the server closes.
async fn next(socket: &mut Socket) -> Option<serde_json::Value> {
    loop {
        match tokio::time::timeout(Duration::from_secs(6), socket.next()).await.expect("no answer")? {
            Ok(Message::Text(text)) => return Some(serde_json::from_str(&text).unwrap()),
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

const LOCKED: [(&str, &str); 11] = [
    ("GET", "/api/library"), ("GET", "/api/catalog"), ("GET", "/api/games/gog:1"), ("GET", "/api/art/gog:1"), ("GET", "/api/installs"),
    ("POST", "/api/installs"), ("POST", "/api/installs/gog:1/pause"), ("POST", "/api/installs/gog:1/resume"),
    ("POST", "/api/installs/gog:1/cancel"), ("GET", "/api/nothing"), ("DELETE", "/api/installs"),
];

#[tokio::test]
async fn nothing_but_the_page_and_pairing_answers_without_a_token() {
    let pc = pc().await;
    let (id, revoked) = pc.token();
    pc.gate.settings.revoke(&id).unwrap();
    for (method, path) in LOCKED {
        assert_eq!(pc.ask(method, path).send().await.unwrap().status(), 401, "{method} {path} without a token");
        assert_eq!(pc.ask(method, path).bearer_auth(&revoked).send().await.unwrap().status(), 401, "{method} {path} with a removed phone's token");
        // An address is written down in too many places to carry a token.
        assert_eq!(pc.ask(method, &format!("{path}?token={revoked}")).send().await.unwrap().status(), 401);
    }
    assert!(pc.desk.asked.lock().unwrap().is_empty());
    for path in ["/", "/assets/a.js"] { assert_eq!(pc.http.get(format!("{}{path}", pc.origin())).send().await.unwrap().status(), 200); }
}

#[tokio::test]
async fn a_paired_phone_reaches_every_route() {
    let pc = pc().await;
    let (_, token) = pc.token();
    let get = |path: &'static str| pc.ask("GET", path).bearer_auth(&token).send();
    let library: Vec<serde_json::Value> = get("/api/library").await.unwrap().json().await.unwrap();
    assert_eq!(library.len(), PAGE);
    let keys: Vec<&str> = library[0].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys.iter().copied().collect::<std::collections::BTreeSet<_>>(),
        ["id", "name", "source", "installed", "canInstall", "sizeBytes", "playtimeMinutes"].into());
    assert_eq!(get("/api/library?page=1").await.unwrap().json::<Vec<serde_json::Value>>().await.unwrap().len(), 12);
    assert_eq!(get("/api/library?page=99999999999").await.unwrap().text().await.unwrap(), "[]");
    let found: Vec<serde_json::Value> = get("/api/library?query=knight%20HOL").await.unwrap().json().await.unwrap();
    assert_eq!(found[0]["name"], "Hollow Knight");
    assert_eq!(get("/api/catalog").await.unwrap().text().await.unwrap(), "[]");
    assert_eq!(get("/api/games/gog%3A1").await.unwrap().json::<serde_json::Value>().await.unwrap()["description"], "Escape");
    assert_eq!(get("/api/games/gog%3A9").await.unwrap().status(), 404);
    assert_eq!(get("/api/art/gog%3A1").await.unwrap().headers()["content-type"], "image/jpeg");
    assert_eq!(get("/api/art/C%3A%5Csecret.png").await.unwrap().status(), 404);
    let post = |path: &'static str, body: &'static str| pc.ask("POST", path).bearer_auth(&token).header("content-type", "application/json").body(body).send();
    assert_eq!(post("/api/installs", r#"{"id":"gog:1"}"#).await.unwrap().status(), 204);
    assert_eq!(post("/api/installs", r#"{"id":"gog:2"}"#).await.unwrap().status(), 403);
    for step in ["/api/installs/gog%3A1/pause", "/api/installs/gog%3A1/resume", "/api/installs/gog%3A1/cancel"] {
        assert_eq!(post(step, "").await.unwrap().status(), 204);
    }
    assert_eq!(*pc.desk.asked.lock().unwrap(), ["install gog:1", "install gog:2", "Pause gog:1", "Resume gog:1", "Cancel gog:1"]);
}

#[tokio::test]
async fn a_phone_cannot_choose_the_folder_or_send_a_large_body() {
    let pc = pc().await;
    let (_, token) = pc.token();
    let post = |body: String| pc.ask("POST", "/api/installs").bearer_auth(&token).header("content-type", "application/json").body(body).send();
    assert_eq!(post(r#"{"id":"gog:1","location":"C:\\Windows"}"#.into()).await.unwrap().status(), 422);
    assert_eq!(post(format!(r#"{{"id":"{}"}}"#, "x".repeat(BODY_LIMIT))).await.unwrap().status(), 413);
    assert!(pc.desk.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn another_host_name_is_refused_everywhere() {
    let pc = pc().await;
    let (_, token) = pc.token();
    let port = pc.at.port();
    for host in ["evil.example".to_owned(), format!("evil.example:{port}"), "127.0.0.1".into(), format!("localhost:{port}"), format!("127.0.0.1:{}", port ^ 1)] {
        for path in ["/", "/api/library", "/api/nothing"] {
            let answer = pc.ask("GET", path).header("host", &host).bearer_auth(&token).send().await.unwrap();
            assert_eq!(answer.status(), 421, "{host} {path}");
        }
        assert_eq!(pc.ask("POST", "/api/pair").header("host", &host).json(&serde_json::json!({ "code": "1" })).send().await.unwrap().status(), 421);
    }
}

#[tokio::test]
async fn changes_and_the_feed_need_this_page_s_origin() {
    let pc = pc().await;
    let (_, token) = pc.token();
    let url = format!("{}/api/installs", pc.origin());
    let wanted = serde_json::json!({ "id": "gog:1" });
    for origin in [None, Some("null".to_owned()), Some("http://evil.example".into()), Some(format!("https://{}", pc.at)), Some(format!("{}/", pc.origin()))] {
        let mut request = pc.http.post(&url).bearer_auth(&token).json(&wanted);
        if let Some(origin) = &origin { request = request.header("origin", origin); }
        assert_eq!(request.send().await.unwrap().status(), 403, "{origin:?}");
        assert!(pc.socket(origin.as_deref()).await.is_err(), "{origin:?}");
    }
    assert_eq!(pc.http.get(&url).bearer_auth(&token).header("origin", "http://evil.example").send().await.unwrap().status(), 403);
    // Browsers leave the header out of a page's own reads.
    assert_eq!(pc.http.get(&url).bearer_auth(&token).send().await.unwrap().status(), 200);
    assert!(pc.desk.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn pairing_gives_one_token_for_one_code() {
    let pc = pc().await;
    let pair = |body: serde_json::Value| pc.ask("POST", "/api/pair").json(&body).send();
    assert_eq!(pair(serde_json::json!({ "code": "123456" })).await.unwrap().status(), 410);
    let shown = pc.gate.pairing.lock().unwrap().offer(Instant::now()).unwrap();
    assert_eq!(pair(serde_json::json!({ "secret": "AAAAAAAAAAAAAAAAAAAAAA" })).await.unwrap().status(), 403);
    let welcome: serde_json::Value = pair(serde_json::json!({ "secret": shown.secret, "name": "My phone" })).await.unwrap().json().await.unwrap();
    assert_eq!(welcome["device"]["name"], "My phone");
    let token = welcome["token"].as_str().unwrap();
    assert_eq!(pc.ask("GET", "/api/library").bearer_auth(token).send().await.unwrap().status(), 200);
    assert_eq!(pair(serde_json::json!({ "secret": shown.secret })).await.unwrap().status(), 410);
    assert_eq!(pair(serde_json::json!({ "code": shown.code })).await.unwrap().status(), 410);
    assert_eq!(pc.gate.settings.get().unwrap().devices.len(), 1);
}

#[tokio::test]
async fn five_wrong_codes_show_new_digits_on_the_pc() {
    let pc = pc().await;
    let shown = pc.gate.pairing.lock().unwrap().offer(Instant::now()).unwrap();
    let wrong = if shown.code == "000000" { "000001" } else { "000000" };
    let mut errors = Vec::new();
    for _ in 0..5 {
        let answer: serde_json::Value = pc.ask("POST", "/api/pair").json(&serde_json::json!({ "code": wrong })).send().await.unwrap().json().await.unwrap();
        errors.push(answer["error"].as_str().unwrap().to_owned());
    }
    assert_eq!(errors, ["wrong", "wrong", "wrong", "wrong", "replaced"]);
    let code = pc.gate.pairing.lock().unwrap().code().unwrap().to_owned();
    assert_eq!(*pc.desk.shown.lock().unwrap(), [Some(code)]);
    assert!(pc.gate.settings.get().unwrap().devices.is_empty());
}

#[tokio::test]
async fn a_phone_that_asks_too_fast_waits_without_stopping_the_others() {
    let pc = pc().await;
    let ((_, fast), (_, other)) = (pc.token(), pc.token());
    let mut refused = 0;
    for _ in 0..200 {
        if pc.ask("GET", "/api/catalog").bearer_auth(&fast).send().await.unwrap().status() == 429 { refused += 1; }
    }
    assert!(refused > 0);
    assert_eq!(pc.ask("GET", "/api/catalog").bearer_auth(&other).send().await.unwrap().status(), 200);
}

#[tokio::test]
async fn every_answer_carries_the_page_s_limits() {
    let pc = pc().await;
    for path in ["/", "/api/library"] {
        let answer = pc.http.get(format!("{}{path}", pc.origin())).send().await.unwrap();
        let policy = answer.headers()["content-security-policy"].to_str().unwrap();
        assert!(policy.starts_with("default-src 'self';") && !policy.contains("unsafe"), "{policy}");
        assert_eq!(answer.headers()["x-content-type-options"], "nosniff");
        assert!(!answer.headers().contains_key("access-control-allow-origin"));
    }
}

#[tokio::test]
async fn the_feed_closes_without_a_token_in_its_first_message() {
    let pc = pc().await;
    let (id, revoked) = pc.token();
    pc.gate.settings.revoke(&id).unwrap();
    assert_eq!(next(&mut pc.live(&revoked).await).await, None);
    assert_eq!(next(&mut pc.live("").await).await, None);
    let mut other = pc.socket(Some(&pc.origin())).await.unwrap();
    other.send(Message::Text(r#"{"type":"snapshot"}"#.into())).await.unwrap();
    assert_eq!(next(&mut other).await, None);
    let mut silent = pc.socket(Some(&pc.origin())).await.unwrap();
    let asked = Instant::now();
    assert_eq!(next(&mut silent).await, None);
    assert!((Duration::from_millis(2900)..Duration::from_secs(5)).contains(&asked.elapsed()));
}

#[tokio::test]
async fn the_feed_starts_with_everything_and_then_follows() {
    let pc = pc().await;
    let (_, token) = pc.token();
    let mut socket = pc.live(&token).await;
    let first = next(&mut socket).await.unwrap();
    assert_eq!((first["type"].as_str(), first["installs"][0]["id"].as_str()), (Some("snapshot"), Some("gog:1")));
    for percent in 1..=5 { let _ = pc.feed.send(Feed::Progress(Transfer { id: "gog:1".into(), percent: percent as f32, ..Default::default() })); }
    assert_eq!(next(&mut socket).await.unwrap()["install"]["percent"], 1.0);
    // The rows in between are skipped; the newest one is not.
    assert_eq!(next(&mut socket).await.unwrap()["install"]["percent"], 5.0);
    let _ = pc.feed.send(Feed::Library);
    assert_eq!(next(&mut socket).await.unwrap()["type"], "library");
}

#[tokio::test]
async fn a_removed_phone_is_sent_away_and_the_others_stay() {
    let pc = pc().await;
    let ((id, token), (_, other)) = (pc.token(), pc.token());
    let (mut gone, mut stays) = (pc.live(&token).await, pc.live(&other).await);
    next(&mut gone).await.unwrap();
    next(&mut stays).await.unwrap();
    pc.gate.settings.revoke(&id).unwrap();
    let _ = pc.feed.send(Feed::Revoked(id));
    assert_eq!(next(&mut gone).await.unwrap(), serde_json::json!({ "type": "bye", "reason": "revoked" }));
    assert_eq!(next(&mut gone).await, None);
    let _ = pc.feed.send(Feed::Library);
    assert_eq!(next(&mut stays).await.unwrap()["type"], "library");
}

#[tokio::test]
async fn stopping_says_goodbye_and_frees_the_port() {
    let pc = pc().await;
    let (_, token) = pc.token();
    let mut socket = pc.live(&token).await;
    next(&mut socket).await.unwrap();
    pc.stop.send(true).unwrap();
    assert_eq!(next(&mut socket).await.unwrap()["reason"], "stopping");
    tokio::time::timeout(Duration::from_secs(3), pc.task).await.unwrap().unwrap();
    TcpListener::bind(pc.at).await.unwrap();
}

#[tokio::test]
async fn one_address_cannot_take_every_connection() {
    let pc = pc().await;
    let mut held = Vec::new();
    for _ in 0..CONNECTIONS_PER_PEER { held.push(TcpStream::connect(pc.at).await.unwrap()); }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(pc.http.get(pc.origin()).send().await.is_err());
    held.clear();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(pc.http.get(pc.origin()).send().await.unwrap().status(), 200);
}

#[test]
fn only_addresses_of_a_home_network_or_a_vpn_count() {
    for ip in ["192.168.1.5", "10.0.0.2", "172.16.0.1", "172.31.255.1", "100.64.0.1", "100.127.255.254"] { assert!(private(ip.parse().unwrap()), "{ip}"); }
    for ip in ["0.0.0.0", "8.8.8.8", "172.32.0.1", "100.63.0.1", "100.128.0.1", "169.254.1.1", "127.0.0.1", "192.169.0.1"] { assert!(!private(ip.parse().unwrap()), "{ip}"); }
    assert_eq!(at_home("8.8.8.8:1".parse().unwrap()), None);
    assert_eq!(at_home("[::1]:1".parse().unwrap()), None);
    assert!(at_home("192.168.1.9:1".parse().unwrap()).is_some());
}
