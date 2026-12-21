//! Tier 3: the admin routes through the real router, against a real database.
//! Each test names the TESTING.md `A-ADMIN` guarantee it proves; the
//! destructive-path regressions live in `admin_api.rs`, imports and account
//! deletion elsewhere.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use serde_json::{json, Value};
use uuid::Uuid;

// --- helpers ----------------------------------------------------------------

/// An admin session against a fresh app.
struct Admin {
    app: axum::Router,
    id: Uuid,
    headers: Vec<(String, String)>,
}

impl Admin {
    async fn new(db: &TestDb) -> Self {
        let state = db.state().await;
        let id = db.user("root", true).await;
        let headers = admin_headers(&state.cfg, id);
        Admin { app: birdtest::app(state), id, headers }
    }

    fn refs(&self) -> Vec<(&str, &str)> {
        self.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
    }

    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        send(&self.app, post_json(path, &self.refs(), body)).await
    }

    async fn put(&self, path: &str, body: Value) -> (StatusCode, Value) {
        send(&self.app, put_json(path, &self.refs(), body)).await
    }

    async fn patch(&self, path: &str, body: Value) -> (StatusCode, Value) {
        send(&self.app, patch_json(path, &self.refs(), body)).await
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        send(&self.app, get_request(path, &self.headers)).await
    }

    async fn delete(&self, path: &str) -> (StatusCode, Value) {
        let mut builder = Request::delete(path);
        for (name, value) in &self.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        send(&self.app, builder.body(Body::empty()).unwrap()).await
    }
}

fn message(body: &Value) -> &str {
    body["message"].as_str().unwrap_or_else(|| panic!("no message in {body}"))
}

async fn count(db: &TestDb, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(&db.pool).await.unwrap()
}

/// The files a job over English on NWL23 pins.
#[derive(Clone, Copy)]
struct Files {
    letterdist: Uuid,
    layout: Uuid,
    kwg: Uuid,
    klv: Uuid,
}

async fn files(db: &TestDb) -> Files {
    Files {
        letterdist: db.input_data("letterdist", "english").await,
        layout: db.input_data("layout", "standard15").await,
        kwg: db.input_data("kwg", "NWL23").await,
        klv: db.input_data("klv", "NWL23").await,
    }
}

fn static_config(name: &str, files: &Files) -> Value {
    json!({
        "name": name, "recorder_type": "all", "sort_strategy": "equity",
        "kwg_id": files.kwg, "klv_id": files.klv, "num_plays_recorded": 3,
        // The test lexicons are not real KWGs, so no reference wordmap or rack
        // info table exists for a worker to be asked to reproduce.
        "use_wordmap": false, "use_rit": false,
    })
}

fn simming_config(name: &str, files: &Files, winpct: Option<Uuid>) -> Value {
    json!({
        "name": name, "recorder_type": "best", "kwg_id": files.kwg, "klv_id": files.klv,
        "winpct_id": winpct, "num_plies": 2, "num_plays": 10, "max_iterations": 100,
        "time_limit_secs": 0, "num_plays_recorded": 1,
    })
}

