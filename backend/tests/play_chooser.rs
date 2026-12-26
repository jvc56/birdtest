//! PlayChooser players, steered inferences and the three data tables (MAGPIE
//! 0.3.0), and the stepping through a saved game that came with them: what the
//! routes store and refuse, what a task carries, what a result may state, and
//! what migration 0008 makes of a database from before it.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use serde_json::{json, Value};
use sqlx::Executor;
use uuid::Uuid;

// --- helpers ----------------------------------------------------------------

struct Admin {
    app: axum::Router,
    headers: Vec<(String, String)>,
}

impl Admin {
    async fn new(db: &TestDb) -> Self {
        let state = db.state().await;
        let id = db.user("root", true).await;
        let headers = admin_headers(&state.cfg, id);
        Admin { app: birdtest::app(state), headers }
    }

    fn refs(&self) -> Vec<(&str, &str)> {
        self.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
    }

    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        send(&self.app, post_json(path, &self.refs(), body)).await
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

    async fn created(&self, body: Value) -> Value {
        let (status, created) = self.post("/api/admin/player-configs", body).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        created
    }

    /// The fields a config is refused on.
    async fn refused(&self, what: &str, body: Value) -> Vec<String> {
        let (status, refused) = self.post("/api/admin/player-configs", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{what}: {refused}");
        fields(&refused)
    }
}

fn fields(refused: &Value) -> Vec<String> {
    refused["fields"]
        .as_array()
        .map(|all| all.iter().map(|f| f["field"].as_str().unwrap().to_string()).collect())
        .unwrap_or_default()
}

/// All a refusal says: its message and each field's.
fn said(refused: &Value) -> String {
    let mut text = refused["message"].as_str().unwrap_or_default().to_string();
    for field in refused["fields"].as_array().into_iter().flatten() {
        text.push('\n');
        text.push_str(field["message"].as_str().unwrap());
    }
    text
}

/// `base` with every key of `extra` set in it.
fn with(base: &Value, extra: Value) -> Value {
    let mut body = base.clone();
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    body
}

/// The files of a CSW24 job over English, with the tables CSW24 has.
#[derive(Clone, Copy)]
struct Files {
    letterdist: Uuid,
    layout: Uuid,
    kwg: Uuid,
    klv: Uuid,
    winpct: Uuid,
    pat: Uuid,
    inftemp: Uuid,
    pegadjust: Uuid,
}

async fn csw(db: &TestDb) -> Files {
    Files {
        letterdist: db.input_data("letterdist", "english").await,
        layout: db.input_data("layout", "standard15").await,
        kwg: db.input_data("kwg", "CSW24").await,
        klv: db.input_data("klv", "CSW24").await,
        winpct: db.input_data("winpct", "winpct_english").await,
        pat: db.input_data("pat", "CSW24").await,
        inftemp: db.input_data("inftemp", "CSW24_inftemp").await,
        pegadjust: db.input_data("pegadjust", "CSW24_pegadjust").await,
    }
}

fn chooser(name: &str, files: &Files) -> Value {
    json!({
        "name": name, "recorder_type": "best", "kwg_id": files.kwg, "klv_id": files.klv,
        "winpct_id": files.winpct, "play_chooser": {}, "movegens_per_move": 200_000,
        "pat_id": files.pat, "inftemp_id": files.inftemp, "pegadjust_id": files.pegadjust,
        "num_plays_recorded": 5, "use_wordmap": false,
    })
}

/// A simmer that infers and steers.
fn steered(name: &str, files: &Files) -> Value {
    json!({
        "name": name, "recorder_type": "best", "kwg_id": files.kwg, "klv_id": files.klv,
        "winpct_id": files.winpct, "num_plies": 2, "num_plays": 5, "num_plays_recorded": 5,
        "max_iterations": 100, "movegens_per_move": 2_640_000, "use_inference": true, "time_limit_secs": 0,
        "inftemp_id": files.inftemp, "inference_steer": { "enabled": true }, "use_wordmap": false,
    })
}

/// A static player.
fn statically(name: &str, files: &Files) -> Value {
    json!({
        "name": name, "recorder_type": "best", "kwg_id": files.kwg, "klv_id": files.klv,
        "num_plays_recorded": 5, "use_wordmap": false,
    })
}

fn games_between(files: &Files, p1: &Value, p2: &Value) -> Value {
    json!({
        "job_type": "games", "variant": "classic", "letterdist_id": files.letterdist,
        "layout_id": files.layout, "player_config_ids": [p1["id"], p2["id"]],
        "games_per_batch": 2, "max_games": 1000, "min_magpie_version": "0.3.0",
    })
}

async fn first_claim(app: &axum::Router) -> (Value, String) {
    let (status, body) = send(app, post_json("/api/worker/task", &[], claim_body("0.3.0", &[]))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let uuid = body["worker_uuid"].as_str().unwrap_or_else(|| panic!("no worker_uuid in {body}")).to_string();
    (body, uuid)
}

/// Submits `positions` with a result of `result`'s tally as a new worker.
async fn submit(app: &axum::Router, mut result: Value, positions: Value) -> (StatusCode, Value, Value) {
    let (assignment, uuid) = first_claim(app).await;
    result["positions"] = positions;
    let (status, body) = send(
        app,
        post_json(
            "/api/worker/result",
            &[("x-worker-uuid", uuid.as_str())],
            json!({ "claim_token": assignment["claim_token"], "movegens": 1000, "result": result }),
        ),
    )
    .await;
    (status, body, assignment)
}

/// A static turn of a game with `moves` ranked moves, the `played`th of which
/// was made.
fn turn(game: i32, turn: i32, moves: usize, played: usize) -> Value {
    let ranked: Vec<Value> = (1..=moves)
        .map(|rank| json!({ "move": format!("8D M{rank}"), "score": 100 - rank as i64, "equity": 100.0 - rank as f64 }))
        .collect();
    let mut position = json!({
        "game_index": game, "turn_number": turn, "player": 1 + (game + turn) % 2, "rack": "AABCDE?",
        "position": format!("cgp-{game}-{turn}"), "analysis": "static",
        "played_move": format!("8D M{played}"), "played_move_score": 100 - played as i64,
        "num_moves": 40, "moves": ranked,
    });
    if turn > 0 {
        position["previous_move"] = json!("8D DAB");
        position["previous_move_score"] = json!(10);
    }
    position
}

// --- Player configs ----------------------------------------------------------

/// A-ADMIN-36: a PlayChooser player is stored with its budget, its lexicon's
/// opening book and what PlayChooser reads, none of what it decides, and is
/// shown so; it is refused without a budget or a win% model, and with any
/// setting PlayChooser makes itself.
#[tokio::test]
async fn a_play_chooser_player_has_a_budget_and_none_of_the_search_settings() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = csw(&db).await;

    let made = admin.created(chooser("chooser", &files)).await;
    assert_eq!(made["play_chooser"], json!({ "book": "CSW24" }), "{made}");
    assert_eq!(made["movegens_per_move"], json!(200_000), "{made}");
    assert_eq!(made["num_plies"], json!(0), "{made}");
    assert_eq!((&made["endgame_plies"], &made["peg_max_bag"]), (&json!(0), &json!(0)), "{made}");
    for (key, default) in [("inference_margin", 5.0), ("utility_w_winpct", 1.0)] {
        assert_eq!(made[key], json!(default), "{key}: {made}");
    }
    for key in ["max_iterations", "stopping_pct", "use_inference", "time_limit_secs", "min_play_iterations",
                "threshold", "sampling_rule", "sim_finish", "lamc", "rlamc", "opening_book", "inference_steer"] {
        assert_eq!(made[key], Value::Null, "{key}: {made}");
    }
    for (key, id) in [("pat_id", files.pat), ("inftemp_id", files.inftemp), ("pegadjust_id", files.pegadjust)] {
        assert_eq!(made[key], json!(id), "{made}");
    }

    // The tables are its player's to have or not, and so is the book.
    let bare = with(
        &chooser("bare", &files),
        json!({ "play_chooser": { "book": null }, "pat_id": null, "inftemp_id": null, "pegadjust_id": null }),
    );
    let bare = admin.created(bare).await;
    assert_eq!(bare["play_chooser"], json!({ "book": null }), "{bare}");
    // NWL23 has no published book, so there is none to fill in.
    let nwl = Files { kwg: db.input_data("kwg", "NWL23").await, ..files };
    let nwl_player = admin.created(with(&chooser("nwl", &nwl), json!({ "pat_id": null }))).await;
    assert_eq!(nwl_player["play_chooser"], json!({ "book": null }), "{nwl_player}");

    let base = chooser("refused", &files);
    for (extra, field) in [
        (json!({ "movegens_per_move": null }), "movegens_per_move"),
        (json!({ "winpct_id": null }), "winpct_id"),
        (json!({ "num_plies": 2 }), "num_plies"),
        (json!({ "max_iterations": 100 }), "max_iterations"),
        (json!({ "stopping_pct": 99.0 }), "stopping_pct"),
        (json!({ "use_inference": true }), "use_inference"),
        (json!({ "time_limit_secs": 0 }), "time_limit_secs"),
        (json!({ "min_play_iterations": 10 }), "min_play_iterations"),
        (json!({ "threshold": "gk16" }), "threshold"),
        (json!({ "sampling_rule": "top_two_ids" }), "sampling_rule"),
        (json!({ "sim_finish": true }), "sim_finish"),
        (json!({ "lamc": { "enabled": false } }), "lamc"),
        (json!({ "rlamc": { "enabled": false } }), "rlamc"),
        (json!({ "inference_steer": { "enabled": false } }), "inference_steer"),
        (json!({ "endgame_plies": 6 }), "endgame_plies"),
        (json!({ "peg_max_bag": 2 }), "peg_max_bag"),
        (json!({ "opening_book": true }), "opening_book"),
        (json!({ "play_chooser": { "book": "NWL23" } }), "play_chooser.book"),
        (json!({ "play_chooser": { "peg": false } }), "play_chooser.peg"),
    ] {
        assert_eq!(admin.refused(&extra.to_string(), with(&base, extra.clone())).await, [field], "{extra}");
    }
    // A file of another kind is not a table of this one.
    let (status, body) =
        admin.post("/api/admin/player-configs", with(&base, json!({ "pat_id": files.winpct }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

/// A-ADMIN-37: a simmer steers its inferences only with temperatures to steer
/// by and a budget four times what steering can take, and reads temperatures
/// only when it infers; PAT weights go with the win% model of the lexicon's
/// own letter distribution. A static player has none of it. A simmer that
/// says nothing has it all off.
#[tokio::test]
async fn a_simmer_steers_with_temperatures_and_a_budget_for_it() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = csw(&db).await;

    let made = admin.created(steered("steered", &files)).await;
    let on = json!({ "enabled": true, "racks": 500, "rollouts": 60, "max_bag": 20 });
    assert_eq!(made["inference_steer"], on, "{made}");
    assert_eq!(made["play_chooser"], Value::Null, "{made}");

    // Temperatures alone, no steering; and no budget is an unlimited one.
    let base = steered("other", &files);
    let unsteered = admin.created(with(&base, json!({ "name": "unsteered", "inference_steer": null, "movegens_per_move": 1000 }))).await;
    assert_eq!(unsteered["inference_steer"], json!({ "enabled": false }), "{unsteered}");
    admin.created(with(&base, json!({ "name": "unbounded", "movegens_per_move": null }))).await;
    let plain = with(&base, json!({ "name": "plain", "inference_steer": null, "inftemp_id": null, "use_inference": null }));
    let plain = admin.created(plain).await;
    assert_eq!(plain["inference_steer"], json!({ "enabled": false }), "{plain}");
    for key in ["pat_id", "inftemp_id", "pegadjust_id", "play_chooser"] {
        assert_eq!(plain[key], Value::Null, "{plain}");
    }

    let winpct_french = db.input_data("winpct", "winpct_french").await;
    let own_winpct = db.input_data("winpct", "winpct_mine").await;
    for (extra, expected) in [
        (json!({ "movegens_per_move": 2_639_999 }), vec!["inference_steer"]),
        (json!({ "inference_steer": { "enabled": true, "racks": 501 } }), vec!["inference_steer"]),
        (json!({ "inftemp_id": null }), vec!["inference_steer"]),
        (json!({ "use_inference": false }), vec!["inftemp_id", "inference_steer"]),
        (json!({ "use_inference": false, "inference_steer": null }), vec!["inftemp_id"]),
        (json!({ "inference_steer": { "enabled": true, "racks": 7 } }), vec!["inference_steer.racks"]),
        (json!({ "inference_steer": { "enabled": false, "racks": 500 } }), vec!["inference_steer.racks"]),
        (json!({ "pat_id": files.pat, "winpct_id": winpct_french }), vec!["winpct_id"]),
        (json!({ "pat_id": files.pat, "winpct_id": own_winpct }), vec!["winpct_id"]),
    ] {
        assert_eq!(admin.refused(&extra.to_string(), with(&base, extra.clone())).await, expected, "{extra}");
    }
    // Without PAT weights any win% model is allowed, as before.
    admin.created(with(&base, json!({ "name": "own-winpct", "winpct_id": own_winpct }))).await;
    // But not a table of another kind that an import once filed as one.
    let outcheck = db.input_data("winpct", "CSW24_outcheck").await;
    let (status, refused) = admin.post("/api/admin/player-configs", with(&base, json!({ "winpct_id": outcheck }))).await;
    assert_eq!((status, fields(&refused)), (StatusCode::BAD_REQUEST, vec!["winpct_id".to_string()]), "{refused}");
    assert!(said(&refused).contains("CSW24_outcheck is not a win% model"), "{refused}");

    let still = statically("still", &files);
    for (extra, field) in [
        (json!({ "pat_id": files.pat }), "pat_id"),
        (json!({ "pegadjust_id": files.pegadjust }), "pegadjust_id"),
        (json!({ "inference_steer": { "enabled": false } }), "num_plies"),
    ] {
        assert_eq!(admin.refused(&extra.to_string(), with(&still, extra.clone())).await, [field], "{extra}");
    }
    assert!(admin
        .refused("temperatures", with(&still, json!({ "inftemp_id": files.inftemp })))
        .await
        .contains(&"inftemp_id".to_string()));
}

/// A-ADMIN-38: a job plays these players only as MAGPIE can: on 0.3.0 or
/// later, at its creation and when its floor changes; PlayChooser with
/// `igp`; one opening book and, across two lexicons, not one file of PAT
/// weights; PAT weights with the win% table of the job's distribution; and
/// games and pairs jobs alone.
#[tokio::test]
async fn a_job_with_these_players_is_one_magpie_can_play() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = csw(&db).await;
    let chooses = admin.created(chooser("chooses", &files)).await;
    let steers = admin.created(steered("steers", &files)).await;
    let tabled = {
        let body = json!({ "name": "tabled", "inference_steer": null, "inftemp_id": null, "pegadjust_id": files.pegadjust });
        admin.created(with(&steered("", &files), body)).await
    };
    let plain = admin.created(statically("plain", &files)).await;

    for (player, needle) in [
        (&chooses, "chooses's PlayChooser and PAT weights and inference temperatures and pre-endgame adjustments"),
        (&steers, "steers's steered inference and inference temperatures"),
        (&tabled, "tabled's pre-endgame adjustments"),
    ] {
        for floor in [json!("0.2.0"), json!(null)] {
            let body = with(&games_between(&files, player, &plain), json!({ "min_magpie_version": floor }));
            let (status, refused) = admin.post("/api/admin/jobs", body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
            assert_eq!(fields(&refused), ["min_magpie_version"], "{refused}");
            let why = said(&refused);
            assert!(why.contains(needle) && why.contains("0.3.0"), "{why}");
        }
    }

    let (status, refused) = admin
        .post("/api/admin/jobs", with(&games_between(&files, &chooses, &plain), json!({ "threading_mode": "pgp" })))
        .await;
    assert_eq!((status, fields(&refused)), (StatusCode::BAD_REQUEST, vec!["threading_mode".to_string()]), "{refused}");
    let (status, created) = admin
        .post("/api/admin/jobs", with(&games_between(&files, &steers, &plain), json!({ "threading_mode": "pgp" })))
        .await;
    assert_eq!(status, StatusCode::CREATED, "only PlayChooser needs igp: {created}");

    // Its floor cannot go below what its player needs.
    let (status, created) = admin.post("/api/admin/jobs", games_between(&files, &chooses, &steers)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let job = created["jobs"][0]["id"].as_str().unwrap().to_string();
    let floor = |version: &str| {
        let body = json!({ "min_magpie_version": version });
        send(&admin.app, patch_json(&format!("/api/admin/jobs/{job}/min-magpie-version"), &admin.refs(), body))
    };
    let (status, refused) = floor("0.2.0").await;
    assert_eq!((status, fields(&refused)), (StatusCode::BAD_REQUEST, vec!["min_magpie_version".to_string()]), "{refused}");
    let (status, raised) = floor("0.3.1").await;
    assert_eq!(status, StatusCode::OK, "{raised}");

    // Its public settings name what each player has.
    let (_, config) = admin.get(&format!("/api/jobs/{job}/config")).await;
    let named = |name: &str| config["players"].as_array().unwrap().iter().find(|p| p["name"] == name).unwrap().clone();
    let shown = named("chooses");
    assert_eq!(shown["play_chooser"], json!({ "book": "CSW24" }), "{shown}");
    assert_eq!(
        [&shown["pat"], &shown["inference_temperatures"], &shown["peg_adjust"]],
        [&json!("CSW24"), &json!("CSW24_inftemp"), &json!("CSW24_pegadjust")],
        "{shown}"
    );
    assert_eq!(named("steers")["inference_steer"]["racks"], json!(500), "{config}");

    // PAT weights: one file for two lexicons, or beside another distribution's
    // win% table (as a config edited in the database could have).
    let nwl = Files { kwg: db.input_data("kwg", "NWL23").await, ..files };
    let shares_pat = admin.created(chooser("shares-pat", &nwl)).await;
    let (status, refused) = admin.post("/api/admin/jobs", games_between(&files, &chooses, &shares_pat)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(said(&refused).contains("the same PAT weights"), "{refused}");
    let french = db.input_data("winpct", "winpct_french").await;
    sqlx::query("UPDATE player_configs SET winpct_id = $1 WHERE name IN ('shares-pat', 'plain-sim')")
        .bind(french)
        .execute(&db.pool)
        .await
        .unwrap();
    let (status, refused) = admin.post("/api/admin/jobs", games_between(&files, &shares_pat, &plain)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(said(&refused).contains("winpct_english"), "{refused}");

    // One book for the run: PlayChooser's and a pinned one.
    let booked = admin.created(with(&statically("booked", &files), json!({ "opening_book": true }))).await;
    let (status, created) = admin.post("/api/admin/jobs", games_between(&files, &chooses, &booked)).await;
    assert_eq!(status, StatusCode::CREATED, "the same book: {created}");
    sqlx::query("UPDATE player_configs SET play_chooser = '{\"book\": \"NWL23\"}' WHERE name = 'chooses'")
        .execute(&db.pool)
        .await
        .unwrap();
    let (status, refused) = admin.post("/api/admin/jobs", games_between(&files, &chooses, &booked)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(said(&refused).contains("one book at a time"), "{refused}");

    for player in [&chooses, &steers, &tabled] {
        for job_type in [
            json!({ "job_type": "opening_rack" }),
            json!({ "job_type": "leave_generation", "num_iterations": 10, "target_rack_counts": [10], "racks_per_task": 10 }),
        ] {
            let body = json!({
                "variant": "classic", "letterdist_id": files.letterdist, "layout_id": files.layout,
                "player_config_id": player["id"], "min_magpie_version": "0.3.0",
            });
            let (status, refused) = admin.post("/api/admin/jobs", with(&body, job_type.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{job_type}: {refused}");
            assert_eq!(fields(&refused), ["player_config_id"], "{job_type}: {refused}");
            assert!(said(&refused).contains("only games and game-pairs jobs do"), "{job_type}: {refused}");
        }
    }
}

/// A-ADMIN-39: a static opening that covers a game's first turn is refused with
/// PlayChooser's opening book, which it would leave unused; one the full bag
/// never reaches is not, nor is a book pinned for another kind of player.
#[tokio::test]
async fn a_static_opening_is_not_given_a_book_it_would_leave_unused() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = csw(&db).await;
    // An English bag's 100 tiles, 86 of them left on the first turn.
    sqlx::query("UPDATE input_data SET content = replace(convert_from(content, 'UTF8'), 'A,a,3,', 'A,a,90,')::bytea WHERE id = $1")
        .bind(files.letterdist)
        .execute(&db.pool)
        .await
        .unwrap();
    let chooses = admin.created(chooser("chooses", &files)).await;
    let unbooked = admin.created(with(&chooser("unbooked", &files), json!({ "play_chooser": { "book": null } }))).await;
    let booked = admin.created(with(&statically("booked", &files), json!({ "opening_book": true }))).await;
    let plain = admin.created(statically("plain", &files)).await;

    for (p1, p2, static_bag, allowed) in [
        (&chooses, &plain, 20, false),
        (&plain, &chooses, 85, false),
        (&chooses, &plain, 86, true),
        (&chooses, &plain, 0, true),
        (&unbooked, &plain, 20, true),
        (&booked, &plain, 20, true),
    ] {
        let case = format!("{} against {}, static until {static_bag}", p1["name"], p2["name"]);
        let body = with(&games_between(&files, p1, p2), json!({ "autoplay_static_bag": static_bag }));
        let (status, answer) = admin.post("/api/admin/jobs", body).await;
        if allowed {
            assert_eq!(status, StatusCode::CREATED, "{case}: {answer}");
            continue;
        }
        assert_eq!(status, StatusCode::BAD_REQUEST, "{case}: {answer}");
        assert_eq!(fields(&answer), ["autoplay_static_bag"], "{case}: {answer}");
        assert!(said(&answer).contains("chooses opens with PlayChooser's CSW24 opening book"), "{case}: {answer}");
    }
}

/// A-WORKER-32: a task carries each player's PlayChooser, steering and tables
/// by name, and pins each table's bytes once with a place to fetch them; the
/// book is not pinned. The request has the keys of the committed fixture,
/// player by player. A job without any of it sends none of the five keys.
#[tokio::test]
async fn a_task_carries_the_players_settings_and_pins_their_tables() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = csw(&db).await;
    // As an import leaves them, their bytes in the object store.
    sqlx::query("UPDATE input_data SET object_key = 'inputs/' || sha256").execute(&db.pool).await.unwrap();
    let chooses = admin.created(chooser("chooses", &files)).await;
    let steers = admin.created(steered("steers", &files)).await;
    let (status, created) = admin.post("/api/admin/jobs", games_between(&files, &chooses, &steers)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let job = created["jobs"][0]["id"].as_str().unwrap().to_string();
    let allocate_to = |job: String| {
        send(&admin.app, put_json(
            "/api/admin/jobs/allocations",
            &admin.refs(),
            json!({ "allocations": [{ "job_id": job, "allocation": 50 }] }),
        ))
    };
    let (status, body) = allocate_to(job.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // An older build is not offered it.
    let (_, older) = send(&admin.app, post_json("/api/worker/task", &[], claim_body("0.2.0", &[]))).await;
    assert!(older.get("task_request").is_none(), "{older}");

    let (assignment, _) = first_claim(&admin.app).await;
    let request = &assignment["task_request"];
    let fixture: Value =
        serde_json::from_str(include_str!("../../contract-fixtures/assignment-games-play-chooser.json")).unwrap();
    let keys = |v: &Value| -> Vec<String> { v.as_object().unwrap().keys().cloned().collect() };
    let seat = |name: &str| {
        ["player1", "player2"]
            .iter()
            .map(|seat| &request[*seat])
            .find(|p| p["name"].as_str().unwrap().starts_with(name))
            .unwrap()
    };
    for (player, fixed) in [(seat("chooses"), "player1"), (seat("steers"), "player2")] {
        let fixed = &fixture["task_request"][fixed];
        assert_eq!(keys(player), keys(fixed), "{player}");
        for key in ["play_chooser", "inference_steer", "pat", "inference_temperatures", "peg_adjust",
                    "win_pct_model", "use_inference", "num_plies", "endgame_plies", "peg_max_bag"] {
            assert_eq!(player.get(key), fixed.get(key), "{key}");
        }
    }
    assert_eq!(keys(request), keys(&fixture["task_request"]));

    let pinned: Vec<(String, String)> = assignment["expected_data"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            let source = format!("/api/worker/input?sha256={}", f["sha256"].as_str().unwrap());
            assert_eq!(f["sources"], json!([source]), "{f}");
            (f["role"].as_str().unwrap().into(), f["name"].as_str().unwrap().into())
        })
        .collect();
    let expected: Vec<(String, String)> = fixture["expected_data"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["role"].as_str().unwrap().into(), f["name"].as_str().unwrap().into()))
        .collect();
    assert_eq!(pinned, expected);

    // Two ordinary players, one a simmer that infers.
    let plain = admin.created(statically("plain", &files)).await;
    let infers = with(&steered("infers", &files), json!({ "inference_steer": null, "inftemp_id": null }));
    let infers = admin.created(infers).await;
    let body = with(&games_between(&files, &plain, &infers), json!({ "min_magpie_version": null }));
    let (status, created) = admin.post("/api/admin/jobs", body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    sqlx::query("UPDATE jobs SET status = 'inactive', allocation = 0").execute(&db.pool).await.unwrap();
    let (status, body) = allocate_to(created["jobs"][0]["id"].as_str().unwrap().to_string()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (assignment, _) = first_claim(&admin.app).await;
    let ordinary: Value =
        serde_json::from_str(include_str!("../../contract-fixtures/assignment-games.json")).unwrap();
    for seat in ["player1", "player2"] {
        assert_eq!(keys(&assignment["task_request"][seat]), keys(&ordinary["task_request"][seat]), "{assignment}");
    }
}

/// I-INPUT-11: a table a player reads is pinned as its lexicon is: counted by
/// the list, and not deleted while a player has it.
#[tokio::test]
async fn a_table_a_player_reads_is_not_deleted() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = csw(&db).await;
    let player = admin.created(chooser("chooses", &files)).await;
    let tables = [files.pat, files.inftemp, files.pegadjust];
    let (_, list) = admin.get("/api/admin/input-data").await;
    for id in tables {
        let row = list.as_array().unwrap().iter().find(|row| row["id"] == json!(id)).unwrap();
        assert_eq!(row["references"], json!(1), "{row}");
        let (status, body) = admin.delete(&format!("/api/admin/input-data/{id}")).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
    }
    let (status, body) =
        admin.delete(&format!("/api/admin/player-configs/{}", player["id"].as_str().unwrap())).await;
    assert!(status.is_success(), "{body}");
    for id in tables {
        let (status, body) = admin.delete(&format!("/api/admin/input-data/{id}")).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
}

// --- Results -----------------------------------------------------------------

/// A-WORKER-33: an inference that weighed racks by temperature states each
/// leave's share, which is kept with the position, read back and exported;
/// the draws beside it are in any order. Shares out of order, on some leaves
/// only, or past 1 in all are refused. A PlayChooser player's simulated,
/// solved and static turns are all accepted, whatever its row says of plies.
#[tokio::test]
async fn a_leaves_share_is_kept_and_exported() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = csw(&db).await;
    let chooses = admin.created(chooser("chooses", &files)).await;
    let steers = admin.created(steered("steers", &files)).await;
    let body = with(&games_between(&files, &chooses, &steers), json!({ "capture_positions": true }));
    let (status, created) = admin.post("/api/admin/jobs", body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let job = created["jobs"][0]["id"].as_str().unwrap().to_string();
    let (status, body) = send(&admin.app, put_json(
        "/api/admin/jobs/allocations",
        &admin.refs(),
        json!({ "allocations": [{ "job_id": job, "allocation": 50 }] }),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let simmed = |player: i64, leaves: Value| {
        let mut position = turn(0, 3, 0, 1);
        position["player"] = json!(player);
        position["analysis"] = json!("sim");
        position["moves"] = json!([{
            "move": "8D M1", "score": 99, "equity": 99.0, "iterations": 40, "win_percentage": 61.5,
            "blended_utility": 0.6,
            "plies": [{ "ply": 0, "bingo_percentage": 12.5, "average_score": 31.25 }],
        }]);
        position["inference"] =
            json!({ "num_leaves": 40, "total_draws": 900, "average_equity": 12.5, "leaves": leaves });
        position
    };
    let first = |game: i32| turn(game, 0, 3, 1);
    let leaf = |leave: &str, draws: i64, share: Value| json!({ "leave": leave, "draws": draws, "equity": 1.5, "share": share });
    let partly = {
        let mut leaves = json!([leaf("ABC", 5, json!(0.5)), leaf("AAB", 4, json!(0.25))]);
        leaves[1].as_object_mut().unwrap().remove("share");
        leaves
    };
    for (why, leaves) in [
        ("rising shares", json!([leaf("ABC", 5, json!(0.2)), leaf("AAB", 4, json!(0.3))])),
        ("more than 1 in all", json!([leaf("ABC", 5, json!(0.7)), leaf("AAB", 4, json!(0.4))])),
        ("a negative share", json!([leaf("ABC", 5, json!(0.7)), leaf("AAB", 4, json!(-0.1))])),
        ("a share on some leaves only", partly),
    ] {
        let (status, body, _) =
            submit(&admin.app, games_result(2, 1), json!([first(0), simmed(1, leaves), first(1)])).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}: {body}");
    }

    let leaves = json!([leaf("AAB", 4, json!(0.62)), leaf("ABC", 90, json!(0.3)), leaf("BCD", 7, json!(0.0001))]);
    let mut solved = turn(1, 9, 0, 1);
    solved["player"] = json!(1);
    solved["analysis"] = json!("endgame");
    solved["num_moves"] = json!(1);
    solved["moves"] = json!([{ "move": "8D M1", "score": 99, "equity": 0.0, "mean_spread": 21.0, "fidelity_plies": 4 }]);
    // A pre-endgame play it ranked on who wins alone, without a spread.
    let mut pre_endgame = turn(1, 8, 0, 1);
    pre_endgame["player"] = json!(1);
    pre_endgame["analysis"] = json!("peg");
    pre_endgame["num_moves"] = json!(1);
    pre_endgame["moves"] =
        json!([{ "move": "8D M1", "score": 99, "equity": 0.0, "win_percentage": 100.0, "fidelity_plies": 2 }]);
    let positions = json!([first(0), simmed(1, leaves.clone()), first(1), pre_endgame, solved]);
    let (status, body, _) = submit(&admin.app, games_result(2, 1), positions).await;
    assert_eq!((status, &body), (StatusCode::OK, &json!({ "accepted": true })));

    let (status, page) = admin.get(&format!("/api/jobs/{job}/positions?rack=AABCDE%3F")).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let kept = page["items"].as_array().unwrap().iter().find(|p| p["turn_number"] == 3).unwrap();
    assert_eq!(kept["inference"]["leaves"], leaves, "{kept}");
    let kept = page["items"].as_array().unwrap().iter().find(|p| p["turn_number"] == 8).unwrap();
    assert_eq!((&kept["moves"][0]["mean_spread"], &kept["moves"][0]["fidelity_plies"]), (&Value::Null, &json!(2)), "{kept}");

    let (status, exported) = admin.get(&format!("/api/admin/jobs/{job}/results/stream?positions=true")).await;
    assert_eq!(status, StatusCode::OK, "{exported}");
    let line = exported
        .as_str()
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|p| p["turn_number"] == 3)
        .unwrap();
    assert_eq!(line["inference"]["leaves"], leaves, "{line}");
}

// --- Stepping through a game -------------------------------------------------

/// A capturing job of `kind` between two static players, its config row
/// written directly.
async fn capturing_job(db: &TestDb, kind: &str) -> Uuid {
    if kind == "games" {
        let job = db.games_job(3).await;
        sqlx::query("UPDATE job_game_config SET capture_positions = true WHERE job_id = $1")
            .bind(job)
            .execute(&db.pool)
            .await
            .unwrap();
        // The games below state more moves than the ten a job keeps by default.
        sqlx::query("UPDATE player_configs SET num_plays_recorded = 20").execute(&db.pool).await.unwrap();
        return job;
    }
    let admin = db.user(&format!("admin{}", Uuid::new_v4().simple()), true).await;
    let p1 = db.static_player(&format!("p1{}", Uuid::new_v4().simple()), admin).await;
    let p2 = db.static_player(&format!("p2{}", Uuid::new_v4().simple()), admin).await;
    let job = db.bare_job("game_pairs", admin).await;
    sqlx::query(
        "INSERT INTO job_game_pair_config
             (job_id, player1_config_id, player2_config_id, pairs_per_batch, min_pairs, max_pairs,
              capture_positions)
         VALUES ($1, $2, $3, 2, 1000000, 1000000, TRUE)",
    )
    .bind(job)
    .bind(p1)
    .bind(p2)
    .execute(&db.pool)
    .await
    .unwrap();
    job
}

/// The games of a reply as `(game_index, [turn_number])`.
fn turns(games: &Value) -> Vec<(i64, Vec<i64>)> {
    games["games"]
        .as_array()
        .unwrap_or_else(|| panic!("no games in {games}"))
        .iter()
        .map(|game| {
            let turns = game["positions"].as_array().unwrap().iter();
            (game["game_index"].as_i64().unwrap(), turns.map(|p| p["turn_number"].as_i64().unwrap()).collect())
        })
        .collect()
}

/// A-PUBLIC-4i: a saved game is every position kept of it, in turn order, in
/// one reply anyone may read -- up to fifteen ranked moves a turn, and the
/// move played whatever its rank. A game nothing was saved of, a task of
/// another job and an unknown job are `404`; a job that plays no games is
/// `400`.
#[tokio::test]
async fn a_saved_game_is_all_its_turns_in_order() {
    let db = TestDb::new().await;
    let app = birdtest::app(db.state().await);
    let job = capturing_job(&db, "games").await;
    // Out of order, with a move of rank 18 played on game 1's turn 2, whose
    // first position is not its first move, as after an opening book.
    let positions = json!([
        turn(1, 2, 20, 18), turn(0, 1, 3, 1), turn(1, 1, 20, 1), turn(0, 0, 3, 2), turn(2, 0, 3, 1),
    ]);
    let (status, body, assignment) = submit(&app, games_result(3, 1), positions).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let task: Uuid = sqlx::query_scalar("SELECT task_id FROM task_claims WHERE claim_token = $1")
        .bind(Uuid::parse_str(assignment["claim_token"].as_str().unwrap()).unwrap())
        .fetch_one(&db.pool)
        .await
        .unwrap();

    let path = |job: Uuid, task: Uuid, game: i32| format!("/api/jobs/{job}/games/{task}/{game}");
    let (status, game) = send(&app, get_request(&path(job, task, 0), &[])).await;
    assert_eq!(status, StatusCode::OK, "{game}");
    assert_eq!(game["task_id"], json!(task));
    assert_eq!(turns(&game), [(0, vec![0, 1])], "{game}");
    let (_, game) = send(&app, get_request(&path(job, task, 1), &[])).await;
    assert_eq!(turns(&game), [(1, vec![1, 2])], "{game}");
    let shown = &game["games"][0]["positions"];
    assert!(shown[0].get("partner").is_none(), "{game}");
    let ranks = |position: &Value| -> Vec<i64> {
        position["moves"].as_array().unwrap().iter().map(|m| m["rank"].as_i64().unwrap()).collect()
    };
    assert_eq!(ranks(&shown[0]), (1..=15).collect::<Vec<_>>());
    assert_eq!(ranks(&shown[1]), (1..=15).chain([18]).collect::<Vec<_>>(), "the move played too");
    assert_eq!(shown[1]["played_move"], "8D M18");
    // A turn is what the search shows of it, but for the cap.
    let (_, page) = send(&app, get_request(&format!("/api/jobs/{job}/positions?rack=AABCDE%3F&per_page=20"), &[])).await;
    let (_, short) = send(&app, get_request(&path(job, task, 0), &[])).await;
    let found = page["items"].as_array().unwrap().iter().find(|p| p["position"] == "cgp-0-1").unwrap();
    assert_eq!(&short["games"][0]["positions"][1], found);

    let other = capturing_job(&db, "games").await;
    for missing in [path(job, task, 3), path(job, Uuid::new_v4(), 0), path(other, task, 0), path(Uuid::new_v4(), task, 0)] {
        let (status, body) = send(&app, get_request(&missing, &[])).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}: {body}");
    }
    let admin = db.user("leaver", true).await;
    let leaves = db.bare_job("leave_generation", admin).await;
    for path in [path(leaves, task, 0), format!("/api/jobs/{leaves}/games/random")] {
        let (status, body) = send(&app, get_request(&path, &[])).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
    }
}

/// A-PUBLIC-4j: of a pair, both games come back, the lower index first and
/// each with its own turns, whichever was asked for; a game nothing was saved
/// of is left out. A random game is one of those saved, every one of them
/// reachable, and `null` for a job that has saved none.
#[tokio::test]
async fn a_pairs_saved_games_come_together_and_a_random_game_is_any_of_them() {
    let db = TestDb::new().await;
    let app = birdtest::app(db.state().await);
    let job = capturing_job(&db, "game_pairs").await;
    let random = format!("/api/jobs/{job}/games/random");
    let (status, none) = send(&app, get_request(&random, &[])).await;
    assert_eq!((status, &none), (StatusCode::OK, &Value::Null));

    let mut result = games_result(4, 2);
    result["pentanomial"] = json!([0, 0, 2, 0, 0]);
    result["divergent_games"] = games_result(2, 1)["all_games"].clone();
    // The pair's games differ in length once they diverge.
    let positions = json!([
        turn(0, 0, 3, 1), turn(1, 0, 3, 1), turn(1, 1, 3, 1), turn(1, 2, 3, 1),
        turn(2, 0, 3, 1), turn(3, 0, 3, 1), turn(2, 1, 3, 1),
    ]);
    let (status, body, assignment) = submit(&app, result, positions).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let task: Uuid = sqlx::query_scalar("SELECT task_id FROM task_claims WHERE claim_token = $1")
        .bind(Uuid::parse_str(assignment["claim_token"].as_str().unwrap()).unwrap())
        .fetch_one(&db.pool)
        .await
        .unwrap();
    for game in [0, 1] {
        let (status, both) = send(&app, get_request(&format!("/api/jobs/{job}/games/{task}/{game}"), &[])).await;
        assert_eq!(status, StatusCode::OK, "{both}");
        assert_eq!(turns(&both), [(0, vec![0]), (1, vec![0, 1, 2])], "{both}");
    }

    let mut seen = std::collections::HashSet::new();
    for _ in 0..40 {
        let (status, drawn) = send(&app, get_request(&random, &[])).await;
        assert_eq!(status, StatusCode::OK, "{drawn}");
        assert_eq!(drawn["task_id"], json!(task), "{drawn}");
        seen.insert(turns(&drawn)[0].0);
    }
    assert_eq!(seen, [0, 2].into(), "both pairs drawn");

    sqlx::query("DELETE FROM position_analysis_records WHERE job_id = $1 AND game_index = 2")
        .bind(job)
        .execute(&db.pool)
        .await
        .unwrap();
    let (_, one) = send(&app, get_request(&format!("/api/jobs/{job}/games/{task}/2"), &[])).await;
    assert_eq!(turns(&one), [(3, vec![0])], "the partner alone: {one}");
}

// --- Migration 0008 -----------------------------------------------------------

/// I-MIGRATE-1: 0008 on a database from before it. The two kinds of table the
/// importer had filed as win% models get roles of their own, but for one a
/// player names as its win% model; staged import rows do too; every simmer's
/// steering is off and a static player's unset; and the old image's writes
/// still pass the new constraints.
#[tokio::test]
async fn migration_0008_re_files_the_tables_and_keeps_every_player() {
    let db = TestDb::new().await;
    let migrator = sqlx::migrate!("./migrations");
    db.pool.execute("DROP SCHEMA public CASCADE; CREATE SCHEMA public").await.unwrap();
    for migration in migrator.iter().filter(|m| m.version < 8) {
        db.pool.execute(&*migration.sql).await.unwrap_or_else(|e| panic!("{}: {e}", migration.version));
    }

    // As the old importer wrote them; `input_data` writes `strategy/<name>.csv`.
    let mut csv = std::collections::HashMap::new();
    for name in ["winpct_english", "CSW24_inftemp", "CSW24_pegadjust", "NWL23_inftemp", "inftemp"] {
        csv.insert(name, db.input_data("winpct", name).await);
    }
    let root = db.user("root", true).await;
    let still = db.static_player("still", root).await;
    let sims = db.sim_player("sims", root).await;
    let odd = db.sim_player("odd", root).await;
    sqlx::query("UPDATE player_configs SET winpct_id = $2 WHERE id = $1")
        .bind(odd)
        .bind(csv["NWL23_inftemp"])
        .execute(&db.pool)
        .await
        .unwrap();
    let import: Uuid = sqlx::query_scalar(
        "INSERT INTO input_data_imports (tarball_date, commit_sha) VALUES ('20260925', 'abc') RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    for name in ["FRA24_inftemp", "FRA24_pegadjust", "winpct_french"] {
        sqlx::query(
            "INSERT INTO input_data_import_rows (import_id, path, role, name, sha256, bytes, disposition)
             VALUES ($1, 'strategy/' || $2 || '.csv', 'winpct', $2, repeat('a', 64), 1, 'new')",
        )
        .bind(import)
        .bind(name)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    let eighth = migrator.iter().find(|m| m.version == 8).unwrap();
    let mut tx = db.pool.begin().await.unwrap();
    (&mut *tx).execute(&*eighth.sql).await.unwrap();
    tx.commit().await.unwrap();

    let roles: Vec<(String, String)> =
        sqlx::query_as("SELECT name, role FROM input_data WHERE path LIKE 'strategy/%' AND name NOT LIKE 'winpct%' ORDER BY name")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    let roles: Vec<(&str, &str)> = roles.iter().map(|(n, r)| (n.as_str(), r.as_str())).collect();
    let mut expected = [
        ("CSW24_inftemp", "inftemp"), ("CSW24_pegadjust", "pegadjust"), ("NWL23_inftemp", "winpct"), ("inftemp", "winpct"),
    ];
    let mut roles = roles;
    roles.sort();
    expected.sort();
    assert_eq!(roles, expected);
    let staged: Vec<(String, String)> =
        sqlx::query_as("SELECT name, role FROM input_data_import_rows ORDER BY role").fetch_all(&db.pool).await.unwrap();
    let staged: Vec<(&str, &str)> = staged.iter().map(|(n, r)| (n.as_str(), r.as_str())).collect();
    assert_eq!(staged, [("FRA24_inftemp", "inftemp"), ("FRA24_pegadjust", "pegadjust"), ("winpct_french", "winpct")]);

    let steer = |player: Uuid| {
        sqlx::query_scalar::<_, Option<Value>>("SELECT inference_steer FROM player_configs WHERE id = $1")
            .bind(player)
            .fetch_one(&db.pool)
    };
    assert_eq!(steer(still).await.unwrap(), None);
    for simmer in [sims, odd] {
        assert_eq!(steer(simmer).await.unwrap(), Some(json!({ "enabled": false })));
    }

    // What the previous image writes after a rollback: no new column.
    db.sim_player("later-sim", root).await;
    db.static_player("later-static", root).await;
    db.input_data("winpct", "BRI24_inftemp").await;
}

/// I-MIGRATE-2: the schema keeps the three kinds of player apart, whatever wrote
/// the row.
#[tokio::test]
async fn the_schema_holds_the_three_kinds_of_player_apart() {
    let db = TestDb::new().await;
    let admin = Admin::new(&db).await;
    let files = csw(&db).await;
    admin.created(chooser("chooses", &files)).await;
    admin.created(steered("steers", &files)).await;
    admin.created(statically("still", &files)).await;
    for (name, set) in [
        ("chooses", "movegens_per_move = NULL"),
        ("chooses", "winpct_id = NULL"),
        ("chooses", "max_iterations = 100"),
        ("chooses", "num_plies = 2"),
        ("chooses", "endgame_plies = 4"),
        ("chooses", "play_chooser = NULL"),
        ("chooses", "play_chooser = '{}'"),
        ("chooses", "play_chooser = '{\"book\": 1}'"),
        ("chooses", "inference_steer = '{\"enabled\": false}'"),
        ("steers", "inftemp_id = NULL"),
        ("steers", "use_inference = false"),
        ("steers", "inference_steer = '{\"enabled\": true}'"),
        ("steers", "inference_steer = '{}'"),
        ("still", "play_chooser = '{\"book\": null}'"),
        ("still", "pat_id = (SELECT id FROM input_data WHERE role = 'pat')"),
        ("still", "inference_steer = '{\"enabled\": false}'"),
    ] {
        let refused = sqlx::query(&format!("UPDATE player_configs SET {set} WHERE name = $1"))
            .bind(name)
            .execute(&db.pool)
            .await;
        let err = refused.expect_err(&format!("{name}: {set}")).to_string();
        assert!(err.contains("player_configs_"), "{name}: {set}: {err}");
    }
}
