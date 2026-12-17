//! Archiving a completed opening-rack job, end to end against a real database
//! and object store (`TEST_DATABASE_URL`, `TEST_S3_ENDPOINT`): ARCHIVE_PLAN.md.
//! An archived job answers its rack lookups and "random rack" as it did and
//! keeps its download, its analyses are gone from the database and no other
//! job's are, and what must not happen to it is refused.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use tower::ServiceExt;
use uuid::Uuid;

fn borrowed(headers: &[(String, String)]) -> Vec<(&str, &str)> {
    headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

async fn claim(app: &axum::Router) -> (serde_json::Value, String) {
    let (status, body) =
        send(app, post_json("/api/worker/task", &[], claim_body("1.0.0", &[]))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let uuid = body["worker_uuid"].as_str().expect("a minted worker_uuid").to_string();
    (body, uuid)
}

fn racks_of(assignment: &serde_json::Value) -> Vec<String> {
    assignment["task_request"]["racks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap().to_string())
        .collect()
}

/// Analyses every rack of the next task, three moves each, and returns the
/// racks.
async fn analyse_a_task(app: &axum::Router) -> Vec<String> {
    let (assignment, uuid) = claim(app).await;
    let racks = racks_of(&assignment);
    let result = json!({
        "racks": racks.iter().enumerate().map(|(i, rack)| json!({
            "rack": rack,
            "num_moves": 3,
            "moves": [
                { "move": format!("8G W{i}"), "score": 30 + i as i64, "equity": 32.5 + i as f64 / 3.0 },
                { "move": "8H ZA", "score": 22, "equity": 21.0 },
                { "move": "-", "score": 0, "equity": 0.1 + 0.2 },
            ],
        })).collect::<Vec<_>>()
    });
    let (status, body) = send(
        app,
        post_json(
            "/api/worker/result",
            &[("x-worker-uuid", uuid.as_str())],
            json!({ "claim_token": assignment["claim_token"], "movegens": 1000, "result": result }),
        ),
    )
    .await;
    assert_eq!((status, &body), (StatusCode::OK, &json!({ "accepted": true })));
    racks
}

async fn opening_rack_job(db: &TestDb, admin: Uuid, racks_per_batch: i32) -> Uuid {
    let player = db.static_player(&format!("p{}", Uuid::new_v4().simple()), admin).await;
    let job = db.bare_job("opening_rack", admin).await;
    sqlx::query(
        "INSERT INTO job_opening_rack_config
             (job_id, player_config_id, racks_per_batch, rack_size, total_racks)
         VALUES ($1, $2, $3, 7, 100)",
    )
    .bind(job)
    .bind(player)
    .bind(racks_per_batch)
    .execute(&db.pool)
    .await
    .unwrap();
    job
}

/// A completed opening-rack job of two tasks' racks, some analysed twice,
/// some of whose moves were simulated (iterations, a win percentage, plies),
/// with a final export: what an archive needs. Returns the job and its racks.
async fn archivable_job(
    db: &TestDb,
    app: &axum::Router,
    admin: Uuid,
    headers: &[(String, String)],
) -> (Uuid, Vec<String>) {
    let job = opening_rack_job(db, admin, 12).await;
    let mut racks = analyse_a_task(app).await;
    let second = analyse_a_task(app).await;

    // A second analysis of three of the first task's racks, under the second
    // task's claim, as a consensus job's reissue would add.
    let (claim, task): (Uuid, Uuid) = sqlx::query_as(
        "SELECT c.id, c.task_id FROM task_claims c WHERE c.job_id = $1 ORDER BY c.claimed_at DESC LIMIT 1",
    )
    .bind(job)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    for rack in &racks[..3] {
        let record: i64 = sqlx::query_scalar(
            "INSERT INTO position_analysis_records (task_claim_id, task_id, job_id, rack, analysis, num_moves)
             VALUES ($1, $2, $3, $4, 'sim', 2) RETURNING id",
        )
        .bind(claim)
        .bind(task)
        .bind(job)
        .bind(rack)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO position_analysis_moves (record_id, rank, move, score, equity, iterations, win_percentage)
             VALUES ($1, 1, '8H ZA', 22, 24.0, 300, 55.5), ($1, 2, '8G WAX', 30, 20.0, 100, 41.0)",
        )
        .bind(record)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    // Plies for every move of the second analyses, three of them, so the
    // lookup's cut to two shows.
    sqlx::query(
        "INSERT INTO position_analysis_plies (move_id, ply, bingo_percentage, average_score)
         SELECT m.id, p, 10.0 + p, 25.5 - p FROM position_analysis_moves m
         JOIN position_analysis_records r ON r.id = m.record_id
         CROSS JOIN generate_series(0, 2) p
         WHERE r.job_id = $1 AND r.analysis = 'sim'",
    )
    .bind(job)
    .execute(&db.pool)
    .await
    .unwrap();

    sqlx::query("UPDATE jobs SET status = 'completed', allocation = 0 WHERE id = $1")
        .bind(job)
        .execute(&db.pool)
        .await
        .unwrap();
    let export = export_and_wait(app, job, headers).await;
    assert_eq!(export["state"], "ready", "{export}");
    assert_eq!(export["is_final"], true, "{export}");
    racks.extend(second);
    (job, racks)
}

async fn export_and_wait(app: &axum::Router, job: Uuid, headers: &[(String, String)]) -> serde_json::Value {
    let path = format!("/api/admin/jobs/{job}/export");
    let (status, body) = send(app, post_json(&path, &borrowed(headers), json!({}))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (status, body) = send(app, get_request(&path, headers)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        if body["state"] != "running" {
            return body;
        }
        assert!(Instant::now() < deadline, "the export never finished: {body}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Starts an archive over HTTP and polls `GET` until it is archived or failed.
async fn archive_and_wait(app: &axum::Router, job: Uuid, headers: &[(String, String)]) -> serde_json::Value {
    let path = format!("/api/admin/jobs/{job}/archive");
    let (status, body) = send(app, post_json(&path, &borrowed(headers), json!({}))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["state"], "building", "{body}");
    wait_for_archive(app, job, headers).await
}

async fn wait_for_archive(app: &axum::Router, job: Uuid, headers: &[(String, String)]) -> serde_json::Value {
    let path = format!("/api/admin/jobs/{job}/archive");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (status, body) = send(app, get_request(&path, headers)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        if matches!(body["archive"]["state"].as_str(), Some("archived" | "failed")) {
            return body;
        }
        assert!(Instant::now() < deadline, "the archive never finished: {body}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn lookups(app: &axum::Router, job: Uuid, racks: &[String]) -> Vec<serde_json::Value> {
    let mut answers = Vec::new();
    for rack in racks {
        // Lower case and reversed: the lookup spells it as the job stores it.
        let typed: String = rack.to_lowercase().chars().rev().collect();
        let typed = typed.replace('?', "%3F");
        let (status, body) = send(app, get_request(&format!("/api/jobs/{job}/results?rack={typed}"), &[])).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        answers.push(body);
    }
    answers
}

/// How many rows of each freed table belong to `job`.
async fn rows_of(db: &TestDb, job: Uuid) -> [i64; 6] {
    let (records, moves, plies, standings, requests, tasks): (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM position_analysis_records WHERE job_id = $1),
                (SELECT count(*) FROM position_analysis_moves m
                   JOIN position_analysis_records r ON r.id = m.record_id WHERE r.job_id = $1),
                (SELECT count(*) FROM position_analysis_plies p
                   JOIN position_analysis_moves m ON m.id = p.move_id
                   JOIN position_analysis_records r ON r.id = m.record_id WHERE r.job_id = $1),
                (SELECT count(*) FROM opening_rack_progress WHERE job_id = $1),
                (SELECT count(*) FROM opening_rack_requests q JOIN tasks t ON t.id = q.task_id
                  WHERE t.job_id = $1),
                (SELECT count(*) FROM tasks WHERE job_id = $1)",
    )
    .bind(job)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    [records, moves, plies, standings, requests, tasks]
}

async fn send_raw(app: &axum::Router, request: Request<Body>) -> (StatusCode, axum::http::HeaderMap) {
    let response = app.clone().oneshot(request).await.unwrap();
    (response.status(), response.headers().clone())
}

/// I-ARCHIVE-1 (ARCHIVE_PLAN.md, "What an archived job keeps and loses"): an
/// archived job answers every rack lookup with the JSON it answered before,
/// a rack it never analysed with nothing, and "random rack" with racks it
/// analysed; its download is the final export byte for byte, behind the
/// admin page's link and the results stream's redirect; the unfiltered feed
/// is `410`; and every row of its analyses, standings and requests is gone,
/// while its tasks, claims and counters stay and another job's rows are
/// untouched. The audit has its start, switch and finish.
#[tokio::test]
async fn an_archived_job_keeps_its_search_and_download_and_frees_its_rows() {
    let db = TestDb::new().await;
    let (state, bucket) = db.state_with_object_store().await;
    let app = birdtest::app(state.clone());
    let admin = db.user("admin", true).await;
    let headers = admin_headers(&state.cfg, admin);
    let (job, racks) = archivable_job(&db, &app, admin, &headers).await;
    let export_sha: String = sqlx::query_scalar("SELECT sha256 FROM job_exports WHERE job_id = $1")
        .bind(job)
        .fetch_one(&db.pool)
        .await
        .unwrap();

    // Another job, still running, whose rows must survive.
    let other = opening_rack_job(&db, admin, 5).await;
    let other_racks = analyse_a_task(&app).await;
    let other_before = rows_of(&db, other).await;
    assert!(other_before[0] > 0);

    let mut asked = racks.clone();
    asked.push("QQQQQQQ".into());
    let before = lookups(&app, job, &asked).await;
    assert!(before[0]["items"].as_array().unwrap().len() >= 4, "two analyses of the first rack: {}", before[0]);
    assert_eq!(before[0]["items"][0]["plies"].as_array().unwrap().len(), 0);
    assert_eq!(before.last().unwrap()["items"], json!([]));
    let rows_before = rows_of(&db, job).await;
    assert!(rows_before[2] > 0, "some plies: {rows_before:?}");

    let (_, detail) = send(&app, get_request(&format!("/api/admin/jobs/{job}/archive"), &headers)).await;
    assert_eq!(detail["archive"], serde_json::Value::Null, "{detail}");
    assert_eq!(detail["refusal"], serde_json::Value::Null, "archivable: {detail}");
    assert!(detail["estimated_bytes_freed"].as_i64().unwrap() > 0, "{detail}");

    let done = archive_and_wait(&app, job, &headers).await;
    let archive = &done["archive"];
    assert_eq!(archive["state"], "archived", "{done}");
    assert_eq!(archive["search_racks"], racks.len(), "{done}");
    assert_eq!(archive["results_sha256"], export_sha.as_str(), "{done}");
    assert!(archive["search_blocks"].as_i64().unwrap() >= 1, "{done}");
    assert!(archive["completed_at"].is_string(), "{done}");
    assert_eq!(done["refusal"], "the job is archived");

    // The search, as before, and the stats say so.
    assert_eq!(lookups(&app, job, &asked).await, before, "every lookup is the JSON it was");
    let (_, stats) = send(&app, get_request(&format!("/api/jobs/{job}"), &[])).await;
    assert_eq!(stats["job"]["archive"], "archived", "{stats}");
    assert_eq!(stats["opening_racks"]["racks_analyzed"], racks.len(), "the counters stay");
    let (status, samples) = send(&app, get_request(&format!("/api/jobs/{job}/rack-samples?n=50"), &[])).await;
    assert_eq!(status, StatusCode::OK, "{samples}");
    let sampled: Vec<String> =
        samples["racks"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_string()).collect();
    assert!(!sampled.is_empty(), "{samples}");
    assert!(sampled.iter().all(|r| racks.contains(r)), "{samples}");
    assert_eq!(sampled.iter().collect::<std::collections::HashSet<_>>().len(), sampled.len(), "distinct");
    let (_, one) = send(&app, get_request(&format!("/api/jobs/{job}/rack-samples?n=1"), &[])).await;
    assert_eq!(one["racks"].as_array().unwrap().len(), 1, "{one}");

    // The feed is gone; the download is the export.
    let (status, body) = send(&app, get_request(&format!("/api/jobs/{job}/results"), &[])).await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    let url = done["download_url"].as_str().expect("a download link");
    assert!(url.contains(&format!("archives/{job}/")), "{url}");
    let bytes = reqwest::get(url).await.unwrap().bytes().await.unwrap();
    assert_eq!(hex::encode(Sha256::digest(&bytes)), export_sha);
    let (status, response) =
        send_raw(&app, get_request(&format!("/api/admin/jobs/{job}/results/stream"), &headers)).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = response["location"].to_str().unwrap();
    assert!(location.contains(&format!("archives/{job}/")), "{location}");
    assert!(location.contains("results.ndjson.gz"), "{location}");

    // The rows.
    let after = rows_of(&db, job).await;
    assert_eq!(&after[..5], &[0, 0, 0, 0, 0], "every analysis, standing and request: {after:?}");
    assert_eq!(after[5], rows_before[5], "the tasks stay");
    assert_eq!(rows_of(&db, other).await, other_before, "another job's rows are untouched");
    assert_eq!(
        lookups(&app, other, &other_racks[..1]).await[0]["items"].as_array().unwrap().len(),
        3,
        "another job's lookups are its own"
    );
    let keys = bucket.keys().await;
    assert_eq!(keys.iter().filter(|k| k.starts_with(&format!("archives/{job}/"))).count(), 2, "{keys:?}");

    let actions: Vec<String> =
        sqlx::query_scalar("SELECT action FROM audit_log WHERE job_id = $1 AND action LIKE 'job.archive%' ORDER BY id")
            .bind(job)
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(actions, ["job.archive.started", "job.archive.serving", "job.archived"]);
    let census: String = sqlx::query_scalar("SELECT reason FROM audit_log WHERE job_id = $1 AND action = 'job.archived'")
        .bind(job)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(census.contains(&format!("positions={}", rows_before[0])), "{census}");
}

/// I-ARCHIVE-2 (ARCHIVE_PLAN.md, "Building, verifying, switching, freeing",
/// step 1): a job is archived only when it is an opening-rack job,
/// completed, analysed something, has nothing in flight and has a final
/// export from the last 29 days, and is not archived already. Each refusal
/// says which, before and after the request; nothing is written.
#[tokio::test]
async fn an_archive_is_refused_until_its_preconditions_hold() {
    let db = TestDb::new().await;
    let (state, _bucket) = db.state_with_object_store().await;
    let app = birdtest::app(state.clone());
    let admin = db.user("admin", true).await;
    let headers = admin_headers(&state.cfg, admin);
    let refused = |job: Uuid| {
        let (app, headers) = (app.clone(), headers.clone());
        async move {
            let path = format!("/api/admin/jobs/{job}/archive");
            let (_, detail) = send(&app, get_request(&path, &headers)).await;
            let (status, body) = send(&app, post_json(&path, &borrowed(&headers), json!({}))).await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(detail["refusal"], body["message"], "the page's reason is the refusal's");
            body["message"].as_str().unwrap().to_string()
        }
    };

    let games = db.games_job(2).await;
    assert!(refused(games).await.contains("only an opening-rack job"));
    sqlx::query("UPDATE jobs SET status = 'inactive', allocation = 0 WHERE id = $1").bind(games).execute(&db.pool).await.unwrap();

    let job = opening_rack_job(&db, admin, 6).await;
    let (assignment, _) = claim(&app).await;
    assert!(refused(job).await.contains("only a completed job"), "an active job");
    sqlx::query("UPDATE jobs SET status = 'completed', allocation = 0, racks_analyzed = 6 WHERE id = $1")
        .bind(job)
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(refused(job).await.contains("claims still in flight"), "{assignment}");
    sqlx::query("UPDATE task_claims SET state = 'abandoned' WHERE job_id = $1").bind(job).execute(&db.pool).await.unwrap();
    assert!(refused(job).await.contains("no final export"));

    // An export older than the store keeps it.
    sqlx::query(
        "INSERT INTO job_exports (job_id, state, artifact_key, bytes, sha256, row_count, is_final,
                                  requested_at, completed_at)
         VALUES ($1, 'ready', 'exports/x.ndjson.gz', 1, 'x', 0, true, now() - interval '40 days',
                 now() - interval '30 days')",
    )
    .bind(job)
    .execute(&db.pool)
    .await
    .unwrap();
    assert!(refused(job).await.contains("no final export"), "an expired export is none");

    sqlx::query("UPDATE jobs SET racks_analyzed = 0 WHERE id = $1").bind(job).execute(&db.pool).await.unwrap();
    assert!(refused(job).await.contains("analysed no rack"));

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM job_archives").fetch_one(&db.pool).await.unwrap();
    assert_eq!(count, 0, "a refusal writes nothing");
}

/// I-ARCHIVE-3 (ARCHIVE_PLAN.md, "Guards elsewhere"): an archived job is
/// frozen -- a consensus change, an export and an allocation are refused,
/// and a second archive -- while a purge empties it and removes the
/// archive's rows and objects, and a delete of another archived job does the
/// same.
#[tokio::test]
async fn an_archived_job_is_frozen_until_purged_or_deleted() {
    let db = TestDb::new().await;
    let (state, bucket) = db.state_with_object_store().await;
    let app = birdtest::app(state.clone());
    let admin = db.user("admin", true).await;
    let headers = admin_headers(&state.cfg, admin);
    let (job, _) = archivable_job(&db, &app, admin, &headers).await;
    assert_eq!(archive_and_wait(&app, job, &headers).await["archive"]["state"], "archived");

    // A player the edit itself accepts, so what refuses it is the archive.
    sqlx::query(
        "UPDATE player_configs SET recorder_type = 'all'
         WHERE id = (SELECT player_config_id FROM job_opening_rack_config WHERE job_id = $1)",
    )
    .bind(job)
    .execute(&db.pool)
    .await
    .unwrap();
    let (status, body) = send(
        &app,
        patch_json(&format!("/api/admin/jobs/{job}/consensus"), &borrowed(&headers), json!({ "reissue_top_moves": 5 })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["message"].as_str().unwrap().contains("archived"), "{body}");
    let (status, body) =
        send(&app, post_json(&format!("/api/admin/jobs/{job}/export"), &borrowed(&headers), json!({}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["message"].as_str().unwrap().contains("archived"), "{body}");
    let (status, body) =
        send(&app, post_json(&format!("/api/admin/jobs/{job}/archive"), &borrowed(&headers), json!({}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = send(&app, allocate(job, 10, &borrowed(&headers))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // The newest export still offers the archive's copy.
    let (_, export) = send(&app, get_request(&format!("/api/admin/jobs/{job}/export"), &headers)).await;
    assert!(export["download_url"].is_string(), "{export}");

    let (status, body) =
        send(&app, post_json(&format!("/api/admin/jobs/{job}/purge"), &borrowed(&headers), json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let archives: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM job_archives WHERE job_id = $1)
              + (SELECT count(*) FROM job_archive_blocks WHERE job_id = $1)",
    )
    .bind(job)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(archives, 0);
    let census: String =
        sqlx::query_scalar("SELECT reason FROM audit_log WHERE job_id = $1 AND action = 'job.purged.census'")
            .bind(job)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(census.contains(" archive=archived "), "{census}");
    wait_for_no_keys(&bucket, &format!("archives/{job}/")).await;

    // A delete, of another job archived the same way.
    let (other, _) = archivable_job(&db, &app, admin, &headers).await;
    assert_eq!(archive_and_wait(&app, other, &headers).await["archive"]["state"], "archived");
    let request = Request::builder()
        .method("DELETE")
        .uri(format!("/api/admin/jobs/{other}"))
        .header("cookie", &headers[0].1)
        .header("x-csrf-token", &headers[1].1)
        .body(Body::empty())
        .unwrap();
    let (status, _) = send_raw(&app, request).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    wait_for_no_keys(&bucket, &format!("archives/{other}/")).await;
}

async fn wait_for_no_keys(bucket: &TestBucket, prefix: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let keys = bucket.keys().await;
        if !keys.iter().any(|k| k.starts_with(prefix)) {
            return;
        }
        assert!(Instant::now() < deadline, "objects under {prefix} were left: {keys:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// I-ARCHIVE-4 (step 4): an archive whose check fails -- here the job's
/// counter disagrees with its records -- is `failed`, removes what it wrote
/// and leaves the job as it was: its rows, its feed, its lookups. Started
/// again once the cause is fixed, it archives.
#[tokio::test]
async fn a_failed_verify_leaves_the_job_untouched_and_retryable() {
    let db = TestDb::new().await;
    let (state, bucket) = db.state_with_object_store().await;
    let app = birdtest::app(state.clone());
    let admin = db.user("admin", true).await;
    let headers = admin_headers(&state.cfg, admin);
    let (job, racks) = archivable_job(&db, &app, admin, &headers).await;
    let rows_before = rows_of(&db, job).await;
    let before = lookups(&app, job, &racks).await;
    sqlx::query("UPDATE jobs SET racks_analyzed = racks_analyzed + 1 WHERE id = $1")
        .bind(job)
        .execute(&db.pool)
        .await
        .unwrap();

    let failed = archive_and_wait(&app, job, &headers).await;
    assert_eq!(failed["archive"]["state"], "failed", "{failed}");
    assert!(failed["archive"]["error"].as_str().unwrap().contains("counter says"), "{failed}");
    assert_eq!(failed["refusal"], serde_json::Value::Null, "a failed archive may be started again");
    assert_eq!(rows_of(&db, job).await, rows_before, "nothing freed");
    assert_eq!(lookups(&app, job, &racks).await, before);
    let (status, _) = send(&app, get_request(&format!("/api/jobs/{job}/results"), &[])).await;
    assert_eq!(status, StatusCode::OK, "the feed answers");
    let blocks: i64 = sqlx::query_scalar("SELECT count(*) FROM job_archive_blocks WHERE job_id = $1")
        .bind(job)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(blocks, 0);
    wait_for_no_keys(&bucket, &format!("archives/{job}/")).await;
    let (_, stats) = send(&app, get_request(&format!("/api/jobs/{job}"), &[])).await;
    assert_eq!(stats["job"]["archive"], serde_json::Value::Null, "a failed archive is none: {stats}");

    sqlx::query("UPDATE jobs SET racks_analyzed = racks_analyzed - 1 WHERE id = $1")
        .bind(job)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(archive_and_wait(&app, job, &headers).await["archive"]["state"], "archived");
    assert_eq!(lookups(&app, job, &racks).await, before);
}

/// I-ARCHIVE-5 (step 6): a free stopped part way -- a restart, an error --
/// is resumed from its cursor by the sweep and finishes, and an archive left
/// `building` by a restart is failed at startup with its objects removed.
#[tokio::test]
async fn a_stopped_free_resumes_and_an_orphaned_build_fails() {
    let db = TestDb::new().await;
    let (state, bucket) = db.state_with_object_store().await;
    let app = birdtest::app(state.clone());
    let admin = db.user("admin", true).await;
    let headers = admin_headers(&state.cfg, admin);
    let (job, _) = archivable_job(&db, &app, admin, &headers).await;

    // As a free that stopped after its first batch would leave it: freeing,
    // its cursor part way through the racks in the database's order.
    let racks: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT rack FROM position_analysis_records WHERE job_id = $1 ORDER BY rack",
    )
    .bind(job)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    let cursor = racks[5].clone();
    sqlx::query(
        "INSERT INTO job_archives (job_id, state, attempt, results_key, search_key, search_blocks, freed_through)
         VALUES ($1, 'freeing', $2, 'archives/x/results.ndjson.gz', 'archives/x/search.ndjson.gz', 0, $3)",
    )
    .bind(job)
    .bind(Uuid::new_v4())
    .bind(&cursor)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(birdtest::archive::resume(&state).await.unwrap(), 1);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let archived: String = sqlx::query_scalar("SELECT state FROM job_archives WHERE job_id = $1")
            .bind(job)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        if archived == "archived" {
            break;
        }
        assert!(Instant::now() < deadline, "the free never finished");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(&rows_of(&db, job).await[..5], &[0, 0, 0, 0, 0]);
    let freed: String = sqlx::query_scalar("SELECT freed_through FROM job_archives WHERE job_id = $1")
        .bind(job)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(&freed, racks.last().unwrap(), "the cursor reached the last rack");

    // An orphaned build.
    let (orphan, _) = archivable_job(&db, &app, admin, &headers).await;
    let attempt = Uuid::new_v4();
    let key = birdtest::archive::search_key(orphan, attempt);
    state.artifacts.put(&key, b"half a file".to_vec()).await.unwrap();
    sqlx::query("INSERT INTO job_archives (job_id, state, attempt) VALUES ($1, 'building', $2)")
        .bind(orphan)
        .bind(attempt)
        .execute(&db.pool)
        .await
        .unwrap();
    let rows = rows_of(&db, orphan).await;
    assert_eq!(birdtest::archive::fail_orphaned(&state).await.unwrap(), 1);
    let (archived, error): (String, String) =
        sqlx::query_as("SELECT state, error FROM job_archives WHERE job_id = $1")
            .bind(orphan)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(archived, "failed");
    assert!(error.contains("restarted"), "{error}");
    assert_eq!(rows_of(&db, orphan).await, rows);
    wait_for_no_keys(&bucket, &format!("archives/{orphan}/")).await;
}

/// I-ARCHIVE-6: a purge or delete is refused while an archive of the job is
/// being built or freed, rather than deleting rows under it.
#[tokio::test]
async fn a_purge_waits_for_an_archive_in_progress() {
    let db = TestDb::new().await;
    let state = db.state().await;
    let app = birdtest::app(state.clone());
    let admin = db.user("admin", true).await;
    let headers = admin_headers(&state.cfg, admin);
    let job = opening_rack_job(&db, admin, 4).await;
    sqlx::query("UPDATE jobs SET status = 'completed', allocation = 0 WHERE id = $1").bind(job).execute(&db.pool).await.unwrap();
    for archive_state in ["building", "freeing"] {
        sqlx::query("DELETE FROM job_archives WHERE job_id = $1").bind(job).execute(&db.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO job_archives (job_id, state, attempt, results_key, search_key, search_blocks)
             VALUES ($1, $2, $3, 'a', 'b', 0)",
        )
        .bind(job)
        .bind(archive_state)
        .bind(Uuid::new_v4())
        .execute(&db.pool)
        .await
        .unwrap();
        let (status, body) =
            send(&app, post_json(&format!("/api/admin/jobs/{job}/purge"), &borrowed(&headers), json!({}))).await;
        assert_eq!(status, StatusCode::CONFLICT, "{archive_state}: {body}");
        assert!(body["message"].as_str().unwrap().contains("being archived"), "{body}");
    }
    let purges: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE job_id = $1 AND action LIKE 'job.purged%'")
        .bind(job)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(purges, 0, "the refused purge's census rolled back with it");
}

/// A config whose archives rebuild the tables for any job holding most of
/// the analyses, however few: a test's jobs are far below production's
/// floor.
fn rebuilding(db: &TestDb) -> birdtest::config::Config {
    let mut cfg = db.config();
    cfg.archive_rebuild_min_records = 0;
    cfg
}

/// Plies for every move of `job`'s analyses and an inference for every
/// record, so a rebuild has all four tables of it to keep.
async fn with_plies_and_inference(db: &TestDb, job: Uuid) {
    sqlx::query(
        "INSERT INTO position_analysis_plies (move_id, ply, bingo_percentage, average_score)
         SELECT m.id, p, 5.0 + p, 20.25 + p FROM position_analysis_moves m
         JOIN position_analysis_records r ON r.id = m.record_id
         CROSS JOIN generate_series(0, 1) p
         WHERE r.job_id = $1
         ON CONFLICT DO NOTHING",
    )
    .bind(job)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO position_analysis_inference (record_id, num_leaves, total_draws, average_equity, leaves)
           SELECT r.id, 3, 40, 12.5, '[{"leave": "AE", "draws": 20, "equity": 3.5}]'::jsonb
           FROM position_analysis_records r WHERE r.job_id = $1"#,
    )
    .bind(job)
    .execute(&db.pool)
    .await
    .unwrap();
}

/// Every analysis row of `job` -- records, moves, plies, inference -- in
/// key order, as JSON: what a rebuild must put back exactly.
async fn analyses_of(db: &TestDb, job: Uuid) -> serde_json::Value {
    sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'records', (SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY r.id), '[]')
                           FROM position_analysis_records r WHERE r.job_id = $1),
             'moves', (SELECT coalesce(jsonb_agg(to_jsonb(m) ORDER BY m.id), '[]')
                         FROM position_analysis_moves m
                         JOIN position_analysis_records r ON r.id = m.record_id WHERE r.job_id = $1),
             'plies', (SELECT coalesce(jsonb_agg(to_jsonb(p) ORDER BY p.move_id, p.ply), '[]')
                         FROM position_analysis_plies p
                         JOIN position_analysis_moves m ON m.id = p.move_id
                         JOIN position_analysis_records r ON r.id = m.record_id WHERE r.job_id = $1),
             'inference', (SELECT coalesce(jsonb_agg(to_jsonb(i) ORDER BY i.record_id), '[]')
                             FROM position_analysis_inference i
                             JOIN position_analysis_records r ON r.id = i.record_id WHERE r.job_id = $1))",
    )
    .bind(job)
    .fetch_one(&db.pool)
    .await
    .unwrap()
}

/// Polls the admin endpoint until the archive is `freeing` and says why it
/// waits, and returns what it says.
async fn wait_for_waiting(app: &axum::Router, job: Uuid, headers: &[(String, String)]) -> String {
    let path = format!("/api/admin/jobs/{job}/archive");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (status, body) = send(app, get_request(&path, headers)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let archive = &body["archive"];
        if archive["state"] == "freeing" {
            if let Some(why) = archive["error"].as_str() {
                return why.to_string();
            }
        }
        assert_ne!(archive["state"], "archived", "it should have waited: {body}");
        assert_ne!(archive["state"], "failed", "{body}");
        assert!(Instant::now() < deadline, "the archive never waited: {body}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// The sweep's pass, until it picks the archive up: the free that left it
/// waiting may still be returning.
async fn resume_until_started(state: &birdtest::state::AppState) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while birdtest::archive::resume(state).await.unwrap() == 0 {
        assert!(Instant::now() < deadline, "the sweep never picked the archive up");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// The rebuild's copies, in any session: none should outlive it.
async fn keep_tables(db: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM pg_class WHERE relname LIKE 'archive\\_keep\\_%'")
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

/// I-ARCHIVE-7 (ARCHIVE_PLAN.md, "As built"): a job holding most of the
/// analyses is freed by rebuilding the four analysis tables rather than rack
/// by rack. Every other job's records, moves, plies and inference come back
/// exactly, with their ids, and the ids go on from where they were; the
/// archived job's rows, standings and requests are gone; both jobs' lookups
/// answer as before.
#[tokio::test]
async fn a_job_holding_most_rows_is_freed_by_rebuilding_the_tables() {
    let db = TestDb::new().await;
    let (state, _bucket) = db.state_with_object_store_from(rebuilding(&db)).await;
    let app = birdtest::app(state.clone());
    let admin = db.user("admin", true).await;
    let headers = admin_headers(&state.cfg, admin);
    let (job, racks) = archivable_job(&db, &app, admin, &headers).await;

    // Another, smaller job, paused: a rebuild runs only while none is active.
    let other = opening_rack_job(&db, admin, 5).await;
    let other_racks = analyse_a_task(&app).await;
    with_plies_and_inference(&db, other).await;
    sqlx::query("UPDATE jobs SET status = 'inactive', allocation = 0 WHERE id = $1")
        .bind(other)
        .execute(&db.pool)
        .await
        .unwrap();
    let other_before = analyses_of(&db, other).await;
    for table in ["records", "moves", "plies", "inference"] {
        assert!(!other_before[table].as_array().unwrap().is_empty(), "{table}: {other_before}");
    }
    let other_lookups = lookups(&app, other, &other_racks).await;
    let before = lookups(&app, job, &racks).await;
    let last_id: i64 = sqlx::query_scalar("SELECT max(id) FROM position_analysis_records")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    // With statistics, so the job's share is read from them.
    sqlx::query("ANALYZE position_analysis_records").execute(&db.pool).await.unwrap();

    let done = archive_and_wait(&app, job, &headers).await;
    let archive = &done["archive"];
    assert_eq!(archive["state"], "archived", "{done}");
    assert_eq!(archive["freed_through"], serde_json::Value::Null, "rebuilt, not freed by rack: {done}");
    assert_eq!(archive["error"], serde_json::Value::Null, "{done}");

    assert_eq!(&rows_of(&db, job).await[..5], &[0, 0, 0, 0, 0]);
    assert_eq!(analyses_of(&db, other).await, other_before, "every other row, as it was");
    assert_eq!(lookups(&app, other, &other_racks).await, other_lookups);
    assert_eq!(lookups(&app, job, &racks).await, before, "the archive answers");
    let next: i64 = sqlx::query_scalar("SELECT nextval('position_analysis_records_id_seq')")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(next > last_id, "the ids go on: {next} after {last_id}");
    assert_eq!(keep_tables(&db).await, 0, "the copies went with the transaction");
}

/// I-ARCHIVE-8: a rebuild waits while any job is active. The archive serves
/// from the moment it is verified, frees nothing, and says why on the admin
/// page; once no job is active the sweep's next pass rebuilds.
#[tokio::test]
async fn a_rebuild_waits_while_a_job_is_active() {
    let db = TestDb::new().await;
    let (state, _bucket) = db.state_with_object_store_from(rebuilding(&db)).await;
    let app = birdtest::app(state.clone());
    let admin = db.user("admin", true).await;
    let headers = admin_headers(&state.cfg, admin);
    let (job, racks) = archivable_job(&db, &app, admin, &headers).await;
    let other = opening_rack_job(&db, admin, 5).await;
    analyse_a_task(&app).await;
    let other_before = analyses_of(&db, other).await;
    let before = lookups(&app, job, &racks).await;
    let rows_before = rows_of(&db, job).await;

    let path = format!("/api/admin/jobs/{job}/archive");
    let (status, body) = send(&app, post_json(&path, &borrowed(&headers), json!({}))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let why = wait_for_waiting(&app, job, &headers).await;
    assert!(why.contains(&format!("job {other} is active")), "{why}");
    assert_eq!(rows_of(&db, job).await, rows_before, "nothing freed while it waits");
    assert_eq!(lookups(&app, job, &racks).await, before, "the archive serves meanwhile");

    sqlx::query("UPDATE jobs SET status = 'inactive', allocation = 0 WHERE id = $1")
        .bind(other)
        .execute(&db.pool)
        .await
        .unwrap();
    resume_until_started(&state).await;
    let done = wait_for_archive(&app, job, &headers).await;
    assert_eq!(done["archive"]["state"], "archived", "{done}");
    assert_eq!(done["archive"]["error"], serde_json::Value::Null, "{done}");
    assert_eq!(done["archive"]["freed_through"], serde_json::Value::Null, "{done}");
    assert_eq!(&rows_of(&db, job).await[..5], &[0, 0, 0, 0, 0]);
    assert_eq!(analyses_of(&db, other).await, other_before);
}

/// I-ARCHIVE-9: a rebuild stopped part way changes nothing. One that cannot
/// take the tables for its swap -- a long reader holds them, as the nightly
/// dump does -- gives up after its lock wait with every row where it was and
/// no copy left behind, says why, and the sweep's next pass finishes it.
#[tokio::test]
async fn a_rebuild_that_cannot_take_its_locks_changes_nothing_and_is_tried_again() {
    let db = TestDb::new().await;
    let mut cfg = rebuilding(&db);
    cfg.archive_rebuild_lock_wait = Duration::from_millis(300);
    let (state, _bucket) = db.state_with_object_store_from(cfg).await;
    let app = birdtest::app(state.clone());
    let admin = db.user("admin", true).await;
    let headers = admin_headers(&state.cfg, admin);
    let (job, _) = archivable_job(&db, &app, admin, &headers).await;
    let other = opening_rack_job(&db, admin, 5).await;
    analyse_a_task(&app).await;
    with_plies_and_inference(&db, other).await;
    sqlx::query("UPDATE jobs SET status = 'inactive', allocation = 0 WHERE id = $1")
        .bind(other)
        .execute(&db.pool)
        .await
        .unwrap();
    let other_before = analyses_of(&db, other).await;
    let rows_before = rows_of(&db, job).await;

    // A reader in a long transaction: the copy runs beside it, the swap
    // cannot.
    let mut reader = db.pool.begin().await.unwrap();
    let _: i64 = sqlx::query_scalar("SELECT count(*) FROM position_analysis_plies")
        .fetch_one(&mut *reader)
        .await
        .unwrap();
    let path = format!("/api/admin/jobs/{job}/archive");
    let (status, body) = send(&app, post_json(&path, &borrowed(&headers), json!({}))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let why = wait_for_waiting(&app, job, &headers).await;
    assert!(why.contains("long query"), "{why}");
    assert_eq!(rows_of(&db, job).await, rows_before, "the truncate rolled back");
    assert_eq!(analyses_of(&db, other).await, other_before);
    assert_eq!(keep_tables(&db).await, 0, "no copy left behind");
    reader.rollback().await.unwrap();

    resume_until_started(&state).await;
    let done = wait_for_archive(&app, job, &headers).await;
    assert_eq!(done["archive"]["state"], "archived", "{done}");
    assert_eq!(&rows_of(&db, job).await[..5], &[0, 0, 0, 0, 0]);
    assert_eq!(analyses_of(&db, other).await, other_before);
}

/// I-ARCHIVE-10: a job holding less than half of the analyses is freed rack
/// by rack, as before, whatever the floor: the cursor reaches its last rack.
#[tokio::test]
async fn a_job_holding_less_than_half_is_freed_rack_by_rack() {
    let db = TestDb::new().await;
    let (state, _bucket) = db.state_with_object_store_from(rebuilding(&db)).await;
    let app = birdtest::app(state.clone());
    let admin = db.user("admin", true).await;
    let headers = admin_headers(&state.cfg, admin);
    let (job, _) = archivable_job(&db, &app, admin, &headers).await;
    let other = opening_rack_job(&db, admin, 40).await;
    analyse_a_task(&app).await;
    let other_before = rows_of(&db, other).await;
    assert!(other_before[0] > rows_of(&db, job).await[0], "the other job is the bigger");
    let last: String = sqlx::query_scalar(
        "SELECT rack FROM position_analysis_records WHERE job_id = $1 ORDER BY rack DESC LIMIT 1",
    )
    .bind(job)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let done = archive_and_wait(&app, job, &headers).await;
    assert_eq!(done["archive"]["state"], "archived", "{done}");
    assert_eq!(done["archive"]["freed_through"], last.as_str(), "freed by rack: {done}");
    assert_eq!(&rows_of(&db, job).await[..5], &[0, 0, 0, 0, 0]);
    assert_eq!(rows_of(&db, other).await, other_before);
}
