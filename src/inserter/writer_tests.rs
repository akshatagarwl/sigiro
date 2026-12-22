use super::*;
use sigiro_segments::otlp::{InputFormat, transform_logs};

fn logs(project: &str, bodies: &[&str]) -> IngestMsg {
    let records: Vec<String> = bodies
        .iter()
        .map(|body| {
            format!(
                r#"{{"timeUnixNano":"1764000000000000000","severityText":"INFO","body":{{"stringValue":"{body}"}}}}"#
            )
        })
        .collect();
    let json = format!(
        r#"{{"resourceLogs":[{{"resource":{{"attributes":[{{"key":"service.name","value":{{"stringValue":"writer-test"}}}}]}},"scopeLogs":[{{"logRecords":[{}]}}]}}]}}"#,
        records.join(",")
    );
    let (batch, _) = transform_logs(json.as_bytes(), InputFormat::Json).expect("valid OTLP JSON");
    IngestMsg::Logs {
        project_id: project.to_string(),
        batch,
    }
}

/// A local DuckLake project opened exactly as `sigiro serve` opens it.
fn local_pool() -> (tempfile::TempDir, Arc<ProjectPool>) {
    let dir = tempfile::tempdir().unwrap();
    let data = camino::Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
    let pool = Arc::new(ProjectPool::new(
        data,
        8,
        crate::storage::StorageMode::local(),
    ));
    (dir, pool)
}

fn schedule(idle: Duration) -> MaintenanceSchedule {
    MaintenanceSchedule {
        idle,
        ..MaintenanceSchedule::new(Duration::from_secs(3600), Some(256))
    }
}

fn router(pool: &Arc<ProjectPool>, idle: Duration) -> MsgRouter {
    MsgRouter::with_parts(
        Arc::clone(pool),
        DiskCapacityState::disabled(),
        QueueBudget::new(64 << 20, 16 << 20),
        schedule(idle),
    )
}

fn stored_logs(pool: &ProjectPool, project: &str) -> i64 {
    let readers = pool.create_project(project).unwrap();
    let reader = readers.get().unwrap();
    reader
        .query_row("SELECT count(*) FROM lake.sigiro_logs", [], |row| {
            row.get(0)
        })
        .unwrap()
}

