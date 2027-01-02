use super::*;
use std::collections::HashSet;
use std::net::TcpListener;

const ACCOUNT: &str = "synthetic-imap-incremental";

#[derive(Clone, Copy)]
struct BoxState {
    high: u32,
    epoch: u32,
}
fn state(high: u32) -> BoxState {
    BoxState { high, epoch: 9 }
}

#[derive(Default)]
struct Transcript {
    commands: Vec<String>,
    bodies: Vec<(usize, u32)>,
    flags: HashMap<(usize, u32), bool>,
    search_counts: Vec<usize>,
}

fn server(
    boxes: [BoxState; 2],
    objectid: bool,
    omit: Option<(usize, u32)>,
) -> (u16, std::thread::JoinHandle<Transcript>) {
    server_with_fault(boxes, objectid, omit, None)
}

fn server_with_fault(
    boxes: [BoxState; 2],
    objectid: bool,
    omit: Option<(usize, u32)>,
    fault: Option<(usize, &'static str)>,
) -> (u16, std::thread::JoinHandle<Transcript>) {
    server_with_hook(boxes, objectid, omit, fault, None)
}

fn server_with_hook(
    boxes: [BoxState; 2], objectid: bool, omit: Option<(usize, u32)>,
    fault: Option<(usize, &'static str)>,
    hook: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
) -> (u16, std::thread::JoinHandle<Transcript>) {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    (
        port,
        std::thread::spawn(move || {
            let mut trace = Transcript::default();
            for (i, b) in boxes.iter().enumerate() {
                for uid in 1..=b.high {
                    trace.flags.insert((i, uid), uid % 2 == 0);
                }
            }
            let original = trace.flags.clone();
            let (mut out, _) = socket.accept().unwrap();
            out.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            let mut reader = BufReader::new(out.try_clone().unwrap());
            let mut i = 0;
            let mut examines = [0usize; 2];
            write!(out, "* OK synthetic ready\r\n").unwrap();
            loop {
                let mut l = String::new();
                if reader.read_line(&mut l).unwrap() == 0 {
                    break;
                }
                let (tag, cmd) = l.trim_end().split_once(' ').unwrap();
                if !cmd.starts_with("LOGIN ") {
                    trace.commands.push(cmd.to_string());
                }
                let mut reply = String::new();
                if cmd.starts_with("LOGIN ") {
                } else if cmd == "CAPABILITY" {
                    reply = format!(
                        "* CAPABILITY IMAP4rev1{}\r\n",
                        if objectid { " OBJECTID" } else { "" }
                    );
                } else if cmd.starts_with("EXAMINE ") {
                    i = match cmd.split_once(' ').unwrap().1.trim_matches('"') {
                        "INBOX" => 0,
                        "Arquivo/Enviados" => 1,
                        _ => panic!("unselected folder"),
                    };
                    if fault == Some((i, "access")) {
                        write!(out, "{tag} NO unavailable\r\n").unwrap();
                        continue;
                    }
                    examines[i] += 1;
                    if i == 0 && examines[i] == 2 {
                        if let Some((notify, resume)) = &hook {
                            notify.send(()).unwrap();
                            resume.recv_timeout(Duration::from_secs(15)).unwrap();
                        }
                    }
                    let b = boxes[i];
                    reply = format!(
                        "* {} EXISTS\r\n* OK [UIDVALIDITY {}] epoch\r\n* OK [UIDNEXT {}] high\r\n",
                        b.high,
                        b.epoch,
                        b.high + 1
                    );
                } else if cmd == "UID SEARCH ALL" {
                    if fault == Some((i, "search")) {
                        write!(out, "{tag} NO search failed\r\n").unwrap();
                        continue;
                    }
                    let ids = (1..=boxes[i].high).rev().collect::<Vec<_>>();
                    trace.search_counts.push(ids.len());
                    reply = format!("* SEARCH {}\r\n", uid_set(&ids).replace(',', " "));
                } else if let Some(range) = cmd.strip_prefix("UID SEARCH UID ") {
                    if fault == Some((i, "search-page")) || fault == Some((i, "search")) {
                        write!(out, "{tag} NO page search failed\r\n").unwrap();
                        continue;
                    }
                    let (lo, hi) = range
                        .split_ascii_whitespace()
                        .next()
                        .unwrap()
                        .split_once(':')
                        .unwrap();
                    let (lo, hi) = (lo.parse::<u32>().unwrap(), hi.parse::<u32>().unwrap());
                    assert!(hi <= boxes[i].high);
                    // Include a stale UID deliberately and return the rest out of order.
                    let ids = (lo.saturating_sub(1).max(1)..=hi).rev()
                        .filter(|uid| {
                            if fault == Some((i, "sparse")) {
                                [1, 300, 600, 1023, 1024, 1536, 2049, 3000].contains(uid)
                            } else if fault == Some((i, "very-sparse")) {
                                *uid == 1
                            } else { true }
                        })
                        .collect::<Vec<_>>();
                    trace.search_counts.push(ids.len());
                    reply = format!("* SEARCH {}\r\n", uid_set(&ids).replace(',', " "));
                } else if let Some(fetch) = cmd.strip_prefix("UID FETCH ") {
                    let (uids, attrs) = fetch.split_once(' ').unwrap();
                    let uids = uids
                        .split(',')
                        .map(|id| id.parse::<u32>().unwrap())
                        .collect::<Vec<_>>();
                    assert!(uids.windows(2).all(|w| w[0] < w[1]) && uids.len() <= 50);
                    for uid in uids.into_iter().rev() {
                        let data = match attrs {
                            "(UID EMAILID)" => {
                                assert!(objectid);
                                if uid % 2 == 0 {
                                    format!("EMAILID (E-{uid}) UID {uid}")
                                } else {
                                    format!("UID {uid} EMAILID (E-{uid})")
                                }
                            }
                            "(UID INTERNALDATE)" => {
                                let year = if uid <= 4 { 2001 } else { 2099 };
                                format!("UID {uid} INTERNALDATE \"01-Jan-{year} 12:00:00 +0000\"")
                            }
                            "(UID BODY.PEEK[])" => {
                                if omit == Some((i, uid)) {
                                    continue;
                                }
                                trace.bodies.push((i, uid));
                                let (from, to) = if i == 1 {
                                    ("user@example.test", "sender@example.test")
                                } else {
                                    ("sender@example.test", "user@example.test")
                                };
                                let body = format!("Message-ID: <m{uid}@example.test>\r\nFrom: {from}\r\nTo: {to}\r\nDate: Sat, 2 Jan 2027 11:00:00 +0000\r\nSubject: test\r\n\r\n{uid}");
                                let flag = if trace.flags[&(i, uid)] { "\\Seen" } else { "" };
                                format!(
                                    "UID {uid} FLAGS ({flag}) BODY[] {{{}}}\r\n{body}",
                                    body.len()
                                )
                            }
                            _ => panic!("unexpected flag or body operation {attrs}"),
                        };
                        reply.push_str(&format!("* {uid} FETCH ({data})\r\n"));
                    }
                } else if cmd == "LOGOUT" {
                    reply.push_str("* BYE done\r\n");
                } else {
                    panic!("unexpected IMAP command {cmd}");
                }
                write!(out, "{reply}{tag} OK done\r\n").unwrap();
                if cmd == "LOGOUT" {
                    break;
                }
            }
            assert_eq!(trace.flags, original);
            trace
        }),
    )
}

async fn run(
    db: &DbExecutor,
    source: &str,
    boxes: [BoxState; 2],
    objectid: bool,
    omit: Option<(usize, u32)>,
) -> (Result<usize, String>, Transcript) {
    let (port, server) = server(boxes, objectid, omit);
    let account = AccountConfig {
        iri: source.into(),
        source_account_identifier: ACCOUNT.into(),
        host: "127.0.0.1".into(),
        port,
        use_tls: false,
        username: "test".into(),
        password: "synthetic".into(),
        sync_interval_minutes: 15,
        monitored_folders: vec!["INBOX".into(), "Arquivo/Enviados".into()],
    };
    let db = db.clone();
    let result = tokio::task::spawn_blocking(move || {
        let (_tx, rx) = watch::channel(false);
        scan(&account, &db, None, &rx)
    })
    .await
    .unwrap();
    (result, server.join().unwrap())
}

async fn cursor(db: &DbExecutor, source: &str, folder: &str) -> Cursor {
    serde_json::from_str(
        &checkpoint::load_checkpoint(db, source, &partition(ACCOUNT, folder))
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap()
}

async fn rows(db: &DbExecutor, source: &str) -> HashSet<String> {
    let source = source.to_owned();
    db.read(move |conn| {
        let (iris, errors) = crate::core_ontology::data_sync::list_eligible_raw_iris(
            conn,
            &source,
            1000,
            chrono::Utc::now(),
            &HashSet::new(),
        )?;
        assert!(errors.is_empty());
        let mut occurrences = HashSet::new();
        for iri in iris {
            let ack = parse_imap_ack_context(
                &crate::owl::get_literal_property(conn, &iri, "foundation:rawSourceRef")
                    .unwrap()
                    .unwrap(),
            )?;
            let external = crate::owl::get_literal_property(conn, &iri, "foundation:externalId")
                .unwrap()
                .unwrap();
            assert_eq!(ack.external_id(), external);
            assert!(occurrences.insert(external));
        }
        Ok(occurrences)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn historical_page_captures_two_old_messages_without_touching_live_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT)
        .await
        .unwrap();
    let (initial, _) = run(&db, &source, [state(3); 2], false, None).await;
    assert_eq!(initial, Ok(0));
    let before = cursor(&db, &source, "INBOX").await;
    let (port, server) = server([state(3); 2], false, None);
    let account = AccountConfig {
        iri: source.clone(),
        source_account_identifier: ACCOUNT.into(),
        host: "127.0.0.1".into(),
        port,
        use_tls: false,
        username: "test".into(),
        password: "synthetic".into(),
        sync_interval_minutes: 15,
        monitored_folders: vec!["INBOX".into()],
    };
    let db_for_page = db.clone();
    let result = tokio::task::spawn_blocking(move || {
        let (_tx, rx) = watch::channel(false);
        history_scan(&account, &db_for_page, &rx, "INBOX", 2, "single-fixture", false)
    })
    .await
    .unwrap();
    let trace = server.join().unwrap();
    assert_eq!(result, Ok(2));
    assert_eq!(cursor(&db, &source, "INBOX").await, before);
    let raw = rows(&db, &source).await;
    assert_eq!(raw.len(), 2);
    assert!(raw.contains(&format!("imap:{ACCOUNT}:INBOX:9:2")));
    assert!(raw.contains(&format!("imap:{ACCOUNT}:INBOX:9:3")));
    assert_eq!(trace.bodies.len(), 2);
    assert!(trace.flags[&(0, 2)] && !trace.flags[&(0, 3)]);
    assert!(trace.commands.iter().all(|c| !c.contains("UNSEEN")
        && !c.contains("STORE")
        && !c.contains("SELECT")));
}

async fn run_history_page(
    db: &DbExecutor,
    source: &str,
    boxes: [BoxState; 2],
    folder: &str,
    _expected_epoch: u32,
    omit: Option<(usize, u32)>,
) -> (Result<usize, String>, Transcript) {
    let (port, server) = server(boxes, false, omit);
    let account = AccountConfig {
        iri: source.into(),
        source_account_identifier: ACCOUNT.into(),
        host: "127.0.0.1".into(),
        port,
        use_tls: false,
        username: "test".into(),
        password: "synthetic".into(),
        sync_interval_minutes: 15,
        monitored_folders: vec!["INBOX".into(), "Arquivo/Enviados".into()],
    };
    let db = db.clone();
    let folder = folder.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let (_tx, rx) = watch::channel(false);
        history_scan(&account, &db, &rx, &folder, 2, "legacy-fixture", false)
    })
    .await
    .unwrap();
    (result, server.join().unwrap())
}

#[tokio::test]
async fn historical_sent_page_replays_partial_raw_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history-replay.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let mut db = DbExecutor::new(conn, path.clone());
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT)
        .await
        .unwrap();
    assert_eq!(run(&db, &source, [state(3); 2], false, None).await.0, Ok(0));
    let before = cursor(&db, &source, "Arquivo/Enviados").await;
    let (partial, _) = run_history_page(
        &db, &source, [state(3); 2], "Arquivo/Enviados", 9, Some((1, 3)),
    ).await;
    assert_eq!(partial, Err("Incomplete IMAP page; retaining checkpoint".into()));
    assert_eq!(rows(&db, &source).await.len(), 1);
    drop(db);
    db = DbExecutor::new(crate::owl::Connection::open(&path).unwrap(), path);
    let (replay, trace) = run_history_page(
        &db, &source, [state(3); 2], "Arquivo/Enviados", 9, None,
    ).await;
    assert_eq!(replay, Ok(2));
    assert_eq!(cursor(&db, &source, "Arquivo/Enviados").await, before);
    let records = rows(&db, &source).await;
    assert_eq!(records.len(), 2);
    assert!(records.contains(&format!("imap:{ACCOUNT}:Arquivo/Enviados:9:2")));
    assert!(records.contains(&format!("imap:{ACCOUNT}:Arquivo/Enviados:9:3")));
    assert_eq!(trace.bodies, [(1, 3)]);
    assert!(trace.flags[&(1, 2)] && !trace.flags[&(1, 3)]);
    assert_eq!(run_history_page(&db, &source, [state(3); 2], "Arquivo/Enviados", 9, None).await.0, Ok(2));
    assert_eq!(rows(&db, &source).await, records);
}

