#![cfg(feature = "synthetic-harness")]

use std::{sync::Arc, time::{Duration, Instant}};
use FOUNDATION_tauri_app_lib::whatsapp_official_ingress::synthetic_wait_for_worker;

#[tokio::test]
async fn worker_consumes_wake_once_and_preserves_later_wakes() {
    let (stop, mut finished) = tokio::sync::watch::channel(false);
    let wake = Arc::new(tokio::sync::Notify::new());
    let idle = Duration::from_millis(60);

    // A notification while a scan is running is consumed by the next wait.
    wake.notify_one();
    assert_eq!(synthetic_wait_for_worker(&mut finished, &wake, idle).await, Some(true));
    let start = Instant::now();
    assert_eq!(synthetic_wait_for_worker(&mut finished, &wake, idle).await, Some(false));
    assert!(start.elapsed() >= Duration::from_millis(40), "a consumed wake must not trigger a hot loop");

    // A later arrival while the worker waits still wakes it immediately.
    let notifier = wake.clone();
    let task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        notifier.notify_one();
    });
    assert_eq!(synthetic_wait_for_worker(&mut finished, &wake, Duration::from_secs(1)).await, Some(true));
    task.await.unwrap();
    assert_eq!(synthetic_wait_for_worker(&mut finished, &wake, idle).await, Some(false));

    stop.send(true).unwrap();
    assert_eq!(synthetic_wait_for_worker(&mut finished, &wake, idle).await, None);
}
