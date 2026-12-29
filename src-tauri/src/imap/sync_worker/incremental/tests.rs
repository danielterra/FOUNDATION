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
}

fn server(
    boxes: [BoxState; 2],
    objectid: bool,
    omit: Option<(usize, u32)>,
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
                    let b = boxes[i];
                    reply = format!(
                        "* {} EXISTS\r\n* OK [UIDVALIDITY {}] epoch\r\n* OK [UIDNEXT {}] high\r\n",
                        b.high,
                        b.epoch,
                        b.high + 1
                    );
                } else if let Some(range) = cmd.strip_prefix("UID SEARCH UID ") {
                    let (lo, hi) = range
                        .split_ascii_whitespace()
                        .next()
                        .unwrap()
                        .split_once(':')
                        .unwrap();
                    let (lo, hi) = (lo.parse::<u32>().unwrap(), hi.parse::<u32>().unwrap());
                    assert_eq!(hi, boxes[i].high);
                    // Include a stale UID deliberately and return the rest out of order.
                    let ids = (lo.saturating_sub(1).max(1)..=hi).rev().collect::<Vec<_>>();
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
                                let body=format!("Message-ID: <m{uid}@example.test>\r\nFrom: sender@example.test\r\nTo: user@example.test\r\nDate: Sat, 2 Jan 2027 11:00:00 +0000\r\nSubject: test\r\n\r\n{uid}");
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