#[tokio::test]
async fn historical_page_rejects_changed_uidvalidity_before_fetch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history-epoch.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT)
        .await
        .unwrap();
    assert_eq!(run_history_page(&db, &source, [state(3); 2], "Arquivo/Enviados", 9, None).await.0, Ok(2));
    let before = rows(&db, &source).await;
    let boxes = [state(3), BoxState { high: 3, epoch: 10 }];
    let (result, trace) = run_history_page(
        &db, &source, boxes, "Arquivo/Enviados", 9, None,
    ).await;
    assert_eq!(result, Err("IMAP historical UIDVALIDITY changed or is missing".into()));
    assert!(trace.bodies.is_empty());
    assert!(!trace.commands.iter().any(|cmd| cmd.starts_with("UID SEARCH") || cmd.starts_with("UID FETCH")));
    assert_eq!(rows(&db, &source).await, before);
}

async fn durable_request(
    db: &DbExecutor, source: &str, folder: &str, request_id: &str,
    boxes: [BoxState; 2], omit: Option<(usize, u32)>,
) -> (Result<usize, String>, Transcript) {
    let (port, server) = server(boxes, false, omit);
    let account = AccountConfig {
        iri: source.into(), source_account_identifier: ACCOUNT.into(),
        host: "127.0.0.1".into(), port, use_tls: false,
        username: "test".into(), password: "synthetic".into(),
        sync_interval_minutes: 15,
        monitored_folders: vec!["INBOX".into(), "Arquivo/Enviados".into()],
    };
    let db = db.clone();
    let folder = folder.to_owned();
    let request_id = request_id.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let (_tx, rx) = watch::channel(false);
        let stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        history_snapshot_stream(stream, &account, &db, &rx, &folder, 2, &request_id, false)
    }).await.unwrap();
    (result, server.join().unwrap())
}