/// Wait for the project's writer to exit, after it went idle or found its
/// database invalidated. It leaves `router.writers` last, after returning or
/// discarding its connection. A fixed 1.5 s sleep was not enough on a loaded
/// CI runner, where the idle maintenance can take longer.
async fn wait_for_writer_exit(router: &MsgRouter, project: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while router.writers.contains_key(project) {
        assert!(
            std::time::Instant::now() < deadline,
            "writer did not exit within 30 s"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_is_acknowledged_once_its_rows_are_committed() {
    let (_dir, pool) = local_pool();
    let router = router(&pool, Duration::from_secs(60));
    router
        .send(logs("p", &["one", "two", "three"]), None)
        .await
        .unwrap();

    assert_eq!(stored_logs(&pool, "p"), 3);
    router.shutdown_and_wait().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_requests_all_commit() {
    let (_dir, pool) = local_pool();
    let router = Arc::new(router(&pool, Duration::from_secs(60)));
    let sends: Vec<_> = (0..50)
        .map(|i| {
            let router = Arc::clone(&router);
            tokio::spawn(async move {
                router
                    .send(logs("p", &[&format!("request {i}")]), None)
                    .await
            })
        })
        .collect();
    for send in sends {
        send.await.unwrap().unwrap();
    }
    assert_eq!(stored_logs(&pool, "p"), 50);
    router.shutdown_and_wait().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn small_commits_are_inlined_and_a_checkpoint_writes_one_file_per_table() {
    let (_dir, pool) = local_pool();
    let router = router(&pool, Duration::from_secs(60));
    for i in 0..40 {
        router
            .send(logs("p", &[&format!("turn {i}")]), None)
            .await
            .unwrap();
    }
    router.shutdown_and_wait().await.unwrap();

    let conn = pool.create_project_writer("p").unwrap();
    let (files, inlined) = crate::storage_health::catalog_counts(&conn).unwrap();

    assert_eq!((files, inlined), (0, 41));
    assert!(matches!(run_checkpoint(&conn, 64), CheckpointOutcome::Done));
    let (files, inlined) = crate::storage_health::catalog_counts(&conn).unwrap();
    assert_eq!(
        (files, inlined),
        (2, 0),
        "one file each for sigiro_logs and storage_format"
    );
    pool.return_writer("p", conn);
    assert_eq!(stored_logs(&pool, "p"), 40);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_writer_returns_its_connection_and_restarts_on_the_next_request() {
    let (_dir, pool) = local_pool();
    let router = router(&pool, Duration::from_millis(200));
    router
        .send(logs("p", &["before idle"]), None)
        .await
        .unwrap();
    assert!(router.writers.contains_key("p"));

    wait_for_writer_exit(&router, "p").await;

    pool.return_writer("p", pool.take_writer("p").expect("writer returned"));

    router.send(logs("p", &["after idle"]), None).await.unwrap();
    assert_eq!(stored_logs(&pool, "p"), 2);
    router.shutdown_and_wait().await.unwrap();
}

/// An out-of-memory rollback makes DuckDB invalidate the database, after
/// which every statement on it fails. The writer must drop the instance so
/// the next request reopens the project, instead of failing until a restart.
/// The test swaps the writer's `lake` for a DuckDB file and invalidates it
/// with `debug_checkpoint_abort`, which fails the same way. A request sent
/// before the invalidated writer exits is failed with it (also retryable), so
/// the test waits for that exit before sending the next one.
#[tokio::test(flavor = "multi_thread")]
async fn an_invalidated_database_reopens_on_the_next_request() {
    let dir = tempfile::tempdir().unwrap();
    let data = camino::Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
    let pool = Arc::new(
        ProjectPool::new(data, 8, crate::storage::StorageMode::local())
            .with_test_settings("SET debug_checkpoint_abort = 'before_header';"),
    );
    let router = router(&pool, Duration::from_millis(200));
    router.send(logs("p", &["before"]), None).await.unwrap();
    wait_for_writer_exit(&router, "p").await;

    let conn = pool.take_writer("p").unwrap();
    let doomed = dir.path().join("invalidated.duckdb");
    conn.execute_batch(&format!(
        "USE memory; DETACH lake; ATTACH '{}' AS lake; USE lake;",
        doomed.display()
    ))
    .unwrap();
    crate::schema::create_tables(&conn, "lake.").unwrap();
    let invalidate = conn.execute_batch("CHECKPOINT lake;");
    assert!(
        invalidate
            .as_ref()
            .is_err_and(|e| e.to_string().contains("has been invalidated")),
        "the catalog is invalidated: {invalidate:?}"
    );
    pool.return_writer("p", conn);

    let failed = router.send(logs("p", &["lost"]), None).await;
    assert!(
        matches!(&failed, Err(RouterError::CommitFailed { message, .. }) if message.contains("has been invalidated")),
        "the request that finds the database invalidated fails: {failed:?}"
    );
    wait_for_writer_exit(&router, "p").await;
    router.send(logs("p", &["after"]), None).await.unwrap();
    assert_eq!(
        stored_logs(&pool, "p"),
        2,
        "the reopened project has both commits"
    );
    router.shutdown_and_wait().await.unwrap();
}

#[test]
fn a_failed_commit_stores_nothing_and_the_next_one_succeeds() {
    let conn = crate::pool::open_duckdb().unwrap();
    conn.execute_batch("ATTACH ':memory:' AS lake").unwrap();
    let mut tables = Tables::new(
        conn,
        InliningLimits {
            rows: 0,
            profiles: 0,
        },
    );
    let good = logs("p", &["kept"]);

    assert!(tables.commit(&[(&good, None), (&good, None)]).is_err());
    crate::schema::create_tables(&tables.conn, "lake.").unwrap();
    assert_eq!(
        tables.commit(&[(&good, None), (&good, None)]).unwrap().rows,
        2
    );
    let count: i64 = tables
        .conn
        .query_row("SELECT count(*) FROM lake.sigiro_logs", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(count, 2);
}

/// A `ROLLBACK` that runs out of memory leaves the writer inside the aborted
/// transaction, and the next commit's request-key lookup ran inside it too,
/// so ingest failed until a restart. The next commit must roll it back first.
#[test]
fn a_commit_after_a_failed_rollback_rolls_it_back_and_succeeds() {
    let conn = crate::pool::open_duckdb().unwrap();
    conn.execute_batch("ATTACH ':memory:' AS lake").unwrap();
    crate::schema::create_tables(&conn, "lake.").unwrap();
    let mut tables = Tables::new(
        conn,
        InliningLimits {
            rows: 0,
            profiles: 0,
        },
    );
    tables.conn.execute_batch("BEGIN TRANSACTION;").unwrap();
    assert!(tables.conn.execute_batch("SELECT error('boom');").is_err());
    tables.rollback_pending.set(true);

    let good = logs("p", &["kept"]);
    let key = RequestKey::of("logs", b"after an aborted transaction");
    assert_eq!(tables.commit(&[(&good, Some(key))]).unwrap().rows, 1);

    tables.rollback_pending.set(true);
    let next = logs("p", &["also kept"]);
    assert_eq!(
        tables.commit(&[(&next, None)]).unwrap().rows,
        1,
        "a failed ROLLBACK that still ended the transaction does not block commits"
    );
}

/// #187: an exporter retry resends the same request. Its key is committed
/// with the first copy's rows, so the retry is acknowledged and not stored
/// again: in the same group, in a later commit, and after the writer restarts.
#[tokio::test(flavor = "multi_thread")]
async fn a_retried_request_is_stored_once_even_after_a_restart() {
    let (_dir, pool) = local_pool();
    let key = RequestKey::of("logs", b"one export request");
    let other = RequestKey::of("logs", b"another export request");

    let router = router(&pool, Duration::from_secs(60));
    let (first, retry) = tokio::join!(
        router.send(logs("p", &["once"]), Some(key)),
        router.send(logs("p", &["once"]), Some(key)),
    );
    first.unwrap();
    retry.unwrap();
    router.send(logs("p", &["once"]), Some(key)).await.unwrap();
    assert_eq!(stored_logs(&pool, "p"), 1);
    router.shutdown_and_wait().await.unwrap();

    let router = super::MsgRouter::with_parts(
        Arc::clone(&pool),
        DiskCapacityState::disabled(),
        QueueBudget::new(64 << 20, 16 << 20),
        schedule(Duration::from_secs(60)),
    );
    router.send(logs("p", &["once"]), Some(key)).await.unwrap();
    assert_eq!(stored_logs(&pool, "p"), 1, "remembered across a restart");

    router
        .send(logs("p", &["once"]), Some(other))
        .await
        .unwrap();
    router.send(logs("p", &["no key"]), None).await.unwrap();
    router.send(logs("p", &["no key"]), None).await.unwrap();
    assert_eq!(
        stored_logs(&pool, "p"),
        4,
        "other keys and unkeyed requests are kept"
    );
    router.shutdown_and_wait().await.unwrap();
}

#[tokio::test]
async fn queued_bytes_are_bounded_and_a_full_budget_rejects_after_waiting() {
    let budget = QueueBudget::new(8 * PERMIT_BYTES, 4 * PERMIT_BYTES);
    let project = Arc::new(Semaphore::new(budget.project_permits as usize));
    let other = Arc::new(Semaphore::new(budget.project_permits as usize));

    assert_eq!(budget.permits_for(0), 1, "every request costs a permit");
    assert_eq!(
        budget.permits_for(100 * PERMIT_BYTES),
        4,
        "capped at the project share"
    );

    let wait = Duration::from_millis(50);
    let held = budget
        .acquire(&project, 4 * PERMIT_BYTES, wait)
        .await
        .unwrap();
    assert_eq!(budget.queued_bytes(), 4 * PERMIT_BYTES);
    assert!(
        budget.acquire(&project, 1, wait).await.is_none(),
        "the project's share is full"
    );
    let other_held = budget
        .acquire(&other, 4 * PERMIT_BYTES, wait)
        .await
        .unwrap();
    assert!(
        budget
            .acquire(&Arc::new(Semaphore::new(4)), 1, wait)
            .await
            .is_none(),
        "the global budget is full"
    );
    drop(held);
    drop(other_held);
    assert_eq!(budget.queued_bytes(), 0);
    assert!(budget.acquire(&project, 1, wait).await.is_some());
}

#[test]
fn checkpoint_retries_back_off_up_to_the_interval_and_never_stop() {
    let schedule = MaintenanceSchedule::new(Duration::from_secs(3600), Some(256));
    assert_eq!(schedule.file_budget, 64, "a quarter of 256 open files");
    let delays: Vec<u64> = (1..=10)
        .map(|failures| schedule.retry_after(failures).as_secs())
        .collect();
    assert_eq!(delays, [30, 60, 120, 240, 480, 960, 1920, 3600, 3600, 3600]);
    assert_eq!(schedule.retry_after(u32::MAX).as_secs(), 3600);
}

#[test]
fn many_new_files_bring_the_checkpoint_forward_unless_one_is_failing() {
    let mut maintenance = Maintenance::new(MaintenanceSchedule::new(
        Duration::from_secs(3600),
        Some(256),
    ));
    let now = Instant::now();
    assert!(!maintenance.is_due(now));
    maintenance.wrote(Written {
        rows: 64,
        files: 64,
        retries: 0,
    });
    assert!(maintenance.is_due(now));
    maintenance.failures = 1;
    assert!(
        !maintenance.is_due(now),
        "a failing checkpoint waits for its backoff"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_interrupts_a_writer_stuck_in_duckdb_within_one_deadline() {
    let conn = crate::pool::open_duckdb().unwrap();
    let (tx, _rx) = std_mpsc::channel();
    let handle = Arc::new(WriterHandle {
        id: 0,
        tx,
        open: parking_lot::Mutex::new(true),
        project_budget: Arc::new(Semaphore::new(1)),
        interrupt: conn.interrupt_handle(),
        thread: parking_lot::Mutex::new(None),
    });

    let thread = std::thread::spawn(move || {
        let result = conn.query_row("SELECT count(*) FROM range(1000000000000) a", [], |row| {
            row.get::<_, i64>(0)
        });
        assert!(result.is_err(), "the statement was interrupted");
    });
    *handle.thread.lock() = Some(thread);

    let started = Instant::now();
    let failures = stop_writers(vec![("p".to_string(), handle)], Duration::from_millis(200)).await;
    assert!(
        failures.is_empty(),
        "the interrupt stopped it: {failures:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_reports_a_writer_that_ignores_the_interrupt() {
    let conn = crate::pool::open_duckdb().unwrap();
    let (tx, _rx) = std_mpsc::channel();
    let handle = Arc::new(WriterHandle {
        id: 0,
        tx,
        open: parking_lot::Mutex::new(true),
        project_budget: Arc::new(Semaphore::new(1)),
        interrupt: conn.interrupt_handle(),
        thread: parking_lot::Mutex::new(None),
    });
    let thread = std::thread::spawn(|| std::thread::sleep(Duration::from_secs(5)));
    *handle.thread.lock() = Some(thread);

    let started = Instant::now();
    let failures = stop_writers(vec![("p".to_string(), handle)], Duration::from_millis(200)).await;
    assert_eq!(failures.len(), 1);
    assert!(failures[0].contains("did not stop"), "{failures:?}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "one deadline, not per-writer waits"
    );
}

#[test]
fn bounded_maintenance_merges_a_lake_with_too_many_files_in_batches() {
    let (_dir, pool) = local_pool();
    let conn = pool.create_project_writer("p").unwrap();
    conn.execute_batch("CALL lake.set_option('data_inlining_row_limit', 0)")
        .unwrap();
    for i in 0..120 {
        conn.execute_batch(&format!(
            "INSERT INTO lake.sigiro_logs (timestamp, observed_timestamp, service_name, \
             severity_number, severity_text, body) \
             VALUES (TIMESTAMP '2026-11-26 00:00:00', make_timestamptz({i}), 'many-files', 9, 'INFO', 'row {i}')"
        ))
        .unwrap();
    }
    let before = crate::storage_health::data_file_count(&conn).unwrap();
    assert!(before >= 120, "one file per insert: {before}");

    bounded_maintenance(&conn, 16, Duration::from_secs(60)).unwrap();
    let after = crate::storage_health::data_file_count(&conn).unwrap();
    assert!(after <= 2, "{before} files merged down to {after}");
    let rows: i64 = conn
        .query_row(
            "SELECT count(*) FROM lake.sigiro_logs WHERE service_name = 'many-files'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rows, 120);
}

/// A request dropped while its writer is still being opened, as happens when
/// a client gives up during overload, must not lose the project's writer
/// connection. One blocking thread, kept busy, holds the open in the queue
/// until the request has been dropped.
#[test]
fn a_request_dropped_while_its_writer_opens_keeps_the_connection() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (_dir, pool) = local_pool();
        pool.create_project("p").unwrap();
        let router = router(&pool, Duration::from_secs(60));

        let (release, blocked) = std_mpsc::channel::<()>();
        let busy = tokio::task::spawn_blocking(move || {
            blocked.recv().unwrap();
        });
        let dropped = tokio::time::timeout(
            Duration::from_millis(200),
            router.send(logs("p", &["dropped"]), None),
        )
        .await;
        assert!(dropped.is_err(), "the request was still opening its writer");
        release.send(()).unwrap();
        busy.await.unwrap();
        tokio::task::spawn_blocking(|| ()).await.unwrap();

        router.send(logs("p", &["after"]), None).await.unwrap();
        assert_eq!(stored_logs(&pool, "p"), 1);
        router.shutdown_and_wait().await.unwrap();
    });
}

/// A writer that is exiting still holds the project's connection, for as
/// long as a slow final checkpoint takes. A request that gives up while
/// waiting for it must not leave the next request to open a second writer
/// before the connection is back: that failed every write with "writer
/// already owned" until the old writer finished (#279).
#[tokio::test(flavor = "multi_thread")]
async fn a_request_dropped_while_a_writer_exits_does_not_fail_the_next_one() {
    let (_dir, pool) = local_pool();
    pool.create_project("p").unwrap();
    let router = router(&pool, Duration::from_secs(60));

    let conn = pool.take_writer("p").unwrap();
    let (tx, _rx) = std_mpsc::channel();
    let exiting = Arc::new(WriterHandle {
        id: u64::MAX,
        tx,
        open: parking_lot::Mutex::new(false),
        project_budget: Arc::new(Semaphore::new(1)),
        interrupt: conn.interrupt_handle(),
        thread: parking_lot::Mutex::new(None),
    });
    let returning = Arc::clone(&pool);
    *exiting.thread.lock() = Some(std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        returning.return_writer("p", conn);
    }));
    router.writers.insert("p".to_string(), exiting);

    let dropped = tokio::time::timeout(
        Duration::from_millis(100),
        router.send(logs("p", &["dropped"]), None),
    )
    .await;
    assert!(
        dropped.is_err(),
        "the request was waiting for the old writer"
    );

    router.send(logs("p", &["after"]), None).await.unwrap();
    assert_eq!(stored_logs(&pool, "p"), 1);
    router.shutdown_and_wait().await.unwrap();
}

/// A writer going idle writes its inlined rows out and returns its
/// connection without running a full checkpoint: requests that arrive while
/// it exits wait for it (#279).
#[tokio::test(flavor = "multi_thread")]
async fn an_idle_writer_flushes_inlined_rows_without_a_full_checkpoint() {
    let (_dir, pool) = local_pool();
    let router = router(&pool, Duration::from_millis(200));
    router.send(logs("p", &["one", "two"]), None).await.unwrap();

    wait_for_writer_exit(&router, "p").await;

    let conn = pool.take_writer("p").expect("writer returned");
    let (files, inlined) = crate::storage_health::catalog_counts(&conn).unwrap();
    pool.return_writer("p", conn);
    assert_eq!(inlined, 0, "inlined rows were written out");
    assert!(files > 0);
    let checkpointed = router
        .health
        .snapshot()
        .get("p")
        .and_then(|p| p.last_checkpoint_ok);
    assert_eq!(checkpointed, None, "no full checkpoint ran");
    router.shutdown_and_wait().await.unwrap();
}

/// Writers that go idle sooner than the checkpoint interval still get the
/// full checkpoint: the schedule carries over to the next writer.
#[tokio::test(flavor = "multi_thread")]
async fn the_checkpoint_schedule_survives_writers_that_go_idle() {
    let (_dir, pool) = local_pool();
    let router = MsgRouter::with_parts(
        Arc::clone(&pool),
        DiskCapacityState::disabled(),
        QueueBudget::new(64 << 20, 16 << 20),
        MaintenanceSchedule {
            idle: Duration::from_millis(200),
            ..MaintenanceSchedule::new(Duration::from_millis(1200), Some(256))
        },
    );
    for i in 0..5 {
        router
            .send(logs("p", &[&format!("burst {i}")]), None)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let checkpointed = router
        .health
        .snapshot()
        .get("p")
        .and_then(|p| p.last_checkpoint_ok);
    assert_eq!(
        checkpointed,
        Some(true),
        "a full checkpoint ran on schedule"
    );
    router.shutdown_and_wait().await.unwrap();
}

/// A writer thread that panics drops the project's writer connection with it.
/// The next request must open the project again, instead of failing with
/// "writer already owned by a writer thread" until a restart. The test stands
/// in a writer that had stopped taking requests and then panicked, which
/// `/health` does not count as dead.
#[tokio::test(flavor = "multi_thread")]
async fn a_writer_that_panicked_while_exiting_does_not_stop_the_project_ingesting() {
    let (_dir, pool) = local_pool();
    let router = router(&pool, Duration::from_millis(200));
    router.send(logs("p", &["before"]), None).await.unwrap();
    wait_for_writer_exit(&router, "p").await;

    let conn = pool.take_writer("p").unwrap();
    let interrupt = conn.interrupt_handle();
    let (tx, _rx) = std_mpsc::channel();
    let thread = std::thread::spawn(move || {
        let _conn = conn;
        panic!("a bug in the writer's exit");
    });
    router.writers.insert(
        "p".to_string(),
        Arc::new(WriterHandle {
            id: u64::MAX,
            tx,
            open: parking_lot::Mutex::new(false),
            project_budget: Arc::new(Semaphore::new(1)),
            interrupt,
            thread: parking_lot::Mutex::new(Some(thread)),
        }),
    );

    router.send(logs("p", &["after"]), None).await.unwrap();
    assert_eq!(stored_logs(&pool, "p"), 2, "both commits are stored");
    router.shutdown_and_wait().await.unwrap();
}

/// A writer stuck in one DuckDB statement, as in the stall where one catalog
/// read ran for eight minutes. The request waiting on it gets a retryable
/// error at its deadline, queries on the same project still answer, the
/// watchdog interrupts the statement at its limit, and a client that retries
/// as OTLP exporters do gets its rows stored.
#[tokio::test(flavor = "multi_thread")]
async fn a_stuck_commit_times_out_is_interrupted_and_ingest_recovers() {
    let (_dir, pool) = local_pool();
    let limits = StepLimits {
        commit: Duration::from_secs(2),
        ..StepLimits::DEFAULT
    };
    let router =
        router(&pool, Duration::from_secs(60)).with_deadlines(Duration::from_millis(500), limits);
    router.send(logs("stuck", &["before"]), None).await.unwrap();

    STALL_NEXT_COMMIT.lock().push("stuck".to_string());
    let stalled_at = Instant::now();
    let error = router
        .send(logs("stuck", &["lost"]), None)
        .await
        .expect_err("the commit never finishes");
    assert!(
        matches!(error, RouterError::CommitTimedOut { .. }),
        "{error}"
    );
    assert!(stalled_at.elapsed() < Duration::from_secs(2));

    let query_pool = Arc::clone(&pool);
    let query_started = Instant::now();
    let stored = tokio::task::spawn_blocking(move || stored_logs(&query_pool, "stuck"))
        .await
        .unwrap();
    assert_eq!(stored, 1);
    assert!(
        query_started.elapsed() < Duration::from_secs(1),
        "a query does not wait for the stuck writer: {:?}",
        query_started.elapsed()
    );

    let retried = RequestKey::of("logs", b"one export request, sent until it is acknowledged");
    let retries_end = stalled_at + Duration::from_secs(8);
    loop {
        match router.send(logs("stuck", &["after"]), Some(retried)).await {
            Ok(()) => break,
            Err(error) => {
                assert!(
                    Instant::now() < retries_end,
                    "ingest never recovered: {error}"
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
    assert_eq!(
        stored_logs(&pool, "stuck"),
        2,
        "retries that timed out but committed later are stored once"
    );
    router.shutdown_and_wait().await.unwrap();
}

/// One request in a simulated schedule: which project it goes to, and
/// whether that project's next commit stalls before it is sent.
#[derive(Debug, Clone)]
struct Simulated {
    project: usize,
    stall: bool,
}

/// Send every request at once, each retried with its own request key until
/// it is acknowledged, while some commits stall until the watchdog
/// interrupts them. Returns the logs stored per project.
fn run_schedule(schedule: &[Simulated]) -> Vec<i64> {
    const PROJECTS: usize = 3;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let (_dir, pool) = local_pool();
    let limits = StepLimits {
        commit: Duration::from_millis(800),
        ..StepLimits::DEFAULT
    };
    let commit_wait = Duration::from_millis(300);
    let router =
        Arc::new(router(&pool, Duration::from_secs(60)).with_deadlines(commit_wait, limits));
    let project = |index: usize| format!("sim{index}");
    runtime.block_on(async {
        let sends: Vec<_> = schedule
            .iter()
            .enumerate()
            .map(|(index, request)| {
                let router = Arc::clone(&router);
                let project_id = project(request.project);
                if request.stall {
                    STALL_NEXT_COMMIT.lock().push(project_id.clone());
                }
                tokio::spawn(async move {
                    let key = RequestKey::of("logs", format!("request {index}").as_bytes());
                    let give_up = Instant::now() + Duration::from_secs(20);
                    loop {
                        let attempt = Instant::now();
                        let result = router
                            .send(logs(&project_id, &[&format!("request {index}")]), Some(key))
                            .await;
                        assert!(
                            attempt.elapsed() < commit_wait + QUEUE_WAIT + Duration::from_secs(1),
                            "an attempt answers within its deadlines: {:?}",
                            attempt.elapsed()
                        );
                        match result {
                            Ok(()) => return,
                            Err(error) => {
                                assert!(
                                    Instant::now() < give_up,
                                    "request {index} never stored: {error}"
                                );
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        }
                    }
                })
            })
            .collect();
        for send in sends {
            send.await.unwrap();
        }
    });
    STALL_NEXT_COMMIT
        .lock()
        .retain(|stalled| !stalled.starts_with("sim"));
    let stored = (0..PROJECTS)
        .map(|index| {
            if schedule.iter().any(|request| request.project == index) {
                stored_logs(&pool, &project(index))
            } else {
                0
            }
        })
        .collect();
    runtime.block_on(router.shutdown_and_wait()).unwrap();
    stored
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig {
        cases: 6,
        failure_persistence: None,
        ..proptest::prelude::ProptestConfig::default()
    })]

    /// A small simulation in the spirit of TigerBeetle's VOPR: whatever
    /// schedule of requests and stalled commits proptest picks, every
    /// attempt answers within its deadlines, every request is eventually
    /// acknowledged, and each is stored exactly once.
    #[test]
    fn any_schedule_of_stalls_stores_every_request_exactly_once(
        schedule in proptest::collection::vec(
            proptest::strategy::Strategy::prop_map(
                (0usize..3, proptest::bool::weighted(0.3)),|(project, stall)| Simulated { project, stall }),
            1..10,
        )
    ) {
        let stored = run_schedule(&schedule);
        for (index, count) in stored.iter().enumerate() {
            let sent = schedule.iter().filter(|request| request.project == index).count();
            proptest::prop_assert_eq!(*count, sent as i64, "project {}", index);
        }
    }
}
