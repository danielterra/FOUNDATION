//! Priorities for pending local database writes.
//!
//! Lower values are selected first by foundation-core's global write queue.
pub const USER_ACTION: u8 = 0;
pub const DEFAULT: u8 = 1;
pub const BACKGROUND: u8 = 2;

#[cfg(test)]
mod tests {
    use super::{BACKGROUND, USER_ACTION};
    use crate::owl::{DbExecutor, Object, Triple};
    use std::time::Duration;

    #[tokio::test]
    async fn user_write_runs_between_background_commits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("priority-commit.sqlite");
        let conn = foundation_core::eavto::initialize_db(&path).unwrap();
        let executor = DbExecutor::new(conn, path);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (order_tx, order_rx) = std::sync::mpsc::channel();
        let first_executor = executor.clone();
        let first_order = order_tx.clone();
        let first = tokio::spawn(async move {
            first_executor
                .write_with_priority(BACKGROUND, move |conn| {
                    foundation_core::eavto::with_transaction(conn, |conn| {
                        crate::owl::assert_raw_triples_with_tx(
                            conn,
                            &[Triple::new(
                                "test:message1",
                                "test:value",
                                Object::Integer(1),
                            )],
                            "priority-test",
                        )
                        .map_err(|e| e.to_string())?;
                        started_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        Ok(())
                    })?;
                    first_order.send("p2-first-committed").unwrap();
                    Ok(String::new())
                })
                .await
        });
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();

        let second_order = order_tx.clone();
        let second = executor.write_with_priority(BACKGROUND, move |conn| {
            crate::owl::assert_raw_triples_with_tx(
                conn,
                &[Triple::new(
                    "test:message2",
                    "test:value",
                    Object::Integer(2),
                )],
                "priority-test",
            )
            .map_err(|e| e.to_string())?;
            second_order.send("p2-second-committed").unwrap();
            Ok(String::new())
        });
        tokio::pin!(second);
        assert!(tokio::time::timeout(Duration::from_millis(10), &mut second)
            .await
            .is_err());

        let p0_order = order_tx;
        let p0 = executor.write_with_priority(USER_ACTION, move |conn| {
            let first = crate::owl::get_literal_property(conn, "test:message1", "test:value")
                .map_err(|e| e.to_string())?;
            let second = crate::owl::get_literal_property(conn, "test:message2", "test:value")
                .map_err(|e| e.to_string())?;
            if first.as_deref() != Some("1") || second.is_some() {
                return Err(format!(
                    "unexpected committed facts: first={first:?}, second={second:?}"
                ));
            }
            p0_order.send("p0-observed-first-commit").unwrap();
            Ok(String::new())
        });
        tokio::pin!(p0);
        assert!(tokio::time::timeout(Duration::from_millis(10), &mut p0)
            .await
            .is_err());

        release_tx.send(()).unwrap();
        first.await.unwrap().unwrap();
        p0.await.unwrap();
        second.await.unwrap();
        assert_eq!(
            order_rx.try_iter().collect::<Vec<_>>(),
            vec![
                "p2-first-committed",
                "p0-observed-first-commit",
                "p2-second-committed"
            ]
        );
    }
}