#[tokio::test]
async fn durable_history_replays_one_page_then_advances_only_on_new_request() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("durable-history.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let mut db = DbExecutor::new(conn, path.clone());
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    assert_eq!(run(&db, &source, [state(3); 2], false, None).await.0, Ok(0));
    let inbox_live = cursor(&db, &source, "INBOX").await;
    let sent_live = cursor(&db, &source, "Arquivo/Enviados").await;
    let (partial, _) = durable_request(&db, &source, "Arquivo/Enviados", "first", [state(3); 2], Some((1, 3))).await;
    assert!(partial.is_err());
    assert_eq!(rows(&db, &source).await.len(), 1);
    let key = format!("history:{}", partition(ACCOUNT, "Arquivo/Enviados"));
    let saved = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap().unwrap();
    let pending: HistoryCursor = serde_json::from_str(&saved).unwrap();
    assert_eq!(pending.next_before_uid, 4);
    assert_eq!(pending.pending.as_ref().unwrap().uids, [2, 3]);
    assert_eq!(pending.pending.as_ref().unwrap().limit, 2);
    drop(db);
    db = DbExecutor::new(crate::owl::Connection::open(&path).unwrap(), path);
    assert_eq!(durable_request(&db, &source, "Arquivo/Enviados", "first", [state(3); 2], None).await.0, Ok(2));
    let first = rows(&db, &source).await;
    assert_eq!(first.len(), 2);
    let (again, replay_trace) = durable_request(&db, &source, "Arquivo/Enviados", "first", [state(3); 2], None).await;
    assert_eq!(again, Ok(2));
    assert!(replay_trace.bodies.is_empty());
    assert!(!replay_trace.commands.iter().any(|c| c.starts_with("UID SEARCH") || c.starts_with("UID FETCH")));
    assert_eq!(rows(&db, &source).await, first);
    assert_eq!(durable_request(&db, &source, "inbox", "first", [state(3); 2], None).await.0, Ok(2));
    assert_eq!(cursor(&db, &source, "INBOX").await, inbox_live);
    assert_eq!(run(&db, &source, [state(4), state(3)], false, None).await.0, Ok(1));
    let updated_inbox = cursor(&db, &source, "INBOX").await;
    assert_eq!(updated_inbox.last_uid, 4);
    let before_error = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap();
    let changed = [state(4), BoxState { high: 3, epoch: 10 }];
    let (error, trace) = durable_request(&db, &source, "Arquivo/Enviados", "second", changed, None).await;
    assert!(error.is_err());
    assert!(trace.bodies.is_empty());
    assert_eq!(checkpoint::load_checkpoint(&db, &source, &key).await.unwrap(), before_error);
    assert_eq!(durable_request(&db, &source, "INBOX", "second", [state(4), state(3)], None).await.0, Ok(1));
    assert_eq!(durable_request(&db, &source, "Arquivo/Enviados", "second", [state(4), state(3)], None).await.0, Ok(1));
    let completed = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap();
    assert!(!completed.as_ref().unwrap().contains("receipts"));
    for id in ["first", "second"] {
        let receipt_key = format!("history-receipt:{}:9:{}", partition(ACCOUNT, "Arquivo/Enviados"), hex::encode(sha2::Sha256::digest(id.as_bytes())));
        assert!(checkpoint::load_checkpoint(&db, &source, &receipt_key).await.unwrap().is_some());
    }
    let (old_repeat, old_trace) = durable_request(&db, &source, "Arquivo/Enviados", "first", [state(4), state(3)], None).await;
    assert_eq!(old_repeat, Ok(2));
    assert!(old_trace.bodies.is_empty());
    assert_eq!(checkpoint::load_checkpoint(&db, &source, &key).await.unwrap(), completed);
    assert_eq!(rows(&db, &source).await.len(), 7);
    assert_eq!(cursor(&db, &source, "INBOX").await, updated_inbox);
    assert_eq!(cursor(&db, &source, "Arquivo/Enviados").await, sent_live);
}

async fn snapshot_request(
    db: &DbExecutor, source: &str, folder: &str, request: &str, boxes: [BoxState; 2],
) -> (Result<usize, String>, Transcript) {
    snapshot_request_mode(db, source, folder, request, boxes, false).await
}

async fn snapshot_request_mode(
    db: &DbExecutor, source: &str, folder: &str, request: &str, boxes: [BoxState; 2],
    revalidate_generation: bool,
) -> (Result<usize, String>, Transcript) {
    snapshot_request_fault_mode(db, source, folder, request, boxes, revalidate_generation, None).await
}

async fn snapshot_request_fault_mode(
    db: &DbExecutor, source: &str, folder: &str, request: &str, boxes: [BoxState; 2],
    revalidate_generation: bool, omit: Option<(usize, u32)>,
) -> (Result<usize, String>, Transcript) {
    let (port, server) = server(boxes, false, omit);
    let account = AccountConfig {
        iri: source.into(), source_account_identifier: ACCOUNT.into(),
        host: "127.0.0.1".into(), port, use_tls: false,
        username: "test".into(), password: "synthetic".into(),
        sync_interval_minutes: 15,
        monitored_folders: vec!["INBOX".into(), "Arquivo/Enviados".into()],
    };
    let db = db.clone();
    let folder = folder.to_owned();
    let request = request.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let (_tx, rx) = watch::channel(false);
        history_scan(&account, &db, &rx, &folder, 2, &request, revalidate_generation)
    }).await.unwrap();
    (result, server.join().unwrap())
}

pub(crate) async fn qa_control_capture(
    db: &DbExecutor, source: &str, account_key: &str, high: u32,
    request: Option<&str>,
) -> Result<usize, String> {
    let (port, server) = server([state(high), state(0)], false, None);
    let account = AccountConfig {
        iri: source.into(), source_account_identifier: account_key.into(),
        host: "127.0.0.1".into(), port, use_tls: false,
        username: "user@example.test".into(), password: "synthetic".into(),
        sync_interval_minutes: 15, monitored_folders: vec!["INBOX".into()],
    };
    let db = db.clone();
    let request = request.map(str::to_owned);
    let result = tokio::task::spawn_blocking(move || {
        let (_tx, rx) = watch::channel(false);
        match request {
            Some(id) => history_scan(&account, &db, &rx, "INBOX", 2, &id, false),
            None => scan(&account, &db, None, &rx),
        }
    }).await.unwrap();
    server.join().unwrap();
    result
}