async fn created_config(admin: &Admin, body: Value) -> Value {
    let (status, created) = admin.post("/api/admin/player-configs", body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    created
}

/// A games job between `p1` and `p2`: a self-play job when they are one
/// config, which is named once.
fn games_job_body(files: &Files, p1: &Value, p2: &Value) -> Value {
    let players = if p1 == p2 { json!([p1]) } else { json!([p1, p2]) };
    json!({
        "job_type": "games", "variant": "classic",
        "letterdist_id": files.letterdist, "layout_id": files.layout,
        "player_config_ids": players,
        "games_per_batch": 2, "max_games": 1000,
    })
}

/// A games job created through the API, between two copies of one static
/// config, returning its id.
async fn api_games_job(admin: &Admin, files: &Files) -> String {
    let player = created_config(admin, static_config(&format!("p{}", Uuid::new_v4().simple()), files)).await;
    let (status, body) = admin.post("/api/admin/jobs", games_job_body(files, &player["id"], &player["id"])).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["jobs"][0]["id"].as_str().unwrap().to_string()
}

async fn claim(app: &axum::Router, headers: &[(&str, &str)], version: &str, unsupported: &[Uuid]) -> (StatusCode, Value) {
    send(app, post_json("/api/worker/task", headers, claim_body(version, unsupported))).await
}

async fn decline(app: &axum::Router, uuid: &str, assignment: &Value, missing: Value) {
    let (status, body) = send(
        app,
        post_json(
            "/api/worker/decline",
            &[("x-worker-uuid", uuid)],
            json!({ "claim_token": assignment["claim_token"], "reason": "missing_data", "missing": missing }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

// --- A-ADMIN-1 ---------------------------------------------------------------

/// A-ADMIN-1: a player config comes back from `get` and `list` exactly as
/// created, and deleting it works only while nothing references it -- a config
/// a job plays is refused with `409`, and stays readable.
#[tokio::test]
async fn a_player_config_round_trips_and_one_in_use_cannot_be_deleted() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = files(&db).await;

    let alpha = created_config(&admin, static_config("alpha", &files)).await;
    let beta = created_config(&admin, simming_config("beta", &files, Some(db.input_data("winpct", "winpct").await))).await;
    assert_eq!(alpha["name"], "alpha");
    assert!(beta["winpct_id"].is_string(), "{beta}");

    for config in [&alpha, &beta] {
        let (status, got) = admin.get(&format!("/api/admin/player-configs/{}", config["id"].as_str().unwrap())).await;
        assert_eq!(status, StatusCode::OK, "{got}");
        assert_eq!(&got, config, "get returns what create returned");
    }
    let (status, list) = admin.get("/api/admin/player-configs").await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let listed = list.as_array().expect("a list");
    assert_eq!(listed.len(), 2, "{list}");
    assert!(listed.contains(&alpha) && listed.contains(&beta), "{list}");

    // alpha is played by a job; beta by nothing.
    let (status, job) = admin.post("/api/admin/jobs", games_job_body(&files, &alpha["id"], &alpha["id"])).await;
    assert_eq!(status, StatusCode::CREATED, "{job}");

    let alpha_path = format!("/api/admin/player-configs/{}", alpha["id"].as_str().unwrap());
    let (status, body) = admin.delete(&alpha_path).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(message(&body).contains("references this player"), "{body}");
    let (status, _) = admin.get(&alpha_path).await;
    assert_eq!(status, StatusCode::OK, "a refused delete deleted it anyway");

    let beta_path = format!("/api/admin/player-configs/{}", beta["id"].as_str().unwrap());
    let (status, body) = admin.delete(&beta_path).await;
    assert_eq!((status, &body), (StatusCode::NO_CONTENT, &Value::Null));
    let (status, body) = admin.get(&beta_path).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(message(&body), "no such player");
    let (status, body) = admin.delete(&beta_path).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (_, list) = admin.get("/api/admin/player-configs").await;
    assert_eq!(list, json!([alpha]));

    // None of it is anyone else's business.
    let (status, _) = send(&admin.app, get_request("/api/admin/player-configs", &[])).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// --- A-ADMIN-2, 3, 4: jobs ----------------------------------------------------

/// A-ADMIN-2: creating a job of each type answers `{jobs: [job]}`, and the job is
/// inactive at 0% and has nothing issued: no task row exists and no worker is
/// offered it until an admin gives it an allocation. (Leave generation,
/// whose creation runs MAGPIE, is pinned in `magpie_routes.rs`.)
#[tokio::test]
async fn creating_each_job_type_answers_it_inactive_and_unallocated() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = files(&db).await;
    let player = created_config(&admin, static_config("solver", &files)).await;

    let bodies = [
        ("games", "job_game_config", games_job_body(&files, &player["id"], &player["id"])),
        (
            "game_pairs",
            "job_game_pair_config",
            json!({
                "job_type": "game_pairs", "variant": "classic",
                "letterdist_id": files.letterdist, "layout_id": files.layout,
                "player_config_ids": [player["id"]],
                "max_pairs": 100,
            }),
        ),
        (
            "opening_rack",
            "job_opening_rack_config",
            json!({
                "job_type": "opening_rack", "variant": "classic",
                "letterdist_id": files.letterdist, "layout_id": files.layout,
                "player_config_id": player["id"], "racks_per_batch": 10,
            }),
        ),
    ];
    for (job_type, config_table, body) in bodies {
        let (status, created) = admin.post("/api/admin/jobs", body).await;
        assert_eq!(status, StatusCode::CREATED, "{job_type}: {created}");
        let keys: Vec<&String> = created.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["jobs"], "{job_type}: {created}");
        assert_eq!(created["jobs"].as_array().unwrap().len(), 1, "one job: {created}");
        let job = &created["jobs"][0];
        assert_eq!(job["job_type"], job_type, "{created}");
        assert_eq!(job["status"], "inactive", "{created}");
        assert_eq!(job["allocation"], json!(0), "{created}");
        assert_eq!(job["claims_issued"], json!(0), "{created}");
        assert_eq!(job["created_by"], json!(admin.id), "{created}");
        assert_eq!(
            (&job["min_magpie_major"], &job["min_magpie_minor"], &job["min_magpie_patch"]),
            (&json!(0), &json!(1), &json!(2)),
            "the server's floor is the default: {created}"
        );

        let id: Uuid = job["id"].as_str().unwrap().parse().unwrap();
        let (tasks, configs, audited): (i64, i64, i64) = sqlx::query_as(&format!(
            "SELECT (SELECT COUNT(*) FROM tasks WHERE job_id = $1),
                    (SELECT COUNT(*) FROM {config_table} WHERE job_id = $1),
                    (SELECT COUNT(*) FROM audit_log WHERE action = 'job.created' AND job_id = $1)"
        ))
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!((tasks, configs, audited), (0, 1, 1), "{job_type}");
    }

    let (status, body) = claim(&admin.app, &[], "1.0.0", &[]).await;
    assert_eq!((status, body), (StatusCode::NO_CONTENT, Value::Null), "an inactive job is offered to nobody");
}

/// A-ADMIN-2b: a job keeps the title it was created with, trimmed, and is
/// named for it and its players -- "{title}: A vs B" -- by its creation, the
/// jobs list and the job's own page; one created without a title has an empty
/// one and is named for its players alone. A title past 100 characters or of
/// more than one line is refused, on the field.
#[tokio::test]
async fn a_job_keeps_the_title_it_was_created_with() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = files(&db).await;
    let player = created_config(&admin, static_config("namer", &files)).await;
    let body = |title: Value| {
        let mut body = games_job_body(&files, &player["id"], &player["id"]);
        body["title"] = title;
        body
    };

    let (status, created) = admin.post("/api/admin/jobs", body(json!("  seat bias  "))).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["jobs"][0]["title"], "seat bias");
    assert_eq!(created["jobs"][0]["name"], "seat bias: namer vs namer");
    let id = created["jobs"][0]["id"].as_str().unwrap();
    let (_, list) = admin.get("/api/jobs").await;
    assert_eq!(list["items"][0]["title"], "seat bias", "{list}");
    assert_eq!(list["items"][0]["name"], "seat bias: namer vs namer", "{list}");
    let (_, detail) = admin.get(&format!("/api/jobs/{id}")).await;
    assert_eq!(detail["job"]["title"], "seat bias", "{detail}");
    assert_eq!(detail["job"]["name"], "seat bias: namer vs namer", "{detail}");
    let (_, config) = admin.get(&format!("/api/jobs/{id}/config")).await;
    assert_eq!(config["job"]["name"], "seat bias: namer vs namer", "{config}");

    let (status, untitled) = admin.post("/api/admin/jobs", games_job_body(&files, &player["id"], &player["id"])).await;
    assert_eq!(status, StatusCode::CREATED, "{untitled}");
    assert_eq!(untitled["jobs"][0]["title"], "");
    assert_eq!(untitled["jobs"][0]["name"], "namer vs namer");

    for title in [json!("x".repeat(101)), json!("two\nlines")] {
        let (status, refused) = admin.post("/api/admin/jobs", body(title)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(refused["fields"][0]["field"], "title", "{refused}");
    }
}

/// A-ADMIN-2c: a player config's and a rating pool's names take a job name's
/// rule -- at most 100 characters, one line, no control characters -- each
/// refused on the field, and a pool's is stored trimmed as the other two are.
/// Both took any text, and a pool its name as typed, so "X" and "X " were two
/// pools (thirty-third audit, pass 1).
#[tokio::test]
async fn a_player_config_and_a_pool_take_a_job_names_rule() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = files(&db).await;
    let anchor = created_config(&admin, static_config("anchor", &files)).await;
    let pool = |name: Value| {
        json!({
            "name": name, "variant": "classic", "letterdist_id": files.letterdist,
            "layout_id": files.layout, "anchor_player_config_id": anchor["id"],
        })
    };
    for name in ["x".repeat(101), "two\nlines".into(), "tab\there".into(), "a\u{2028}b".into()] {
        let (status, refused) = admin.post("/api/admin/player-configs", static_config(&name, &files)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(refused["fields"][0]["field"], "name", "{refused}");
        let (status, refused) = admin.post("/api/admin/rating-pools", pool(json!(name))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(refused["fields"][0]["field"], "name", "{refused}");
    }
    assert_eq!(count(&db, "SELECT COUNT(*) FROM player_configs").await, 1);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM rating_pools").await, 0);

    created_config(&admin, static_config(&"x".repeat(100), &files)).await;
    let (status, created) = admin.post("/api/admin/rating-pools", pool(json!("  classic  "))).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let stored: String = sqlx::query_scalar("SELECT name FROM rating_pools").fetch_one(&db.pool).await.unwrap();
    assert_eq!(stored, "classic");
    let (status, taken) = admin.post("/api/admin/rating-pools", pool(json!("classic "))).await;
    assert_eq!(status, StatusCode::CONFLICT, "the same name with a space is the same pool: {taken}");
}

/// A-ADMIN-3: job creation refuses every combination MAGPIE could not run, and
/// says which: two simmers on different win% models, a lexicon from another
/// letter distribution, an `input_data` id that does not exist (or is the wrong
/// kind of file), a player config that does not exist. The win% rules on the
/// players themselves are refused where the player is made: a simmer must name
/// a model and a static player must not. Nothing is written for any of them.
#[tokio::test]
async fn job_creation_refuses_each_impossible_combination_and_says_which() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = files(&db).await;
    let german = db.input_data("letterdist", "german").await;
    let winpct = db.input_data("winpct", "winpct").await;
    let other_winpct = db.input_data("winpct", "winpct2").await;
    // More letters than MAGPIE holds: parsed at job creation now, rather than
    // failing every claim of the job (and overrunning MAGPIE's arrays).
    let too_many: String = (0..51)
        .map(|i| {
            let letter = char::from_u32(0x100 + i).unwrap();
            format!("{letter},{letter},1,1,0\n")
        })
        .collect();
    let oversized: Uuid = sqlx::query_scalar(
        "INSERT INTO input_data (path, role, name, sha256, bytes, tarball_date, content)
         VALUES ('letterdistributions/huge.csv', 'letterdist', 'huge', $1, 1, '20251004', $2)
         RETURNING id",
    )
    .bind(hex::encode(<sha2::Sha256 as sha2::Digest>::digest(b"huge")))
    .bind(too_many.as_bytes())
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let plain = created_config(&admin, static_config("static", &files)).await;
    let simmer = created_config(&admin, simming_config("simmer", &files, Some(winpct))).await;
    let other_simmer = created_config(&admin, simming_config("simmer2", &files, Some(other_winpct))).await;

    let with = |change: &dyn Fn(&mut Value)| {
        let mut body = games_job_body(&files, &plain["id"], &plain["id"]);
        change(&mut body);
        body
    };
    let cases = [
        (
            "two simmers on different win% models",
            games_job_body(&files, &simmer["id"], &other_simmer["id"]),
            "disagree on the win% model",
        ),
        (
            "a lexicon from another letter distribution",
            with(&|body| body["letterdist_id"] = json!(german)),
            "is not compatible with letter distribution \"german\"",
        ),
        ("a letter distribution that does not exist", with(&|body| body["letterdist_id"] = json!(Uuid::new_v4())), "no input data row"),
        ("a layout that does not exist", with(&|body| body["layout_id"] = json!(Uuid::new_v4())), "no input data row"),
        ("a lexicon given as the letter distribution", with(&|body| body["letterdist_id"] = json!(files.kwg)), "expected a letterdist row"),
        ("a letter distribution MAGPIE cannot hold", with(&|body| body["letterdist_id"] = json!(oversized)), "cannot be used"),
        ("a player config that does not exist", with(&|body| body["player_config_ids"] = json!([plain["id"], Uuid::new_v4()])), "player not found"),
    ];
    for (name, body, says) in cases {
        let (status, refusal) = admin.post("/api/admin/jobs", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {refusal}");
        assert!(message(&refusal).contains(says), "{name}: expected {says:?} in {refusal}");
    }
    assert_eq!(count(&db, "SELECT COUNT(*) FROM jobs").await, 0, "a refused job was written");

    let (status, refusal) = admin.post("/api/admin/player-configs", simming_config("no-model", &files, None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
    assert!(message(&refusal).contains("must name a win% model"), "{refusal}");
    let mut static_with_model = static_config("static-with-model", &files);
    static_with_model["winpct_id"] = json!(winpct);
    let (status, refusal) = admin.post("/api/admin/player-configs", static_with_model).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
    assert!(message(&refusal).contains("must not name a win% model"), "{refusal}");
    // A simmer with one candidate play never simulates: MAGPIE plays it.
    let mut one_candidate = simming_config("one-candidate", &files, Some(winpct));
    one_candidate["num_plays"] = json!(1);
    let (status, refusal) = admin.post("/api/admin/player-configs", one_candidate).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
    assert_eq!(refusal["fields"][0]["field"], "num_plays", "{refusal}");
    assert_eq!(count(&db, "SELECT COUNT(*) FROM player_configs").await, 3);
}

/// A-ADMIN-4: an allocation change answers with the jobs it named as they now
/// stand, complete with the job, purge with how many tasks it reset, and
/// delete with `204` -- and the public job page read afterwards agrees with
/// each.
#[tokio::test]
async fn each_lifecycle_action_answers_its_shape_and_a_read_agrees() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = files(&db).await;
    let job = api_games_job(&admin, &files).await;
    let read = || async {
        let (status, body) = send(&admin.app, get_request(&format!("/api/jobs/{job}"), &[])).await;
        (status, body)
    };
    let action = |name: &str| format!("/api/admin/jobs/{job}/{name}");

    let allocate = |allocation: i32| {
        admin.put(
            "/api/admin/jobs/allocations",
            json!({ "allocations": [{ "job_id": job, "allocation": allocation }] }),
        )
    };
    let (status, body) = allocate(40).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["jobs"], "{body}");
    let row = &body["jobs"][0];
    assert_eq!((&row["id"], &row["status"], &row["allocation"]), (&json!(job), &json!("active"), &json!(40)));
    let (_, page) = read().await;
    assert_eq!((&page["job"]["status"], &page["job"]["allocation"]), (&json!("active"), &json!(40)), "{page}");

    // Some history, for the purge to reset.
    let (status, assignment) = claim(&admin.app, &[], "1.0.0", &[]).await;
    assert_eq!(status, StatusCode::OK, "{assignment}");
    let (_, accepted) = send(
        &admin.app,
        post_json(
            "/api/worker/result",
            &[("x-worker-uuid", assignment["worker_uuid"].as_str().unwrap())],
            json!({ "claim_token": assignment["claim_token"], "movegens": 1000, "result": games_result(2, 1) }),
        ),
    )
    .await;
    assert_eq!(accepted, json!({ "accepted": true }));

    let (status, body) = allocate(0).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = &body["jobs"][0];
    assert_eq!((&row["id"], &row["status"], &row["allocation"]), (&json!(job), &json!("inactive"), &json!(0)));
    let (_, page) = read().await;
    assert_eq!((&page["job"]["status"], &page["job"]["allocation"]), (&json!("inactive"), &json!(0)), "{page}");
    assert_eq!((&page["tasks_total"], &page["tasks_completed"]), (&json!(1), &json!(1)), "{page}");

    let (status, body) = admin.post(&action("purge"), json!({})).await;
    assert_eq!((status, &body), (StatusCode::OK, &json!({ "tasks_reset": 1 })));
    let (_, page) = read().await;
    assert_eq!((&page["tasks_total"], &page["tasks_completed"]), (&json!(0), &json!(0)), "{page}");
    assert_eq!(page["games"]["units_completed"], json!(0), "{page}");

    let (status, body) = admin.post(&action("complete"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((&body["id"], &body["status"], &body["allocation"]), (&json!(job), &json!("completed"), &json!(0)));
    let (_, page) = read().await;
    assert_eq!(page["job"]["status"], "completed", "{page}");

    let (status, body) = admin.delete(&format!("/api/admin/jobs/{job}")).await;
    assert_eq!((status, &body), (StatusCode::NO_CONTENT, &Value::Null));
    let (status, _) = read().await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a deleted job is still readable");
    let (status, body) = admin.delete(&format!("/api/admin/jobs/{job}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

// --- A-ADMIN-8, 9, 10, 11 -------------------------------------------------------

/// A-ADMIN-8: a job's data-gaps view reports, per file a worker declined for,
/// how many distinct workers and how many declines -- the difference between
/// "one worker keeps retrying" and "the fleet is missing a file" -- most
/// widespread first, and only for the job asked about.
#[tokio::test]
async fn data_gaps_report_what_workers_declined_for() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let job = db.games_job(2).await;
    let other = db.games_job(2).await;
    let (kwg, klv) = ("a".repeat(64), "b".repeat(64));

    // Two workers, steered to `job` by listing the other one as unsupported.
    let (_, first) = claim(&admin.app, &[], "1.0.0", &[other]).await;
    let w1 = first["worker_uuid"].as_str().unwrap().to_string();
    assert_eq!(first["job_id"], json!(job.to_string()), "{first}");
    decline(&admin.app, &w1, &first, json!([
        { "role": "kwg", "name": "NWL23", "expected": kwg, "actual": null },
        { "role": "klv", "name": "NWL23", "expected": klv, "actual": "c".repeat(64) },
    ]))
    .await;
    let (_, again) = claim(&admin.app, &[("x-worker-uuid", &w1)], "1.0.0", &[other]).await;
    decline(&admin.app, &w1, &again, json!([{ "role": "kwg", "name": "NWL23", "expected": kwg }])).await;
    let (_, second) = claim(&admin.app, &[], "1.0.0", &[other]).await;
    let w2 = second["worker_uuid"].as_str().unwrap().to_string();
    decline(&admin.app, &w2, &second, json!([{ "role": "kwg", "name": "NWL23", "expected": kwg }])).await;

    // A gap on another job is that job's.
    let (_, elsewhere) = claim(&admin.app, &[], "1.0.0", &[job]).await;
    assert_eq!(elsewhere["job_id"], json!(other.to_string()), "{elsewhere}");
    let w3 = elsewhere["worker_uuid"].as_str().unwrap().to_string();
    decline(&admin.app, &w3, &elsewhere, json!([{ "role": "layout", "name": "standard15", "expected": kwg }])).await;

    let (status, gaps) = admin.get(&format!("/api/admin/jobs/{job}/data-gaps")).await;
    assert_eq!(status, StatusCode::OK, "{gaps}");
    let summary: Vec<(String, String, String, i64, i64)> = gaps
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            assert!(g["last_reported_at"].is_string(), "{g}");
            (
                g["role"].as_str().unwrap().into(),
                g["name"].as_str().unwrap().into(),
                g["expected"].as_str().unwrap().into(),
                g["workers"].as_i64().unwrap(),
                g["declines"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("kwg".into(), "NWL23".into(), kwg.clone(), 2, 3),
            ("klv".into(), "NWL23".into(), klv.clone(), 1, 1),
        ]
    );

    let (status, gaps) = admin.get(&format!("/api/admin/jobs/{}/data-gaps", Uuid::new_v4())).await;
    assert_eq!((status, gaps), (StatusCode::OK, json!([])));
    let (status, _) = send(&admin.app, get_request(&format!("/api/admin/jobs/{job}/data-gaps"), &[])).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// A-ADMIN-8b: a result says which derived files its worker ran without for
/// want of space (`derived_skipped`: the tables are a best attempt); the claim
/// keeps them sorted and once each, null for none or a build that does not
/// say, and the job's skipped-tables view counts them by role with the
/// workers that skipped each. Anything but a list of wmp, wit and rit is a
/// `400` naming the field, and the claim stays open.
#[tokio::test]
async fn skipped_tables_are_kept_and_counted() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let job = db.games_job(2).await;
    let submit = |uuid: String, assignment: Value, skipped: Option<Value>| {
        let app = admin.app.clone();
        async move {
            let mut body = json!({ "claim_token": assignment["claim_token"], "movegens": 10, "result": games_result(2, 1) });
            if let Some(skipped) = skipped {
                body["derived_skipped"] = skipped;
            }
            send(&app, post_json("/api/worker/result", &[("x-worker-uuid", uuid.as_str())], body)).await
        }
    };
    let mut claims = Vec::new();
    for skipped in [Some(json!(["rit", "wmp", "rit"])), Some(json!(["rit"])), Some(json!([])), None] {
        let (status, assignment) = claim(&admin.app, &[], "1.0.0", &[]).await;
        assert_eq!(status, StatusCode::OK, "{assignment}");
        let uuid = assignment["worker_uuid"].as_str().unwrap().to_string();
        claims.push(assignment["claim_token"].as_str().unwrap().to_string());
        let (status, body) = submit(uuid, assignment, skipped).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let stored: Vec<Option<Vec<String>>> = sqlx::query_scalar(
        "SELECT derived_skipped FROM task_claims WHERE claim_token::text = ANY($1) ORDER BY array_position($1, claim_token::text)",
    )
    .bind(&claims)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(stored, vec![Some(vec!["rit".into(), "wmp".into()]), Some(vec!["rit".into()]), None, None]);

    // Not a list of the three roles: refused, and the claim is still open.
    for wrong in [json!(["kwg"]), json!("rit"), json!([1])] {
        let (_, assignment) = claim(&admin.app, &[], "1.0.0", &[]).await;
        let uuid = assignment["worker_uuid"].as_str().unwrap().to_string();
        let token = assignment["claim_token"].clone();
        let (status, body) = submit(uuid, assignment, Some(wrong)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.to_string().contains("derived_skipped"), "{body}");
        let state: String = sqlx::query_scalar("SELECT state::text FROM task_claims WHERE claim_token::text = $1")
            .bind(token.as_str().unwrap())
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(state, "claimed");
    }

    let (status, skipped) = admin.get(&format!("/api/admin/jobs/{job}/skipped-tables")).await;
    assert_eq!(status, StatusCode::OK, "{skipped}");
    let summary: Vec<(String, i64, i64)> = skipped
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            assert!(s["last_completed_at"].is_string(), "{s}");
            (s["role"].as_str().unwrap().into(), s["tasks"].as_i64().unwrap(), s["workers"].as_i64().unwrap())
        })
        .collect();
    assert_eq!(summary, vec![("wmp".into(), 1, 1), ("rit".into(), 2, 2)]);
    let (status, skipped) = admin.get(&format!("/api/admin/jobs/{}/skipped-tables", Uuid::new_v4())).await;
    assert_eq!((status, skipped), (StatusCode::OK, json!([])));
}

/// A job's derived-data view lists each wordmap the job waits on and how its
/// build stands, so the job page can say why an active job hands out nothing;
/// once each is built it says so. A stored `use_rit` adds nothing: the rack
/// info table is retired, so it no longer brings in the wordmap it was built
/// from, and the player here asks for the wordmap itself.
#[tokio::test]
async fn a_jobs_derived_data_says_what_it_waits_for() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let job = db.games_job(2).await;
    sqlx::query(
        "UPDATE player_configs SET use_wordmap = true, use_rit = true
         WHERE id IN (SELECT player1_config_id FROM job_game_config WHERE job_id = $1)",
    )
    .bind(job)
    .execute(&db.pool)
    .await
    .unwrap();

    let states = |files: &Value| -> Vec<(String, String)> {
        files
            .as_array()
            .unwrap()
            .iter()
            .map(|f| (f["role"].as_str().unwrap().into(), f["state"].as_str().unwrap().into()))
            .collect()
    };
    // Nothing requested yet reads as pending: the same wait.
    let (status, files) = admin.get(&format!("/api/admin/jobs/{job}/derived-data")).await;
    assert_eq!(status, StatusCode::OK, "{files}");
    assert_eq!(states(&files), vec![("wmp".into(), "pending".into())]);

    assert_eq!(db.derived_ready(job).await, 1);
    let (_, files) = admin.get(&format!("/api/admin/jobs/{job}/derived-data")).await;
    assert_eq!(states(&files), vec![("wmp".into(), "built".into())]);

    // A job that needs none lists none; a job that does not exist is a 404.
    let plain = db.games_job(2).await;
    let (status, files) = admin.get(&format!("/api/admin/jobs/{plain}/derived-data")).await;
    assert_eq!((status, files), (StatusCode::OK, json!([])));
    let (status, _) = admin.get(&format!("/api/admin/jobs/{}/derived-data", Uuid::new_v4())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A-ADMIN-9: the fleet view counts the workers -- and the claims -- behind
/// each MAGPIE version the field has claimed with in the last week, most
/// widely run first. A worker last seen longer ago than that is not part of
/// the fleet. A claim counts while open or once completed in the week (each
/// read through its own index); one that lapsed does not.
#[tokio::test]
async fn the_fleet_view_counts_workers_by_the_version_they_run() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    db.games_job(2).await;

    let (_, first) = claim(&admin.app, &[], "1.0.0", &[]).await;
    let w1 = first["worker_uuid"].as_str().unwrap().to_string();
    let (status, _) = claim(&admin.app, &[("x-worker-uuid", &w1)], "1.0.0", &[]).await;
    assert_eq!(status, StatusCode::OK);
    for version in ["1.0.0", "1.2.3", "0.9.0"] {
        let (status, body) = claim(&admin.app, &[], version, &[]).await;
        assert_eq!(status, StatusCode::OK, "{version}: {body}");
    }
    sqlx::query("UPDATE task_claims SET claimed_at = now() - interval '8 days' WHERE magpie_version = '0.9.0'")
        .execute(&db.pool)
        .await
        .unwrap();

    let (status, fleet) = admin.get("/api/admin/fleet").await;
    assert_eq!(status, StatusCode::OK, "{fleet}");
    assert_eq!(
        fleet,
        json!([
            { "magpie_version": "1.0.0", "workers": 2, "claims": 3 },
            { "magpie_version": "1.2.3", "workers": 1, "claims": 1 },
        ])
    );

    // Completed in the week, though claimed before it: counted. Completed
    // before the week, or lapsed: not.
    sqlx::query(
        "UPDATE task_claims SET state = 'completed', completed_at = now() - interval '1 day',
                                claimed_at = now() - interval '9 days'
         WHERE magpie_version = '1.2.3'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE task_claims SET state = 'completed', completed_at = now() - interval '8 days'
         WHERE magpie_version = '0.9.0'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE task_claims SET state = 'abandoned'
         WHERE id = (SELECT id FROM task_claims WHERE claimed_by_anon_uuid = $1 LIMIT 1)",
    )
    .bind(w1.parse::<Uuid>().unwrap())
    .execute(&db.pool)
    .await
    .unwrap();
    let (status, fleet) = admin.get("/api/admin/fleet").await;
    assert_eq!(status, StatusCode::OK, "{fleet}");
    assert_eq!(
        fleet,
        json!([
            { "magpie_version": "1.0.0", "workers": 2, "claims": 2 },
            { "magpie_version": "1.2.3", "workers": 1, "claims": 1 },
        ])
    );
}

/// A backup run as `scripts/backup.sh` records one, finished `hours_ago`.
async fn backup_run(db: &TestDb, hours_ago: i64, ok: bool, rows: Value) {
    sqlx::query(
        "INSERT INTO backups (kind, s3_key, started_at, finished_at, row_counts, ok)
         VALUES ('pg_dump', 'pg/' || gen_random_uuid(),
                 now() - make_interval(hours => $1) - interval '3 minutes',
                 now() - make_interval(hours => $1), $2, $3)",
    )
    .bind(hours_ago as i32)
    .bind(rows)
    .bind(ok)
    .execute(&db.pool)
    .await
    .unwrap();
}

/// A-ADMIN-10: the backups view reports staleness from the `backups` table:
/// never having had a good backup is stale; a good one older than 36 hours is
/// stale however many failed runs came since; a recent good one is not. Runs
/// are listed newest first.
#[tokio::test]
async fn the_backups_view_reports_staleness_from_the_backups_table() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;

    let (status, view) = admin.get("/api/admin/backups").await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!((&view["stale"], &view["last_success_at"], &view["recent"]), (&json!(true), &Value::Null, &json!([])));

    backup_run(&db, 40, true, json!({ "jobs": 3, "users": 4 })).await;
    backup_run(&db, 1, false, json!({})).await;
    let (_, view) = admin.get("/api/admin/backups").await;
    assert_eq!(view["stale"], true, "a failure does not freshen anything: {view}");
    let age = view["last_success_age_seconds"].as_i64().unwrap();
    assert!((40 * 3600..40 * 3600 + 60).contains(&age), "{view}");
    let recent = view["recent"].as_array().unwrap();
    assert_eq!(recent.len(), 2, "{view}");
    assert_eq!((&recent[0]["ok"], &recent[1]["ok"]), (&json!(false), &json!(true)), "newest first: {view}");
    assert_eq!(recent[1]["total_rows"], json!(7), "{view}");
    assert_eq!(recent[1]["duration_seconds"], json!(180), "{view}");

    backup_run(&db, 2, true, json!({})).await;
    let (_, view) = admin.get("/api/admin/backups").await;
    assert_eq!(view["stale"], false, "{view}");
    let age = view["last_success_age_seconds"].as_i64().unwrap();
    assert!((2 * 3600..2 * 3600 + 60).contains(&age), "{view}");
}

/// A-ADMIN-11, the part that needs no MAGPIE: only a leave-generation job has
/// artifacts, and asking for any other job's is refused before anything is
/// built. The rebuild itself is pinned in `magpie_routes.rs`.
#[tokio::test]
async fn only_a_leave_jobs_artifacts_can_be_rebuilt() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let job = db.games_job(2).await;

    let (status, body) = admin.post(&format!("/api/admin/jobs/{job}/rebuild-artifacts"), json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(message(&body).contains("only leave generation jobs have artifacts"), "{body}");
    let (status, body) =
        admin.post(&format!("/api/admin/jobs/{}/rebuild-artifacts", Uuid::new_v4()), json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

// --- A-ADMIN-12, 13 ---------------------------------------------------------------

/// A-ADMIN-12: an admin bans a worker by anonymous UUID or by user id over the
/// API; that worker's next claim is refused, and lifting the ban restores it.
/// A ban names exactly one identity, and both halves are audited.
#[tokio::test]
async fn a_ban_by_either_identity_refuses_the_next_claim_and_unban_restores_it() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    db.games_job(2).await;

    let (_, first) = claim(&admin.app, &[], "1.0.0", &[]).await;
    let anon = first["worker_uuid"].as_str().unwrap().to_string();
    let user = db.user("contributor", false).await;
    let raw_key = "bt_".to_string() + &"b".repeat(64);
    sqlx::query("INSERT INTO api_keys (user_id, key_hash) VALUES ($1, $2)")
        .bind(user)
        .bind(birdtest::auth::api_key::hash_key(&raw_key))
        .execute(&db.pool)
        .await
        .unwrap();
    let bearer = format!("Bearer {raw_key}");

    let identities: [(&str, Value, (&str, &str)); 2] = [
        ("anon_uuid", json!(anon), ("x-worker-uuid", anon.as_str())),
        ("user_id", json!(user), ("authorization", bearer.as_str())),
    ];
    for (field, id, header) in &identities {
        let mut ban = json!({ "reason": "garbage" });
        ban[*field] = id.clone();
        let (status, body) = admin.post("/api/admin/workers/ban", ban).await;
        assert_eq!(status, StatusCode::CREATED, "{field}: {body}");
        let ban = body["id"].as_str().expect("the ban's id").to_string();

        let (status, body) = claim(&admin.app, &[*header], "1.0.0", &[]).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{field}: a banned worker claimed: {body}");
        assert!(message(&body).contains("banned"), "{body}");

        let (status, body) = admin.delete(&format!("/api/admin/workers/ban/{ban}")).await;
        assert_eq!((status, &body), (StatusCode::NO_CONTENT, &Value::Null), "{field}");
        let (status, body) = claim(&admin.app, &[*header], "1.0.0", &[]).await;
        assert_eq!(status, StatusCode::OK, "{field}: unban did not restore the worker: {body}");
    }

    let audited: Vec<(String, String)> = sqlx::query_as(
        "SELECT action, target_id FROM audit_log
         WHERE action IN ('worker.banned', 'worker.unbanned') ORDER BY id",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        audited,
        vec![
            ("worker.banned".into(), anon.clone()),
            ("worker.unbanned".into(), anon.clone()),
            ("worker.banned".into(), user.to_string()),
            ("worker.unbanned".into(), user.to_string()),
        ]
    );

    for body in [json!({ "user_id": user, "anon_uuid": anon }), json!({ "reason": "nobody" })] {
        let (status, refusal) = admin.post("/api/admin/workers/ban", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
        assert!(message(&refusal).contains("exactly one of user_id or anon_uuid"), "{refusal}");
    }
    // A reason is a sentence, and holds no NUL, which was a `500` (the audit's
    // pass 22).
    // Each refusal says which, on the field.
    for (reason, said) in [("x".repeat(1_001), "too long"), ("spam\u{0}".to_string(), "NUL")] {
        let (status, refusal) = admin.post("/api/admin/workers/ban", json!({ "user_id": user, "reason": reason })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
        assert!(message(&refusal).contains(said), "{refusal}");
        assert_eq!(refusal["fields"][0]["field"], "reason", "{refusal}");
    }
    let (status, _) = admin.delete(&format!("/api/admin/workers/ban/{}", Uuid::new_v4())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A-ADMIN-13: the audit log filters by job and pages through the result
/// newest first, every row exactly once, with a total that counts the filter
/// rather than the table.
#[tokio::test]
async fn the_audit_log_pages_and_filters_by_job() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = files(&db).await;
    let first = api_games_job(&admin, &files).await;
    let second = api_games_job(&admin, &files).await;
    for (job, allocation) in [(&first, 40), (&first, 0), (&second, 40), (&first, 30), (&first, 0)] {
        let rows = json!({ "allocations": [{ "job_id": job, "allocation": allocation }] });
        let (status, body) = admin.put("/api/admin/jobs/allocations", rows).await;
        assert_eq!(status, StatusCode::OK, "{job} at {allocation}%: {body}");
    }
    // A row about no job at all.
    let nuisance = db.user("nuisance", false).await;
    let (status, _) = admin.post("/api/admin/workers/ban", json!({ "user_id": nuisance })).await;
    assert_eq!(status, StatusCode::CREATED);

    let mut walked: Vec<Value> = Vec::new();
    for page in 0..4 {
        let (status, body) = admin.get(&format!("/api/admin/audit-log?job_id={first}&per_page=2&page={page}")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!((&body["total"], &body["page"], &body["per_page"]), (&json!(5), &json!(page), &json!(2)), "{body}");
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), [2, 2, 1, 0][page as usize], "page {page}: {body}");
        walked.extend(items.iter().cloned());
    }
    assert!(walked.iter().all(|row| row["job_id"] == json!(first)), "{walked:?}");
    let actions: Vec<&str> = walked.iter().map(|row| row["action"].as_str().unwrap()).collect();
    assert_eq!(
        actions,
        ["job.deactivated", "job.activated", "job.deactivated", "job.activated", "job.created"],
        "newest first"
    );
    let ids: Vec<i64> = walked.iter().map(|row| row["id"].as_i64().unwrap()).collect();
    assert!(ids.windows(2).all(|pair| pair[0] > pair[1]), "every row once, in order: {ids:?}");
    assert_eq!(
        (&walked[0]["old_status"], &walked[0]["new_status"], &walked[0]["reason"]),
        (&json!("active"), &json!("inactive"), &json!("30% -> 0%")),
        "{:?}",
        walked[0]
    );

    let (_, body) = admin.get(&format!("/api/admin/audit-log?job_id={second}")).await;
    let actions: Vec<&str> = body["items"].as_array().unwrap().iter().map(|r| r["action"].as_str().unwrap()).collect();
    assert_eq!((&body["total"], actions), (&json!(2), vec!["job.activated", "job.created"]));

    let (_, body) = admin.get(&format!("/api/admin/audit-log?job_id={first}&action=job.activated")).await;
    assert_eq!(body["total"], json!(2), "{body}");
    let (_, body) = admin.get("/api/admin/audit-log").await;
    assert_eq!(body["total"], json!(8), "the unfiltered log counts every row: {body}");
}

// --- A-ADMIN-30, 31 ----------------------------------------------------------

/// A-ADMIN-30: the task time limit is each job's, from ten minutes to a day:
/// an hour unless its creation names another, shown in its settings, changed
/// on its own (`PATCH .../time-limit`), refused on its field outside that
/// range at creation and after (and by the column's CHECK, so nothing gets
/// under it another way), and each change audited once
/// (`job.time_limit_changed`, from what to what) -- a change to what it
/// already is writes nothing. Claims made after a change are given it;
/// another job's are not.
#[tokio::test]
async fn the_task_time_limit_is_each_jobs_and_each_change_is_audited() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let changes = "SELECT COUNT(*) FROM audit_log WHERE action = 'job.time_limit_changed'";
    let files = files(&db).await;
    let limit = |job: &str| {
        let job = job.to_string();
        let admin = &admin;
        async move { admin.get(&format!("/api/jobs/{job}/config")).await.1["job"]["max_task_seconds"].clone() }
    };

    let job = api_games_job(&admin, &files).await;
    assert_eq!(limit(&job).await, json!(3600), "an hour unless the job says otherwise");

    // Created with a limit of its own, and refused one out of range.
    let player = created_config(&admin, static_config(&format!("p{}", Uuid::new_v4().simple()), &files)).await;
    let mut body = games_job_body(&files, &player["id"], &player["id"]);
    for refused in [0, 599, 86_401] {
        body["max_task_seconds"] = json!(refused);
        let (status, answer) = admin.post("/api/admin/jobs", body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}: {answer}");
        assert!(
            answer["fields"].as_array().unwrap().iter().any(|f| f["field"] == "max_task_seconds"),
            "{refused}: {answer}"
        );
    }
    body["max_task_seconds"] = json!(7200);
    let (status, answer) = admin.post("/api/admin/jobs", body).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let other = answer["jobs"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(limit(&other).await, json!(7200));

    let path = format!("/api/admin/jobs/{job}/time-limit");
    for refused in [0, 60, 599, 86_401] {
        let (status, body) = admin.patch(&path, json!({ "max_task_seconds": refused })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}: {body}");
        assert_eq!(body["fields"][0]["field"], "max_task_seconds", "{refused}: {body}");
    }
    assert_eq!(count(&db, changes).await, 0);
    let checked = sqlx::query("UPDATE jobs SET max_task_seconds = 599 WHERE id = $1::uuid")
        .bind(&job)
        .execute(&db.pool)
        .await;
    assert!(checked.is_err(), "the column refuses what the API does");
    let (status, _) = admin
        .patch(&format!("/api/admin/jobs/{}/time-limit", Uuid::new_v4()), json!({ "max_task_seconds": 1800 }))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, changed) = admin.patch(&path, json!({ "max_task_seconds": 1800 })).await;
    assert_eq!((status, &changed), (StatusCode::OK, &json!({ "max_task_seconds": 1800 })));
    let (actor, target, reason): (Uuid, String, String) = sqlx::query_as(
        "SELECT actor_user_id, target_id, reason FROM audit_log WHERE action = 'job.time_limit_changed'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!((actor, target.as_str(), reason.as_str()), (admin.id, job.as_str(), "max_task_seconds 3600 -> 1800"));

    let (status, _) = admin.patch(&path, json!({ "max_task_seconds": 1800 })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(count(&db, changes).await, 1, "an unchanged limit is not a change");
    assert_eq!(limit(&job).await, json!(1800));
    assert_eq!(limit(&other).await, json!(7200), "another job's limit is its own");

    // The claims made after the change are given it.
    let (status, body) = admin.put("/api/admin/jobs/allocations", json!({ "allocations": [{ "job_id": job, "allocation": 50 }] })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, assignment) = claim(&admin.app, &[], "1.0.0", &[]).await;
    assert_eq!(status, StatusCode::OK, "{assignment}");
    assert_eq!(assignment["max_task_seconds"], json!(1800), "{assignment}");

    // The floor itself is a limit an admin may set.
    let (status, changed) = admin.patch(&path, json!({ "max_task_seconds": 600 })).await;
    assert_eq!((status, &changed["max_task_seconds"]), (StatusCode::OK, &json!(600)), "{changed}");
}

/// A-ADMIN-31: a games or pairs job states how MAGPIE spends its threads,
/// `igp` unless the request says `pgp`, and refuses anything else on the
/// field. Its tasks carry it (`threading_mode` on the request), and its
/// settings show it; the assignment names the job.
#[tokio::test]
async fn a_games_jobs_threading_mode_is_on_its_settings_and_every_task() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = files(&db).await;
    let player = created_config(&admin, static_config("mirror", &files)).await;

    let mut refused = games_job_body(&files, &player["id"], &player["id"]);
    refused["threading_mode"] = json!("both");
    let (status, body) = admin.post("/api/admin/jobs", refused).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["fields"][0]["field"], "threading_mode", "{body}");

    let (status, games) = admin.post("/api/admin/jobs", games_job_body(&files, &player["id"], &player["id"])).await;
    assert_eq!(status, StatusCode::CREATED, "{games}");
    let games = games["jobs"][0]["id"].as_str().unwrap().to_string();
    let (status, pairs) = admin
        .post(
            "/api/admin/jobs",
            json!({
                "title": "parallel mirror", "job_type": "game_pairs", "variant": "classic",
                "letterdist_id": files.letterdist, "layout_id": files.layout,
                "player_config_ids": [player["id"]], "max_pairs": 100, "threading_mode": "pgp",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{pairs}");
    let pairs = pairs["jobs"][0]["id"].as_str().unwrap().to_string();

    for (job, mode) in [(&games, "igp"), (&pairs, "pgp")] {
        let (status, config) = admin.get(&format!("/api/jobs/{job}/config")).await;
        assert_eq!(status, StatusCode::OK, "{config}");
        assert_eq!(config["games"]["threading_mode"], mode, "{config}");
    }

    let (status, body) = admin.put("/api/admin/jobs/allocations", json!({ "allocations": [{ "job_id": pairs, "allocation": 50 }] })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, assignment) = claim(&admin.app, &[], "1.0.0", &[]).await;
    assert_eq!(status, StatusCode::OK, "{assignment}");
    assert_eq!(assignment["job_id"], json!(pairs), "{assignment}");
    assert!(
        assignment["job_name"].as_str().unwrap().starts_with("parallel mirror: "),
        "named for its title and players: {assignment}"
    );
    assert_eq!(assignment["task_request"]["threading_mode"], "pgp", "{assignment}");
}

// --- A-ADMIN-32 --------------------------------------------------------------

/// A-ADMIN-32: a job's MAGPIE floor is changed on its own
/// (`PATCH .../min-magpie-version`), for any job and in any state, up or down.
/// Read strictly: anything that is not `major.minor[.patch]` is a `400` on the
/// field. Each change is audited once (`job.min_magpie_version_changed`, from
/// what to what), and a change to what it already is writes nothing. Claims
/// made after it are filtered by it -- a worker below it is told the version
/// to upgrade to -- while a claim already made keeps its task and submits. A
/// completed job stays completed.
#[tokio::test]
async fn a_jobs_magpie_floor_is_changed_on_its_own_in_any_state() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let changes = "SELECT COUNT(*) FROM audit_log WHERE action = 'job.min_magpie_version_changed'";
    let job = db.games_job(2).await;
    let path = format!("/api/admin/jobs/{job}/min-magpie-version");
    let floor = |job: Uuid| {
        let admin = &admin;
        async move { admin.get(&format!("/api/jobs/{job}/config")).await.1["job"]["min_magpie_version"].clone() }
    };
    let before = floor(job).await;
    assert!(before.is_string(), "{before}");

    for refused in ["", "1", "v1.0.0", "1.x", "1.2.3.4", "1.-2.0"] {
        let (status, body) = admin.patch(&path, json!({ "min_magpie_version": refused })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused:?}: {body}");
        assert_eq!(body["fields"][0]["field"], "min_magpie_version", "{refused:?}: {body}");
    }
    let (status, _) = admin
        .patch(&format!("/api/admin/jobs/{}/min-magpie-version", Uuid::new_v4()), json!({ "min_magpie_version": "1.0.0" }))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(count(&db, changes).await, 0);

    // A worker at 1.0.0 claims a task before the floor rises past it.
    let (status, open) = claim(&admin.app, &[], "1.0.0", &[]).await;
    assert_eq!(status, StatusCode::OK, "{open}");

    let (status, changed) = admin.patch(&path, json!({ "min_magpie_version": "1.5" })).await;
    assert_eq!((status, &changed), (StatusCode::OK, &json!({ "min_magpie_version": "1.5.0" })));
    let (actor, target, reason): (Uuid, String, String) = sqlx::query_as(
        "SELECT actor_user_id, target_id, reason FROM audit_log WHERE action = 'job.min_magpie_version_changed'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let expected = format!("min_magpie_version {} -> 1.5.0", before.as_str().unwrap());
    assert_eq!((actor, target, reason), (admin.id, job.to_string(), expected));
    assert_eq!(floor(job).await, json!("1.5.0"));
    let (status, _) = admin.patch(&path, json!({ "min_magpie_version": "1.5.0" })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(count(&db, changes).await, 1, "an unchanged floor is not a change");

    // A new claim below it is told what to upgrade to; the open claim submits.
    let (status, body) = claim(&admin.app, &[], "1.0.0", &[]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["shutdown"]["required_magpie_version"], json!("1.5.0"), "{body}");
    let uuid = open["worker_uuid"].as_str().unwrap();
    let (status, body) = send(
        &admin.app,
        post_json(
            "/api/worker/result",
            &[("x-worker-uuid", uuid)],
            json!({ "claim_token": open["claim_token"], "movegens": 10, "result": games_result(2, 1) }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "a claim made under the old floor keeps its task: {body}");
    let (status, body) = claim(&admin.app, &[], "1.5.0", &[]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["claim_token"].is_string(), "a worker at the floor is given work: {body}");

    // Down again, and on a completed job, which stays completed.
    let (status, body) = admin.post(&format!("/api/admin/jobs/{job}/complete"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, changed) = admin.patch(&path, json!({ "min_magpie_version": "0.1.0" })).await;
    assert_eq!((status, &changed["min_magpie_version"]), (StatusCode::OK, &json!("0.1.0")), "{changed}");
    let status: String = sqlx::query_scalar("SELECT status::text FROM jobs WHERE id = $1")
        .bind(job)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(status, "completed");
    assert_eq!(count(&db, changes).await, 2);
}

// --- A-ADMIN-33, A-ADMIN-34 ---------------------------------------------------

/// A-ADMIN-33: a simming player states its rollout search (MAGPIE 0.2.0):
/// the rollout finish, LAMC and RLAMC, off when it leaves them out and each
/// search on with MAGPIE's defaults for what it leaves out -- LAMC's larger
/// surrogate and RLAMC's smaller per-play minimum when RLAMC is on, as the
/// CLI has them. A static player states none of them, and one that does is
/// refused; a value MAGPIE's CLI would refuse is refused on its own field.
#[tokio::test]
async fn a_simmer_states_its_rollout_search_and_a_static_player_none() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = files(&db).await;
    let winpct = db.input_data("winpct", "winpct_english").await;

    let plain = created_config(&admin, simming_config("plain-sim", &files, Some(winpct))).await;
    assert_eq!(plain["sim_finish"], json!(false), "{plain}");
    assert_eq!(plain["lamc"], json!({ "enabled": false }), "{plain}");
    assert_eq!(plain["rlamc"], json!({ "enabled": false }), "{plain}");
    assert_eq!(plain["min_play_iterations"], json!(500), "{plain}");

    let static_player = created_config(&admin, static_config("plain-static", &files)).await;
    for key in ["sim_finish", "lamc", "rlamc"] {
        assert_eq!(static_player[key], Value::Null, "{key}: {static_player}");
    }

    let mut body = simming_config("searcher", &files, Some(winpct));
    body["sim_finish"] = json!(true);
    body["lamc"] = json!({ "enabled": true, "pool_size": 32, "features": ["score", "Equity"] });
    body["rlamc"] = json!({ "enabled": true, "levels": [{ "search": "topk" }, {}] });
    let searcher = created_config(&admin, body).await;
    assert_eq!(searcher["sim_finish"], json!(true));
    let lamc = &searcher["lamc"];
    assert_eq!(lamc["pool_size"], json!(32), "{lamc}");
    assert_eq!(lamc["features"], json!(["score", "equity"]), "{lamc}");
    assert_eq!((&lamc["max_rounds"], &lamc["max_evaluated"]), (&json!(24), &json!(256)), "{lamc}");
    assert_eq!((&lamc["explore_share"], &lamc["refine"]), (&json!(0.3), &json!(true)), "{lamc}");
    let rlamc = &searcher["rlamc"];
    assert_eq!((&rlamc["depth"], &rlamc["pre_endgame"]), (&json!(2), &json!(true)), "{rlamc}");
    assert_eq!(rlamc["levels"][0]["search"], json!("topk"), "{rlamc}");
    assert_eq!(rlamc["levels"][1]["pool_size"], json!(8), "{rlamc}");
    assert_eq!(searcher["min_play_iterations"], json!(50), "RLAMC's own minimum: {searcher}");
    // The public read shows them as stored.
    let (status, public) = admin.get(&format!("/api/player-configs/{}", searcher["id"].as_str().unwrap())).await;
    assert_eq!(status, StatusCode::OK, "{public}");
    assert_eq!((&public["lamc"], &public["rlamc"]), (lamc, rlamc), "{public}");

    let refused = [
        ("static-finish", json!({ "sim_finish": false }), true, "num_plies"),
        ("static-lamc", json!({ "lamc": { "enabled": false } }), true, "num_plies"),
        ("small-pool", json!({ "lamc": { "enabled": true, "pool_size": 1 } }), false, "lamc.pool_size"),
        ("off-but-set", json!({ "lamc": { "enabled": false, "keep": 2 } }), false, "lamc.keep"),
        ("greedy", json!({ "lamc": { "enabled": true, "explore_share": 0.96 } }), false, "lamc.explore_share"),
        ("no-features", json!({ "lamc": { "enabled": true, "features": [] } }), false, "lamc.features"),
        ("deep", json!({ "rlamc": { "enabled": true, "depth": 5 } }), false, "rlamc.depth"),
        ("short", json!({ "rlamc": { "enabled": true, "depth": 2, "levels": [{}] } }), false, "rlamc.levels"),
        ("far", json!({ "rlamc": { "enabled": true, "levels": [{ "horizon_plies": 17 }] } }), false, "rlamc.levels[0].horizon_plies"),
        ("searchless", json!({ "rlamc": { "enabled": true, "levels": [{ "search": "bfs" }] } }), false, "rlamc.levels[0].search"),
    ];
    for (name, extra, statically, field) in refused {
        let mut body = if statically { static_config(name, &files) } else { simming_config(name, &files, Some(winpct)) };
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        let (status, response) = admin.post("/api/admin/player-configs", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {response}");
        assert_eq!(response["fields"][0]["field"], field, "{name}: {response}");
    }
}

/// A-ADMIN-34: a job that plays any of MAGPIE 0.2.0's rollout settings -- a
/// player's rollout finish, LAMC or RLAMC, or a games or pairs job's
/// `autoplay_static_bag` above 0 -- needs MAGPIE 0.2.0: created on an older
/// floor it is refused on `min_magpie_version`, naming what needs it, and its
/// floor cannot be lowered past it later. One with all of them off keeps any
/// floor. `autoplay_static_bag` is 0 unless the request says otherwise, 0 to
/// 100, and refused on a job type that plays no games from the start. Its
/// tasks carry the player's settings and the job's bag, and its settings show
/// the bag.
#[tokio::test]
async fn a_job_playing_the_rollout_settings_needs_magpie_0_2_0() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = files(&db).await;
    let winpct = db.input_data("winpct", "winpct_english").await;
    let mut body = simming_config("lamc-sim", &files, Some(winpct));
    body["lamc"] = json!({ "enabled": true });
    // No derived files to wait for before the claim below.
    body["use_wordmap"] = json!(false);
    body["use_rit"] = json!(false);
    let searcher = created_config(&admin, body).await;
    let plain = created_config(&admin, static_config("plain", &files)).await;

    let job = |player: &Value, extra: Value| {
        let mut body = games_job_body(&files, &player["id"], &player["id"]);
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        body
    };
    for (player, extra, needle) in [
        (&searcher, json!({ "min_magpie_version": "0.1.5" }), "lamc-sim's LAMC"),
        (&searcher, json!({}), "lamc-sim's LAMC"),
        (&plain, json!({ "autoplay_static_bag": 12 }), "autoplay_static_bag 12"),
    ] {
        let (status, refused) = admin.post("/api/admin/jobs", job(player, extra.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{extra}: {refused}");
        assert_eq!(refused["fields"][0]["field"], "min_magpie_version", "{refused}");
        let why = refused["fields"][0]["message"].as_str().unwrap();
        assert!(why.contains(needle) && why.contains("0.2.0"), "{why}");
    }
    for (extra, field) in [
        (json!({ "autoplay_static_bag": 101, "min_magpie_version": "0.2.0" }), "autoplay_static_bag"),
        (json!({ "autoplay_static_bag": -1, "min_magpie_version": "0.2.0" }), "autoplay_static_bag"),
    ] {
        let (status, refused) = admin.post("/api/admin/jobs", job(&plain, extra)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(refused["fields"][0]["field"], field, "{refused}");
    }
    let (status, refused) = admin
        .post(
            "/api/admin/jobs",
            json!({
                "job_type": "opening_rack", "variant": "classic", "letterdist_id": files.letterdist,
                "layout_id": files.layout, "player_config_id": plain["id"], "autoplay_static_bag": 0,
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["fields"][0]["field"], "autoplay_static_bag", "{refused}");

    // All off: any floor, and a bag of 0 unless asked.
    let (status, created) = admin.post("/api/admin/jobs", job(&plain, json!({}))).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let plain_job = created["jobs"][0]["id"].as_str().unwrap().to_string();
    let (_, config) = admin.get(&format!("/api/jobs/{plain_job}/config")).await;
    assert_eq!(config["games"]["autoplay_static_bag"], json!(0), "{config}");

    let (status, created) = admin
        .post("/api/admin/jobs", job(&searcher, json!({ "min_magpie_version": "0.2.0", "autoplay_static_bag": 20 })))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let lamc_job = created["jobs"][0]["id"].as_str().unwrap().to_string();
    let (_, config) = admin.get(&format!("/api/jobs/{lamc_job}/config")).await;
    assert_eq!(config["games"]["autoplay_static_bag"], json!(20), "{config}");
    assert_eq!(config["players"][0]["lamc"]["pool_size"], json!(16), "{config}");

    // Its floor stays at 0.2.0 or above; the plain job's goes anywhere.
    let (status, refused) = admin
        .patch(&format!("/api/admin/jobs/{lamc_job}/min-magpie-version"), json!({ "min_magpie_version": "0.1.5" }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["fields"][0]["field"], "min_magpie_version", "{refused}");
    let (status, raised) = admin
        .patch(&format!("/api/admin/jobs/{lamc_job}/min-magpie-version"), json!({ "min_magpie_version": "0.3.0" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{raised}");
    let (status, lowered) = admin
        .patch(&format!("/api/admin/jobs/{plain_job}/min-magpie-version"), json!({ "min_magpie_version": "0.1.0" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{lowered}");

    let (status, body) =
        admin.put("/api/admin/jobs/allocations", json!({ "allocations": [{ "job_id": lamc_job, "allocation": 50 }] })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, assignment) = claim(&admin.app, &[], "0.3.0", &[]).await;
    assert_eq!(status, StatusCode::OK, "{assignment}");
    let request = &assignment["task_request"];
    assert_eq!(request["autoplay_static_bag"], json!(20), "{request}");
    for seat in ["player1", "player2"] {
        assert_eq!(request[seat]["sim_finish"], json!(false), "{request}");
        assert_eq!(request[seat]["lamc"]["enabled"], json!(true), "{request}");
        assert_eq!(request[seat]["lamc"]["max_evaluated"], json!(128), "{request}");
        assert_eq!(request[seat]["rlamc"], json!({ "enabled": false }), "{request}");
    }
}

// --- A-ADMIN-35 ---------------------------------------------------------------

/// A-ADMIN-35: a player config opens with an opening book (MAGPIE 0.2.0):
/// the one published for its lexicon, pinned on the config and shown by the
/// reads, and refused for a lexicon with none. A games job with a book player
/// needs MAGPIE 0.2.0; its tasks name the book per player and pin its bytes
/// in `expected_data` (role `book`, no tarball, no source). Refused: a book
/// player in an opening-rack job, a job on another board than the book's,
/// and two players with different books.
#[tokio::test]
async fn a_player_opens_with_its_lexicons_opening_book() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let mut files = files(&db).await;
    files.kwg = db.input_data("kwg", "CSW24").await;
    files.klv = db.input_data("klv", "CSW24").await;
    let book = birdtest::opening_book::for_lexicon("CSW24").unwrap();

    let mut body = static_config("booked", &files);
    body["opening_book"] = json!(true);
    let booked = created_config(&admin, body).await;
    assert_eq!(booked["opening_book"]["name"], json!("CSW24"), "{booked}");
    assert_eq!(booked["opening_book"]["sha256"], json!(book.sha256), "{booked}");
    assert_eq!(booked["opening_book"]["release"], json!(book.release), "{booked}");
    let (status, public) = admin.get(&format!("/api/player-configs/{}", booked["id"].as_str().unwrap())).await;
    assert_eq!(status, StatusCode::OK, "{public}");
    assert_eq!(public["opening_book"], booked["opening_book"], "{public}");
    let plain = created_config(&admin, static_config("bookless", &files)).await;
    assert_eq!(plain["opening_book"], Value::Null, "{plain}");

    // NWL23 has no book.
    let nwl = Files { kwg: db.input_data("kwg", "NWL23").await, klv: db.input_data("klv", "NWL23").await, ..files };
    let mut body = static_config("nwl-booked", &nwl);
    body["opening_book"] = json!(true);
    let (status, refused) = admin.post("/api/admin/player-configs", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["fields"][0]["field"], "opening_book", "{refused}");

    let job = |files: &Files, p1: &Value, p2: &Value, floor: &str| {
        let mut body = games_job_body(files, &p1["id"], &p2["id"]);
        body["min_magpie_version"] = json!(floor);
        body
    };
    // The floor.
    let (status, refused) = admin.post("/api/admin/jobs", job(&files, &booked, &plain, "0.1.5")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["fields"][0]["field"], "min_magpie_version", "{refused}");
    let why = refused["fields"][0]["message"].as_str().unwrap();
    assert!(why.contains("booked's opening book") && why.contains("0.2.0"), "{why}");

    // Another board than the book's.
    let other_board = Files { layout: db.input_data("layout", "other15").await, ..files };
    let (status, refused) = admin.post("/api/admin/jobs", job(&other_board, &booked, &plain, "0.2.0")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(message(&refused).contains("board other15"), "{refused}");

    // An opening-rack job, refused before its floor is.
    let (status, refused) = admin
        .post(
            "/api/admin/jobs",
            json!({
                "job_type": "opening_rack", "variant": "classic", "letterdist_id": files.letterdist,
                "layout_id": files.layout, "player_config_id": booked["id"],
                "min_magpie_version": "0.1.5",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["fields"][0]["field"], "player_config_id", "{refused}");

    // Two releases of the CSW24 book.
    let reissued = created_config(&admin, {
        let mut body = static_config("rebooked", &files);
        body["opening_book"] = json!(true);
        body
    })
    .await;
    sqlx::query(
        "UPDATE player_configs
         SET opening_book = opening_book || jsonb_build_object('release', 'book-CSW24-later', 'sha256', $2::text)
         WHERE id = $1",
    )
    .bind(Uuid::parse_str(reissued["id"].as_str().unwrap()).unwrap())
    .bind("ab".repeat(32))
    .execute(&db.pool)
    .await
    .unwrap();
    let (status, refused) = admin.post("/api/admin/jobs", job(&files, &booked, &reissued, "0.2.0")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(message(&refused).contains("MAGPIE plays one book"), "{refused}");

    // A book player against a bookless one.
    let (status, created) = admin.post("/api/admin/jobs", job(&files, &booked, &plain, "0.2.0")).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let job_id = created["jobs"][0]["id"].as_str().unwrap().to_string();
    let (_, config) = admin.get(&format!("/api/jobs/{job_id}/config")).await;
    let books: Vec<_> = config["players"].as_array().unwrap().iter().map(|p| p["opening_book"]["name"].clone()).collect();
    assert!(books.contains(&json!("CSW24")) && books.contains(&Value::Null), "{config}");

    let (status, body) =
        admin.put("/api/admin/jobs/allocations", json!({ "allocations": [{ "job_id": job_id, "allocation": 50 }] })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, assignment) = claim(&admin.app, &[], "0.2.0", &[]).await;
    assert_eq!(status, StatusCode::OK, "{assignment}");
    let request = &assignment["task_request"];
    let seats: Vec<_> = ["player1", "player2"].iter().map(|seat| request[*seat]["opening_book"].clone()).collect();
    assert!(seats.contains(&json!("CSW24")) && seats.contains(&Value::Null), "{request}");
    let books: Vec<_> = assignment["expected_data"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["role"] == "book")
        .cloned()
        .collect();
    assert_eq!(
        books,
        vec![json!({
            "role": "book", "name": "CSW24", "path": "books/CSW24.obk", "sha256": book.sha256,
            "tarball_date": null, "bytes": book.bytes, "sources": [],
        })],
        "{assignment}"
    );
}