pub(crate) async fn capture_transform_fixture(
    db: &DbExecutor, source: &str, account_key: &str,
) -> Result<usize, String> {
    let (port, server) = server([state(3); 2], false, None);
    let account = AccountConfig {
        iri: source.into(), source_account_identifier: account_key.into(),
        host: "127.0.0.1".into(), port, use_tls: false,
        username: "test".into(), password: "synthetic".into(),
        sync_interval_minutes: 15, monitored_folders: vec!["INBOX".into()],
    };
    let db = db.clone();
    let result = tokio::task::spawn_blocking(move || {
        let (_tx, rx) = watch::channel(false);
        history_scan(&account, &db, &rx, "INBOX", 2, "transform-fixture", false)
    }).await.unwrap();
    server.join().unwrap();
    result
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_history_request_uses_real_adapter_with_synthetic_server() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queued-history.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    let (port, server) = server([state(3); 2], false, None);
    let account = AccountConfig {
        iri: source.clone(), source_account_identifier: ACCOUNT.into(),
        host: "127.0.0.1".into(), port, use_tls: false, username: "test".into(),
        password: "synthetic".into(), sync_interval_minutes: 15,
        monitored_folders: vec!["INBOX".into(), "Arquivo/Enviados".into()],
    };
    let (sender, mut receiver) = mpsc::channel::<HistoryRequest>(1);
    HISTORY_QUEUES.get_or_init(|| Mutex::new(HashMap::new()))
        .lock().unwrap().insert(source.clone(), sender);
    let db_for_worker = db.clone();
    let worker = tokio::spawn(async move {
        let request = receiver.recv().await.unwrap();
        let result = tokio::task::spawn_blocking(move || {
            let (_tx, rx) = watch::channel(false);
            history_scan(&account, &db_for_worker, &rx, &request.folder, request.limit, &request.request_id, request.revalidate_generation)
                .map(|count| (request.reply, count))
        }).await.unwrap();
        match result { Ok((reply, count)) => { let _ = reply.send(Ok(count)); }, Err(error) => panic!("{error}") }
    });
    let app = tauri::test::mock_builder()
        .invoke_handler(tauri::generate_handler![crate::commands::datasync::datasource__recover_imap_history])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let webview = tauri::WebviewWindowBuilder::new(&app, "fixture", Default::default())
        .build().unwrap();
    let result = tauri::test::get_ipc_response(&webview, tauri::webview::InvokeRequest {
        cmd: "datasource__recover_imap_history".into(),
        callback: tauri::ipc::CallbackFn(0),
        error: tauri::ipc::CallbackFn(1),
        url: "tauri://localhost".parse().unwrap(),
        body: tauri::ipc::InvokeBody::Json(serde_json::json!({
            "dataSourceIri": source, "folder": "Arquivo/Enviados", "limit": 2, "requestId": "queued"
        })),
        headers: Default::default(),
        invoke_key: tauri::test::INVOKE_KEY.to_string(),
    }).map(|body| body.deserialize::<usize>().unwrap()).map_err(|error| error.to_string());
    assert_eq!(result, Ok(2), "mock IPC request failed");
    HISTORY_QUEUES.get().unwrap().lock().unwrap().remove(&source);
    worker.await.unwrap();
    let trace = server.join().unwrap();
    assert_eq!(rows(&db, &source).await.len(), 2);
    assert!(trace.bodies.iter().all(|(folder, _)| *folder == 1));
    let source_for_read = source.clone();
    let payloads = db.read(move |conn| {
        let (iris, errors) = crate::core_ontology::data_sync::list_eligible_raw_iris(
            conn, &source_for_read, 10, chrono::Utc::now(), &HashSet::new(),
        )?;
        assert!(errors.is_empty());
        iris.into_iter().map(|iri| {
            crate::owl::get_literal_property(conn, &iri, "foundation:rawPayload")
                .map_err(|e| e.to_string())?
                .ok_or("Missing fixture RAW payload".to_string())
        }).collect::<Result<Vec<_>, _>>()
    }).await.unwrap();
    assert_eq!(payloads.len(), 2);
    for payload in payloads {
        let parsed: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(parsed["from"], "user@example.test");
        assert_eq!(parsed["to"][0], "sender@example.test");
    }
}

#[tokio::test]
async fn recovery_snapshot_includes_existing_live_uid_and_freezes_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("snapshot-history.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    assert_eq!(run(&db, &source, [state(3); 2], false, None).await.0, Ok(0));
    assert_eq!(run(&db, &source, [state(4), state(3)], false, None).await.0, Ok(1));
    let live = cursor(&db, &source, "INBOX").await;
    assert_eq!(snapshot_request(&db, &source, "INBOX", "first", [state(4), state(3)]).await.0, Ok(2));
    assert_eq!(rows(&db, &source).await.len(), 2);
    assert_eq!(snapshot_request(&db, &source, "INBOX", "second", [state(5), state(3)]).await.0, Ok(2));
    let captured = rows(&db, &source).await;
    assert_eq!(captured.len(), 4);
    assert!(!captured.contains(&format!("imap:{ACCOUNT}:INBOX:9:5")));
    assert_eq!(cursor(&db, &source, "INBOX").await, live);
}

#[tokio::test]
async fn changed_generation_requires_explicit_revalidation_of_affected_folder() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history-revalidate.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    assert_eq!(run(&db, &source, [state(3); 2], false, None).await.0, Ok(0));
    let sent_live = cursor(&db, &source, "Arquivo/Enviados").await;
    assert_eq!(snapshot_request(&db, &source, "Arquivo/Enviados", "first", [state(3); 2]).await.0, Ok(2));
    let key = format!("history:{}", partition(ACCOUNT, "Arquivo/Enviados"));
    let before = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap();
    let changed = [state(3), BoxState { high: 3, epoch: 10 }];
    let (error, trace) = snapshot_request(&db, &source, "Arquivo/Enviados", "first", changed).await;
    assert!(error.is_err());
    assert!(trace.bodies.is_empty());
    assert_eq!(checkpoint::load_checkpoint(&db, &source, &key).await.unwrap(), before);
    assert_eq!(snapshot_request(&db, &source, "INBOX", "other", changed).await.0, Ok(2));
    let (revalidated, trace) = snapshot_request_mode(&db, &source, "Arquivo/Enviados", "revalidated", changed, true).await;
    assert_eq!(revalidated, Ok(2));
    assert_eq!(trace.bodies.len(), 2);
    let result = rows(&db, &source).await;
    assert_eq!(result.len(), 6);
    assert!(result.contains(&format!("imap:{ACCOUNT}:Arquivo/Enviados:10:2")));
    assert!(result.contains(&format!("imap:{ACCOUNT}:Arquivo/Enviados:10:3")));
    assert_eq!(cursor(&db, &source, "Arquivo/Enviados").await, sent_live);
}

async fn dense_history_request(
    db: &DbExecutor, source: &str, request: &str,
) -> (Result<usize, String>, Transcript) {
    let (port, server) = server([state(100_000), state(0)], false, None);
    let account = AccountConfig {
        iri: source.into(), source_account_identifier: ACCOUNT.into(),
        host: "127.0.0.1".into(), port, use_tls: false,
        username: "test".into(), password: "synthetic".into(),
        sync_interval_minutes: 15, monitored_folders: vec!["INBOX".into()],
    };
    let db = db.clone();
    let request = request.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let (_tx, rx) = watch::channel(false);
        history_scan(&account, &db, &rx, "INBOX", 50, &request, false)
    }).await.unwrap();
    (result, server.join().unwrap())
}

#[tokio::test]
async fn qa_red_dense_search_is_bounded_and_pages_do_not_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dense-search.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    let (first, trace1) = dense_history_request(&db, &source, "dense-1").await;
    assert_eq!(first, Ok(50));
    assert!(trace1.search_counts.iter().all(|count| *count <= 513), "search responses must be bounded: {:?}", trace1.search_counts);
    let (second, trace2) = dense_history_request(&db, &source, "dense-2").await;
    assert_eq!(second, Ok(50));
    assert!(trace2.search_counts.iter().all(|count| *count <= 513));
    let captured = rows(&db, &source).await;
    assert_eq!(captured.len(), 100);
    for uid in 99_901..=100_000 {
        assert!(captured.contains(&format!("imap:{ACCOUNT}:INBOX:9:{uid}")));
    }
    println!("dense 100000 / pages 50: SEARCH response counts page1={:?}, page2={:?}, unique RAW={}", trace1.search_counts, trace2.search_counts, captured.len());
}

#[tokio::test]
async fn bounded_search_preserves_sparse_uids_across_pages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sparse-search.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    for page in 0..4 {
        let (port, server) = server_with_fault([state(3000), state(0)], false, None, Some((0, "sparse")));
        let account = AccountConfig {
            iri: source.clone(), source_account_identifier: ACCOUNT.into(),
            host: "127.0.0.1".into(), port, use_tls: false,
            username: "test".into(), password: "synthetic".into(), sync_interval_minutes: 15,
            monitored_folders: vec!["INBOX".into()],
        };
        let db_for_page = db.clone();
        let result = tokio::task::spawn_blocking(move || {
            let (_tx, rx) = watch::channel(false);
            history_scan(&account, &db_for_page, &rx, "INBOX", 2, &format!("sparse-{page}"), false)
        }).await.unwrap();
        let trace = server.join().unwrap();
        assert_eq!(result, Ok(2));
        assert!(trace.search_counts.iter().all(|count| *count <= 513));
        assert!(trace.search_counts.len() <= 4);
    }
    let captured = rows(&db, &source).await;
    assert_eq!(captured.len(), 8);
    for uid in [1, 300, 600, 1023, 1024, 1536, 2049, 3000] {
        assert!(captured.contains(&format!("imap:{ACCOUNT}:INBOX:9:{uid}")));
    }
}

#[tokio::test]
async fn sparse_empty_windows_advance_without_claiming_exhaustion() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty-windows.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    let mut previous = None;
    for page in 0..5 {
        let (port, server) = server_with_fault([state(10_000), state(0)], false, None, Some((0, "very-sparse")));
        let account = AccountConfig {
            iri: source.clone(), source_account_identifier: ACCOUNT.into(),
            host: "127.0.0.1".into(), port, use_tls: false,
            username: "test".into(), password: "synthetic".into(), sync_interval_minutes: 15,
            monitored_folders: vec!["INBOX".into()],
        };
        let db_for_page = db.clone();
        let result = tokio::task::spawn_blocking(move || {
            let (_tx, rx) = watch::channel(false);
            history_scan(&account, &db_for_page, &rx, "INBOX", 2, &format!("gap-{page}"), false)
        }).await.unwrap();
        let trace = server.join().unwrap();
        assert_eq!(result, Ok(if page == 4 { 1 } else { 0 }));
        assert!(trace.search_counts.len() <= 4);
        let key = format!("history:{}", partition(ACCOUNT, "INBOX"));
        let raw = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap().unwrap();
        let state: HistoryCursor = serde_json::from_str(&raw).unwrap();
        if let Some(previous) = previous { assert!(state.next_before_uid < previous); }
        previous = Some(state.next_before_uid);
    }
    let captured = rows(&db, &source).await;
    assert_eq!(captured.len(), 1);
    assert!(captured.contains(&format!("imap:{ACCOUNT}:INBOX:9:1")));
}

#[tokio::test]
async fn qa_red_previously_staged_uid_missing_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("qa19.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let mut db = DbExecutor::new(conn, path.clone());
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    let first = snapshot_request_fault_mode(&db, &source, "INBOX", "R", [state(4), state(3)], false, Some((0, 4))).await;
    assert!(first.0.is_err());
    assert_eq!(rows(&db, &source).await.len(), 1);
    assert!(rows(&db, &source).await.contains(&format!("imap:{ACCOUNT}:INBOX:9:3")));
    drop(db);
    db = DbExecutor::new(crate::owl::Connection::open(&path).unwrap(), path);
    let retry = snapshot_request_fault_mode(&db, &source, "INBOX", "R", [state(4), state(3)], false, Some((0, 3))).await;
    assert_eq!(retry.0, Ok(2));
    assert_eq!(retry.1.bodies, [(0, 4)]);
    assert!(retry.1.commands.iter().any(|cmd| cmd.starts_with("UID FETCH 4 ")));
    assert!(!retry.1.commands.iter().any(|cmd| cmd.starts_with("UID FETCH 3")));
    let captured = rows(&db, &source).await;
    assert_eq!(captured.len(), 2);
    assert!(captured.contains(&format!("imap:{ACCOUNT}:INBOX:9:3")));
    assert!(captured.contains(&format!("imap:{ACCOUNT}:INBOX:9:4")));
}

#[tokio::test]
async fn checkpoint_revalidates_raw_identity_in_its_write_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("raw-race.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    let (notify, notified) = std::sync::mpsc::channel();
    let (resume, resumed) = std::sync::mpsc::channel();
    let (port, server) = server_with_hook([state(4), state(0)], false, None, None, Some((notify, resumed)));
    let account = AccountConfig {
        iri: source.clone(), source_account_identifier: ACCOUNT.into(), host: "127.0.0.1".into(),
        port, use_tls: false, username: "test".into(), password: "synthetic".into(),
        sync_interval_minutes: 15, monitored_folders: vec!["INBOX".into()],
    };
    let db_for_scan = db.clone();
    let scan = tokio::task::spawn_blocking(move || {
        let (_tx, rx) = watch::channel(false);
        history_scan(&account, &db_for_scan, &rx, "INBOX", 2, "race", false)
    });
    tokio::task::spawn_blocking(move || notified.recv_timeout(Duration::from_secs(15)).unwrap()).await.unwrap();
    let key = format!("history:{}", partition(ACCOUNT, "INBOX"));
    let before = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap();
    let external = format!("imap:{ACCOUNT}:INBOX:9:3");
    let raw = staging::structured_event_iri(&source, Some(&external), None);
    db.write(move |conn| {
        let wrong = serde_json::json!({"account_iri":ACCOUNT,"folder":"INBOX","uid_validity":9,"uid":2}).to_string();
        crate::owl::replace_all_property_literals(conn, &raw, "foundation:rawSourceRef", &[&wrong], "test")
            .map_err(|e| e.to_string())?;
        Ok(String::new())
    }).await.unwrap();
    resume.send(()).unwrap();
    assert!(scan.await.unwrap().is_err());
    server.join().unwrap();
    assert_eq!(checkpoint::load_checkpoint(&db, &source, &key).await.unwrap(), before);
}

#[tokio::test]
async fn replay_rejects_existing_raw_with_inconsistent_source_identity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("qa19-inconsistent.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    assert!(snapshot_request_fault_mode(&db, &source, "INBOX", "R", [state(4), state(3)], false, Some((0, 4))).await.0.is_err());
    let external = format!("imap:{ACCOUNT}:INBOX:9:3");
    let raw = staging::structured_event_iri(&source, Some(&external), None);
    db.write(move |conn| {
        let wrong = serde_json::json!({"account_iri":ACCOUNT,"folder":"INBOX","uid_validity":9,"uid":2}).to_string();
        crate::owl::replace_all_property_literals(conn, &raw, "foundation:rawSourceRef", &[&wrong], "test")
            .map_err(|e| e.to_string())?;
        Ok(String::new())
    }).await.unwrap();
    let key = format!("history:{}", partition(ACCOUNT, "INBOX"));
    let before = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap();
    let (retry, trace) = snapshot_request_fault_mode(&db, &source, "INBOX", "R", [state(4), state(3)], false, Some((0, 3))).await;
    assert!(retry.is_err());
    assert!(trace.bodies.is_empty());
    assert_eq!(checkpoint::load_checkpoint(&db, &source, &key).await.unwrap(), before);
}

#[tokio::test]
async fn already_revalidated_legacy_state_rejects_late_old_request() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy-already-reset.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    assert_eq!(snapshot_request(&db, &source, "INBOX", "old-R", [state(4), state(3)]).await.0, Ok(2));
    let epoch10 = [BoxState { high: 4, epoch: 10 }, state(3)];
    assert_eq!(snapshot_request_mode(&db, &source, "INBOX", "new-S", epoch10, true).await.0, Ok(2));
    let binding_key = format!("history-request:{}:{}", partition(ACCOUNT, "INBOX"), hex::encode(sha2::Sha256::digest(b"old-R")));
    let binding = checkpoint::checkpoint_iri(&source, &binding_key);
    db.write(move |conn| {
        Individual::retract(conn, &binding, "test").map_err(|e| e.to_string())?;
        Ok(String::new())
    }).await.unwrap();
    let key = format!("history:{}", partition(ACCOUNT, "INBOX"));
    let original = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap().unwrap();
    let mut legacy: serde_json::Value = serde_json::from_str(&original).unwrap();
    legacy.as_object_mut().unwrap().remove("request_binding_version");
    legacy.as_object_mut().unwrap().remove("legacy_receipt_epochs");
    checkpoint::advance_checkpoint_after_staged_page(&db, &source, &key, Some(&original), &legacy.to_string(), &[]).await.unwrap();
    let raw_before = rows(&db, &source).await;
    let (late, trace) = snapshot_request(&db, &source, "INBOX", "old-R", epoch10).await;
    assert!(late.is_err(), "old receipt must not authorize a page in the new epoch");
    assert!(trace.bodies.is_empty());
    assert_eq!(rows(&db, &source).await, raw_before);
    let current = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap().unwrap();
    let before: serde_json::Value = serde_json::from_str(&legacy.to_string()).unwrap();
    let after: serde_json::Value = serde_json::from_str(&current).unwrap();
    assert_eq!(before["next_before_uid"], after["next_before_uid"]);
}

#[tokio::test]
async fn legacy_pending_request_remains_bound_when_folder_is_revalidated() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy-pending.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    assert!(snapshot_request_fault_mode(&db, &source, "INBOX", "old-pending", [state(4), state(3)], false, Some((0, 4))).await.0.is_err());
    let binding_key = format!("history-request:{}:{}", partition(ACCOUNT, "INBOX"), hex::encode(sha2::Sha256::digest(b"old-pending")));
    let binding = checkpoint::checkpoint_iri(&source, &binding_key);
    db.write(move |conn| {
        Individual::retract(conn, &binding, "test").map_err(|e| e.to_string())?;
        Ok(String::new())
    }).await.unwrap();
    let key = format!("history:{}", partition(ACCOUNT, "INBOX"));
    let original = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap().unwrap();
    let mut legacy: serde_json::Value = serde_json::from_str(&original).unwrap();
    legacy.as_object_mut().unwrap().remove("request_binding_version");
    legacy.as_object_mut().unwrap().remove("legacy_receipt_epochs");
    legacy["pending"].as_object_mut().unwrap().remove("next_before_uid");
    checkpoint::advance_checkpoint_after_staged_page(&db, &source, &key, Some(&original), &legacy.to_string(), &[]).await.unwrap();
    let epoch10 = [BoxState { high: 4, epoch: 10 }, state(3)];
    assert_eq!(snapshot_request_mode(&db, &source, "INBOX", "new-S", epoch10, true).await.0, Ok(2));
    let before = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap();
    let before_raw = rows(&db, &source).await;
    let (late, trace) = snapshot_request(&db, &source, "INBOX", "old-pending", epoch10).await;
    assert!(late.is_err());
    assert!(trace.bodies.is_empty());
    assert_eq!(checkpoint::load_checkpoint(&db, &source, &key).await.unwrap(), before);
    assert_eq!(rows(&db, &source).await, before_raw);
}

#[tokio::test]
async fn legacy_receipt_request_cannot_advance_after_generation_revalidation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy-receipt.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    assert_eq!(snapshot_request(&db, &source, "INBOX", "old-R", [state(4), state(3)]).await.0, Ok(2));
    // Simulate a completed receipt written by candidate 0067b63 before
    // request-generation binding existed.
    let binding_key = format!("history-request:{}:{}", partition(ACCOUNT, "INBOX"), hex::encode(sha2::Sha256::digest(b"old-R")));
    let binding = checkpoint::checkpoint_iri(&source, &binding_key);
    db.write(move |conn| {
        Individual::retract(conn, &binding, "test").map_err(|e| e.to_string())?;
        Ok(String::new())
    }).await.unwrap();
    let history_key = format!("history:{}", partition(ACCOUNT, "INBOX"));
    let original = checkpoint::load_checkpoint(&db, &source, &history_key).await.unwrap().unwrap();
    let mut legacy: serde_json::Value = serde_json::from_str(&original).unwrap();
    legacy.as_object_mut().unwrap().remove("request_binding_version");
    legacy.as_object_mut().unwrap().remove("legacy_receipt_epochs");
    checkpoint::advance_checkpoint_after_staged_page(
        &db, &source, &history_key, Some(&original), &legacy.to_string(), &[],
    ).await.unwrap();
    let epoch10 = [BoxState { high: 4, epoch: 10 }, state(3)];
    assert_eq!(snapshot_request_mode(&db, &source, "INBOX", "new-S", epoch10, true).await.0, Ok(2));
    let key = format!("history:{}", partition(ACCOUNT, "INBOX"));
    let before = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap();
    let before_raw = rows(&db, &source).await;
    let (late, trace) = snapshot_request(&db, &source, "INBOX", "old-R", epoch10).await;
    assert!(late.is_err(), "legacy request must not advance the new generation");
    assert!(trace.bodies.is_empty());
    assert_eq!(checkpoint::load_checkpoint(&db, &source, &key).await.unwrap(), before);
    assert_eq!(rows(&db, &source).await, before_raw);
}

#[tokio::test]
async fn qa_red_late_request_cannot_advance_new_generation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("qa20.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let mut db = DbExecutor::new(conn, path.clone());
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    assert_eq!(snapshot_request(&db, &source, "INBOX", "R", [state(4), state(3)]).await.0, Ok(2));
    assert_eq!(snapshot_request(&db, &source, "INBOX", "R", [state(4), state(3)]).await.0, Ok(2));
    let epoch10 = [BoxState { high: 4, epoch: 10 }, state(3)];
    assert!(snapshot_request(&db, &source, "INBOX", "S", epoch10).await.0.is_err());
    assert_eq!(snapshot_request_mode(&db, &source, "INBOX", "S", epoch10, true).await.0, Ok(2));
    let key = format!("history:{}", partition(ACCOUNT, "INBOX"));
    let before = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap();
    let before_raw = rows(&db, &source).await;
    drop(db);
    db = DbExecutor::new(crate::owl::Connection::open(&path).unwrap(), path);
    let (late, trace) = snapshot_request(&db, &source, "INBOX", "R", epoch10).await;
    assert!(late.is_err(), "old generation request must be rejected");
    assert!(trace.bodies.is_empty());
    assert_eq!(checkpoint::load_checkpoint(&db, &source, &key).await.unwrap(), before);
    assert_eq!(rows(&db, &source).await, before_raw);
}

#[tokio::test]
async fn revalidation_retry_stops_if_generation_changes_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history-revalidation-race.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    assert_eq!(snapshot_request(&db, &source, "Arquivo/Enviados", "first", [state(3); 2]).await.0, Ok(2));
    let epoch10 = [state(3), BoxState { high: 3, epoch: 10 }];
    let (partial, _) = snapshot_request_fault_mode(&db, &source, "Arquivo/Enviados", "revalidate", epoch10, true, Some((1, 3))).await;
    assert!(partial.is_err());
    let key = format!("history:{}", partition(ACCOUNT, "Arquivo/Enviados"));
    let before = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap();
    let epoch11 = [state(3), BoxState { high: 3, epoch: 11 }];
    let (error, trace) = snapshot_request_mode(&db, &source, "Arquivo/Enviados", "revalidate", epoch11, true).await;
    assert!(error.is_err());
    assert!(trace.bodies.is_empty());
    assert_eq!(checkpoint::load_checkpoint(&db, &source, &key).await.unwrap(), before);
}

#[tokio::test]
async fn failed_live_folder_does_not_prevent_other_folder_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("independent-folder.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    assert_eq!(run(&db, &source, [state(3); 2], false, None).await.0, Ok(0));
    let (port, live_server) = server_with_fault([state(3), state(4)], false, None, Some((0, "access")));
    let mut account = AccountConfig {
        iri: source.clone(), source_account_identifier: ACCOUNT.into(),
        host: "127.0.0.1".into(), port, use_tls: false,
        username: "test".into(), password: "synthetic".into(), sync_interval_minutes: 15,
        monitored_folders: vec!["INBOX".into(), "Arquivo/Enviados".into()],
    };
    let db_for_live = db.clone();
    let account_for_live = account.clone();
    let live = tokio::task::spawn_blocking(move || {
        let (_tx, rx) = watch::channel(false);
        scan(&account_for_live, &db_for_live, None, &rx)
    }).await.unwrap();
    live_server.join().unwrap();
    assert!(live.is_err());
    assert_eq!(cursor(&db, &source, "Arquivo/Enviados").await.last_uid, 4);
    assert_eq!(rows(&db, &source).await.len(), 1);
    let (history_port, history_server) = server([state(3), state(4)], false, None);
    account.port = history_port;
    let (_cancel_tx, cancel) = watch::channel(false);
    let (reply, response) = oneshot::channel();
    process_history_request(None, &db, &source, &account, &cancel, HistoryRequest {
        folder: "Arquivo/Enviados".into(), limit: 2, request_id: "independent".into(),
        revalidate_generation: false, reply,
    }).await;
    assert_eq!(response.await.unwrap(), Ok(2));
    let trace = history_server.join().unwrap();
    assert_eq!(trace.bodies, [(1, 3)]);
    assert_eq!(rows(&db, &source).await.len(), 2);
    assert_eq!(cursor(&db, &source, "Arquivo/Enviados").await.last_uid, 4);
}

#[tokio::test]
async fn recovery_search_and_folder_failures_leave_no_exhausted_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("snapshot-failures.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let db = DbExecutor::new(conn, path);
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT).await.unwrap();
    for fault in ["access", "search", "search-page"] {
        let (port, server) = server_with_fault([state(3); 2], false, None, Some((0, fault)));
        let account = AccountConfig {
            iri: source.clone(), source_account_identifier: ACCOUNT.into(),
            host: "127.0.0.1".into(), port, use_tls: false,
            username: "test".into(), password: "synthetic".into(), sync_interval_minutes: 15,
            monitored_folders: vec!["INBOX".into(), "Arquivo/Enviados".into()],
        };
        let db_for_run = db.clone();
        let result = tokio::task::spawn_blocking(move || {
            let (_tx, rx) = watch::channel(false);
            history_scan(&account, &db_for_run, &rx, "INBOX", 2, "failed", false)
        }).await.unwrap();
        let trace = server.join().unwrap();
        assert!(result.is_err());
        assert!(trace.bodies.is_empty());
        let key = format!("history:{}", partition(ACCOUNT, "INBOX"));
        let checkpoint = checkpoint::load_checkpoint(&db, &source, &key).await.unwrap();
        if fault == "search-page" || fault == "search" {
            let saved: HistoryCursor = serde_json::from_str(checkpoint.as_deref().unwrap()).unwrap();
            assert_eq!(saved.initial_before_uid, 4);
            assert_eq!(saved.next_before_uid, 4);
            assert!(saved.pending.is_none());
        } else {
            assert!(checkpoint.is_none());
        }
    }
    assert_eq!(snapshot_request(&db, &source, "Arquivo/Enviados", "sent", [state(3); 2]).await.0, Ok(2));
    assert_eq!(snapshot_request(&db, &source, "INBOX", "recovered", [state(3); 2]).await.0, Ok(2));
    assert_eq!(rows(&db, &source).await.len(), 4);
}

#[tokio::test]
async fn scanner_never_uses_unseen_or_a_writable_mailbox() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incremental.sqlite");
    let mut conn = crate::owl::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    let mut db = DbExecutor::new(conn, path.clone());
    let source = crate::data_sync::integrated_library::ensure_data_source(&db, "imap", ACCOUNT)
        .await
        .unwrap();
    let (first, trace) = run(&db, &source, [state(10); 2], false, None).await;
    assert_eq!(first, Ok(0));
    assert_eq!(
        trace
            .commands
            .iter()
            .filter(|cmd| cmd.starts_with("EXAMINE "))
            .count(),
        2
    );
    assert!(trace.bodies.is_empty() && rows(&db, &source).await.is_empty());
    let (bad, _) = run(&db, &source, [state(130); 2], false, Some((0, 86))).await;
    assert_eq!(
        bad,
        Err("Incomplete IMAP page; retaining checkpoint".into())
    );
    assert_eq!(cursor(&db, &source, "INBOX").await.last_uid, 60);
    let partial = rows(&db, &source).await;
    // Sent can progress even while INBOX is missing a body on its second page.
    assert_eq!(partial.len(), 75 + 120);
    assert_eq!(cursor(&db, &source, "Arquivo/Enviados").await.last_uid, 130);
    drop(db);
    db = DbExecutor::new(crate::owl::Connection::open(&path).unwrap(), path);
    let (ok, trace) = run(&db, &source, [state(130); 2], false, None).await;
    assert_eq!(ok, Ok(70));
    assert!(trace.commands.iter().all(|c| !c.contains("UNSEEN")
        && !c.contains("SELECT")
        && !c.contains("STORE")
        && !c.contains("EMAILID")));
    let all = rows(&db, &source).await;
    assert_eq!(all.len(), 240);
    assert!(partial.is_subset(&all));
    for folder in ["INBOX", "Arquivo/Enviados"] {
        for uid in 11..=130 {
            assert!(all.contains(&format!("imap:{ACCOUNT}:{folder}:9:{uid}")));
        }
        assert_eq!(cursor(&db, &source, folder).await.last_uid, 130);
    }
    for _ in 0..3 {
        let (result, trace) = run(&db, &source, [state(130); 2], false, None).await;
        assert_eq!(result, Ok(0));
        assert!(trace.bodies.is_empty());
    }
    assert_eq!(rows(&db, &source).await, all);
    let inbox = cursor(&db, &source, "INBOX").await;
    let (sent, trace) = run(&db, &source, [state(130), state(131)], false, None).await;
    assert_eq!(sent, Ok(1));
    assert_eq!(trace.bodies, [(1, 131)]);
    let reset = [state(130), BoxState { high: 7, epoch: 10 }];
    let (done, trace) = run(&db, &source, reset, true, None).await;
    assert_eq!(done, Ok(3));
    assert!(trace.commands.iter().any(|s| s.contains(" SINCE ")));
    assert!(trace.commands.iter().any(|c| c.contains("EMAILID")));
    assert_eq!(trace.bodies, [(1, 7), (1, 6), (1, 5)]);
    assert_eq!(cursor(&db, &source, "INBOX").await, inbox);
    let after = cursor(&db, &source, "Arquivo/Enviados").await;
    assert_eq!(
        (after.uid_validity, after.last_uid, after.reconcile_through),
        (10, 7, None)
    );
    assert_eq!(rows(&db, &source).await.len(), 244);
    assert_eq!(run(&db, &source, reset, true, None).await.0, Ok(0));

    // Rebuild again, this time interrupt reconciliation itself. Keep the
    // high-water boundary until the last recovery page is durable.
    let interrupted = [
        state(130),
        BoxState {
            high: 60,
            epoch: 11,
        },
    ];
    let (bad, _) = run(&db, &source, interrupted, true, Some((1, 55))).await;
    assert!(bad.is_err());
    let pending = cursor(&db, &source, "Arquivo/Enviados").await;
    assert_eq!(
        (pending.last_uid, pending.reconcile_through, pending.since),
        (50, Some(60), after.since)
    );
    let (done, trace) = run(&db, &source, interrupted, true, None).await;
    assert_eq!(done, Ok(10));
    assert!(trace
        .commands
        .iter()
        .any(|cmd| cmd.contains("INTERNALDATE")));
    assert_eq!(rows(&db, &source).await.len(), 300);
    assert_eq!(cursor(&db, &source, "INBOX").await, inbox);
    assert_eq!(
        cursor(&db, &source, "Arquivo/Enviados")
            .await
            .reconcile_through,
        None
    );
}

#[test]
fn canonical_identity_requires_objectid_or_unambiguous_evidence() {
    let key = |folder: &str, headers: &str, body: &str, object: Option<&str>| {
        let raw = format!("{headers}From: a@example.test\r\nTo: b@example.test\r\n\r\n{body}");
        let ack = DataSyncImapAckContext {
            folder: folder.into(),
            account_iri: ACCOUNT.into(),
            uid: 4,
            uid_validity: 1,
        };
        let obj: serde_json::Value =
            serde_json::from_str(&payload(raw.as_bytes(), &ack, object).unwrap()).unwrap();
        obj["canonical_message_id"].as_str().unwrap().to_owned()
    };
    let header = "Message-ID: <one@example.test>\r\n";
    assert_eq!(
        key("A", header, "same", None),
        key("B", header, "same", None)
    );
    assert_ne!(
        key("A", header, "same", None),
        key("B", header, "different", None)
    );
    for bad in [
        "",
        "Message-ID: <>\r\n",
        "Message-ID: <x>\r\n",
        &header.repeat(2),
    ] {
        assert_ne!(key("A", bad, "same", None), key("B", bad, "same", None));
    }
    assert_eq!(
        key("A", "", "same", Some("ID1")),
        key("B", "", "same", Some("ID1"))
    );
    assert_ne!(
        key("A", header, "same", Some("ID1")),
        key("B", header, "same", Some("id1"))
    );
}

#[test]
fn quiet_idle_expires_and_poll_intervals_do_not_depend_on_inbox_mail() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
        write!(stream, "* OK hello\r\n").unwrap();
        let mut observed_idle = false;
        while let Some(line) = lines.next() {
            let line = line.unwrap();
            let (tag, cmd) = line.split_once(' ').unwrap();
            match cmd.split_whitespace().next().unwrap() {
                "LOGIN" => (),
                "CAPABILITY" => write!(stream, "* CAPABILITY IMAP4rev1 IDLE\r\n").unwrap(),
                "EXAMINE" => {
                    write!(stream, "* 0 EXISTS\r\n* OK [UIDVALIDITY 9] current\r\n").unwrap()
                }
                "IDLE" => {
                    observed_idle = true;
                    write!(stream, "+ waiting\r\n").unwrap();
                    assert_eq!(lines.next().unwrap().unwrap(), "DONE");
                }
                "LOGOUT" => {
                    write!(stream, "* BYE done\r\n{tag} OK done\r\n").unwrap();
                    break;
                }
                _ => panic!("unexpected idle operation"),
            }
            write!(stream, "{tag} OK done\r\n").unwrap();
        }
        assert!(observed_idle);
    });
    let mut account = AccountConfig {
        iri: "test".into(),
        source_account_identifier: ACCOUNT.into(),
        host: "127.0.0.1".into(),
        port,
        use_tls: false,
        username: "test".into(),
        password: "synthetic".into(),
        sync_interval_minutes: 0,
        monitored_folders: vec!["INBOX".into(), "Arquivo/Enviados".into()],
    };
    assert_eq!(poll_interval(&account), Duration::from_secs(900));
    for minutes in [5, 15, 30, 60] {
        account.sync_interval_minutes = minutes;
        assert_eq!(
            poll_interval(&account),
            Duration::from_secs(minutes as u64 * 60)
        );
    }
    let (_tx, rx) = watch::channel(false);
    let deadline = std::time::Instant::now() + Duration::from_millis(300);
    assert!(!idle_connect(&account, &rx, deadline).unwrap());
    assert!(std::time::Instant::now() >= deadline);
    server.join().unwrap();
}
