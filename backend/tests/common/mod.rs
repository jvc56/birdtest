//! The tier-2/3 harness TESTING.md specifies: a real Postgres, one database per
//! test cloned from a pre-migrated template, and builders that write SQL
//! directly and validate nothing.
//!
//! `TEST_DATABASE_URL` must name a database on a server where the test role
//! may create databases, e.g.
//! `postgres://birdtest:birdtest@localhost:5433/birdtest` against the compose
//! stack. A test that cannot find it fails; it does not skip.

#![allow(dead_code)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use birdtest::config::{Config, MailBackend};
use birdtest::state::AppState;
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection, PgPool};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;

/// The migrations, used only to *name* the template database. The template
/// itself is built by `db::migrate`, which applies them properly; this is what
/// makes an edit to any of them produce a fresh template rather than a stale
/// one.
const MIGRATIONS: [&str; 7] = [
    include_str!("../../migrations/0001_initial.sql"),
    include_str!("../../migrations/0002_best_attempt_tables.sql"),
    include_str!("../../migrations/0003_opening_rack_narrowing.sql"),
    include_str!("../../migrations/0005_rollout_search.sql"),
    include_str!("../../migrations/0006_opening_book.sql"),
    include_str!("../../migrations/0007_job_archives.sql"),
    include_str!("../../migrations/0008_play_chooser.sql"),
];
const TESTDIST: &[u8] = include_bytes!("../../src/jobs/testdata/testdist.csv");

fn server_url() -> String {
    std::env::var("TEST_DATABASE_URL").expect(
        "TEST_DATABASE_URL is required for integration tests (see TESTING.md, tier 2), e.g. \
         postgres://birdtest:birdtest@localhost:5433/birdtest",
    )
}

/// `url` with its database path replaced by `database`.
fn with_database(url: &str, database: &str) -> String {
    let (base, query) = match url.split_once('?') {
        Some((base, query)) => (base, format!("?{query}")),
        None => (url, String::new()),
    };
    let authority_end = base.find("://").map(|i| i + 3).unwrap_or(0);
    let path_start = base[authority_end..]
        .find('/')
        .map(|i| i + authority_end)
        .expect("TEST_DATABASE_URL must name a database, e.g. .../birdtest");
    format!("{}/{database}{query}", &base[..path_start])
}

/// Named after the migrations' content, so an edited migration gets a fresh
/// template rather than a stale one, and two concurrent `cargo test` processes
/// on the same schema share one.
fn template_name() -> String {
    let mut hasher = Sha256::new();
    for migration in MIGRATIONS {
        hasher.update(migration.as_bytes());
    }
    let digest = hex::encode(hasher.finalize());
    format!("birdtest_tpl_{}", &digest[..16])
}

async fn ensure_template() {
    static READY: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    READY
        .get_or_init(|| async {
            let url = server_url();
            let name = template_name();
            let mut admin = PgConnection::connect(&url).await.expect("connect TEST_DATABASE_URL");
            // Serializes template creation across processes as well as threads.
            sqlx::query("SELECT pg_advisory_lock(815_274_001)")
                .execute(&mut admin)
                .await
                .unwrap();
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
                    .bind(&name)
                    .fetch_one(&mut admin)
                    .await
                    .unwrap();
            if !exists {
                let building = format!("{name}_building");
                sqlx::query(&format!("DROP DATABASE IF EXISTS {building} WITH (FORCE)"))
                    .execute(&mut admin)
                    .await
                    .unwrap();
                sqlx::query(&format!("CREATE DATABASE {building}"))
                    .execute(&mut admin)
                    .await
                    .unwrap();
                {
                    // Nothing may hold a connection to a template while it is
                    // cloned, so this pool is closed before the rename.
                    let pool = PgPool::connect(&with_database(&url, &building)).await.unwrap();
                    birdtest::db::migrate(&pool).await.expect("migrate template");
                    pool.close().await;
                }
                sqlx::query(&format!("ALTER DATABASE {building} RENAME TO {name}"))
                    .execute(&mut admin)
                    .await
                    .unwrap();
            }
            sqlx::query("SELECT pg_advisory_unlock(815_274_001)")
                .execute(&mut admin)
                .await
                .unwrap();
            admin.close().await.ok();
        })
        .await;
}

/// The builder versions a test's `AppState` reports, without running MAGPIE.
///
/// The real server reads these out of the binary at startup, which is right
/// there and wrong here: a tier-2 or tier-3 test asserts what the server does
/// with a builder identity, not that a subprocess can be spawned. A test that
/// actually needs a build belongs in tier 6, where a real MAGPIE is a
/// precondition rather than an accident of the machine.
///
/// The versions are the ones `src/def/builder_defs.h` ships, so a fixture that
/// names `wmp-1` stays honest until someone bumps them -- at which point these
/// and the contract fixtures move together.
pub fn test_builders() -> birdtest::magpie::Builders {
    birdtest::magpie::Builders {
        magpie_version: "0.1.3".into(),
        build_target: "nehalem".into(),
        wmp_builder_version: 1,
        // What the pinned MAGPIE still prints; nothing reads it (the rack
        // info table is retired).
        rit_builder_version: Some(1),
        klv_builder_version: 1,
        // What the pinned MAGPIE still prints; nothing reads it (the word
        // info table is retired).
        wit_builder_version: Some(1),
    }
}

/// Credentials are resolved lazily, on the first S3 call. Without these the
/// SDK walks the whole default chain -- including the EC2 instance metadata
/// endpoint, which is unroutable here and takes about a minute to give up on
/// -- so a test that touched the object store at all hung for that long
/// before failing.
fn aws_env() {
    for (key, value) in [
        // The compose MinIO's root credentials, which is what
        // `state_with_object_store` talks to; nothing else sends them.
        ("AWS_ACCESS_KEY_ID", "birdtest"),
        ("AWS_SECRET_ACCESS_KEY", "birdtestbirdtest"),
        ("AWS_REGION", "us-east-1"),
        ("AWS_EC2_METADATA_DISABLED", "true"),
    ] {
        if std::env::var_os(key).is_none() {
            std::env::set_var(key, value);
        }
    }
}

pub struct TestDb {
    pub pool: PgPool,
    pub url: String,
    name: String,
}

impl TestDb {
    pub async fn new() -> Self {
        ensure_template().await;
        let name = format!("birdtest_test_{}", Uuid::new_v4().simple());
        let server = server_url();
        let mut admin = PgConnection::connect(&server).await.unwrap();
        // Retried: Postgres refuses a clone while another session is briefly
        // attached to the template, which a concurrent clone can be.
        let mut attempts = 0;
        loop {
            match sqlx::query(&format!("CREATE DATABASE {name} TEMPLATE {}", template_name()))
                .execute(&mut admin)
                .await
            {
                Ok(_) => break,
                Err(err) if attempts < 20 => {
                    attempts += 1;
                    let _ = err;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(err) => panic!("could not clone the test template: {err}"),
            }
        }
        admin.close().await.ok();
        let url = with_database(&server, &name);
        let pool = PgPool::connect(&url).await.unwrap();
        TestDb { pool, url, name }
    }

    pub fn config(&self) -> Config {
        Config {
            database_url: self.url.clone(),
            bind_addr: "127.0.0.1:0".into(),
            session_signing_key: [7u8; 32],
            session_ttl: Duration::from_secs(3600),
            secure_cookies: false,
            dev_login: false,
            mail_backend: MailBackend::Console,
            mail_outbox_dir: None,
            mail_from: "test@birdtest.local".into(),
            public_url: "http://localhost".into(),
            heartbeat_timeout: Duration::from_secs(300),
            // Uncached: a test reads the stats a submission just changed.
            stats_cache: Duration::ZERO,
            contributors_cache: Duration::ZERO,
            s3_bucket: "birdtest-test".into(),
            // Nothing in these tests touches the object store; an unroutable
            // endpoint makes an accidental call fail fast rather than reach AWS.
            s3_endpoint: Some("http://127.0.0.1:9".into()),
            s3_public_endpoint: None,
            min_magpie_version: "0.1.2".into(),
            magpie_download_url: "https://example.invalid/magpie".into(),
            // A path that is not a binary. Nothing below tier 6 runs a
            // conversion, and a test that reached one should fail loudly
            // rather than pick up whatever MAGPIE happens to be installed on
            // the machine -- which is how a test starts depending on a build
            // nobody chose.
            magpie_bin: "/nonexistent/magpie".into(),
            magpie_threads: 1,
            magpie_data_repo: "example/data".into(),
            github_token: None,
            // Unreachable for the same reason as the object store above.
            github_api_url: "http://127.0.0.1:9".into(),
            github_raw_url: "http://127.0.0.1:9".into(),
            trusted_proxy_hops: 0,
            mail_max_per_second: 1,
            // An archive frees its rows without pausing between batches.
            archive_free_pause: Duration::ZERO,
            // Production's: a test's jobs are far smaller, so they free rack
            // by rack unless a test lowers it to reach the rebuild.
            archive_rebuild_min_records: 50_000,
            archive_rebuild_lock_wait: Duration::from_secs(20),
        }
    }

    pub async fn state(&self) -> AppState {
        self.state_with(self.config()).await
    }

    /// A state whose object store is real: a fresh bucket on the MinIO named
    /// by `TEST_S3_ENDPOINT`, emptied and removed when the returned
    /// `TestBucket` is dropped. For the tests that are *about* the object
    /// store -- an artifact's bytes, an input file's key -- and only those;
    /// everything else keeps the closed endpoint, so an accidental upload
    /// fails instead of passing silently.
    ///
    /// Like `TEST_DATABASE_URL`, a missing `TEST_S3_ENDPOINT` fails the test
    /// rather than skipping it. Against the compose stack:
    /// `TEST_S3_ENDPOINT=http://localhost:9000` (its MinIO's credentials are
    /// the defaults below).
    pub async fn state_with_object_store(&self) -> (AppState, TestBucket) {
        self.state_with_object_store_from(self.config()).await
    }

    /// [`Self::state_with_object_store`], from `cfg` rather than
    /// `config()`: for an object-store test that also needs a setting of its
    /// own.
    pub async fn state_with_object_store_from(&self, mut cfg: Config) -> (AppState, TestBucket) {
        let endpoint = std::env::var("TEST_S3_ENDPOINT").expect(
            "TEST_S3_ENDPOINT is required for object-store tests (see TESTING.md, tier 2), \
             e.g. http://localhost:9000 against the compose MinIO",
        );
        cfg.s3_endpoint = Some(endpoint.clone());
        cfg.s3_bucket = format!("bt-{}", &Uuid::new_v4().simple().to_string()[..20]);
        aws_env();
        let bucket = TestBucket::create(&endpoint, &cfg.s3_bucket).await;
        (self.state_with(cfg).await, bucket)
    }

    /// A state built from `cfg`, for a test that needs a setting `config()`
    /// does not have -- a mail outbox, a heartbeat timeout, a version floor.
    /// Start from `self.config()` and change what the test is about.
    pub async fn state_with(&self, cfg: Config) -> AppState {
        aws_env();
        let cfg = Arc::new(cfg);
        AppState {
            result_streams: std::sync::Arc::new(tokio::sync::Semaphore::new(
                birdtest::state::MAX_CONCURRENT_RESULT_STREAMS,
            )),
            pool: self.pool.clone(),
            // One pool in tests: a test reads what it just wrote, and the
            // separation is about connection budgets, not visibility.
            read_pool: self.pool.clone(),
            magpie: birdtest::magpie::Magpie::new(&cfg.magpie_bin, 1),
            builders: Arc::new(test_builders()),
            cfg: cfg.clone(),
            sse: birdtest::sse::SseBroadcaster::new(),
            finish_checks: Default::default(),
            derived_ready: Default::default(),
            templates: Default::default(),
            leave_merges: Default::default(),
            dispatch_holds: Default::default(),
            shutdown: Default::default(),
            // As a process that has been up for longer than the heartbeat
            // timeout, which is the state every reclamation test is about; the
            // grace a fresh process gives is tested by moving this.
            reclaim_from: std::time::Instant::now(),
            limits: birdtest::ratelimit::RateLimiters::new(),
            mailer: birdtest::email::Mailer::new(cfg.clone()).await,
            artifacts: birdtest::artifacts::ArtifactStore::new(cfg.clone()).await,
            http: reqwest::Client::new(),
        }
    }

    /// Marks every wordmap this job needs as built, with a made-up hash.
    ///
    /// A job whose derived files are not built is not dispatched, which is the
    /// whole point of `derived_data` — so a test that builds a job by hand has
    /// to satisfy that gate by hand too, exactly as it inserts the
    /// generation-0 artifact row by hand. The hash is arbitrary because
    /// nothing below tier 6 reproduces one: what these tests exercise is the
    /// gate and what the claim carries, not the build.
    ///
    /// Returns how many rows it wrote, so a test can assert a job needed what
    /// it expected to need.
    pub async fn derived_ready(&self, job: Uuid) -> usize {
        let builders = test_builders();
        let mut conn = self.pool.acquire().await.unwrap();
        let needs = birdtest::derived::needs_for_job(&mut conn, job).await.unwrap();
        for (i, need) in needs.iter().enumerate() {
            // What a build leaves: a row a claim queued (`pending`) is now
            // `built`, and one nothing queued exists, built.
            sqlx::query(
                "DELETE FROM derived_data
                 WHERE role = $1 AND name = $2 AND builder = $3 AND kwg_id = $4
                   AND klv_id IS NOT DISTINCT FROM $5 AND letterdist_id = $6",
            )
            .bind(&need.role)
            .bind(&need.name)
            .bind(builders.for_role(&need.role).unwrap())
            .bind(need.kwg_id)
            .bind(need.klv_id)
            .bind(need.letterdist_id)
            .execute(&mut *conn)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO derived_data
                     (role, name, builder, kwg_id, klv_id, letterdist_id,
                      state, sha256, bytes, build_target, built_at)
                 VALUES ($1,$2,$3,$4,$5,$6,'built',$7,1,$8,now())",
            )
            .bind(&need.role)
            .bind(&need.name)
            .bind(builders.for_role(&need.role).unwrap())
            .bind(need.kwg_id)
            .bind(need.klv_id)
            .bind(need.letterdist_id)
            .bind(format!("{i:064x}"))
            .bind(&builders.build_target)
            .execute(&mut *conn)
            .await
            .unwrap();
        }
        needs.len()
    }

    // --- builders: plain SQL, no validation --------------------------------

    pub async fn user(&self, username: &str, is_admin: bool) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO users (username, email, password_hash, email_confirmed_at, is_admin)
             VALUES ($1, $1 || '@example.invalid', 'x', now(), $2) RETURNING id",
        )
        .bind(username)
        .bind(is_admin)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    pub async fn input_data(&self, role: &str, name: &str) -> Uuid {
        let (path, content): (String, Option<&[u8]>) = match role {
            "letterdist" => (format!("letterdistributions/{name}.csv"), Some(TESTDIST)),
            // A real 15x15 layout: job creation refuses a board of any other size.
            "layout" => (
                format!("layouts/{name}.txt"),
                Some(include_bytes!("../../../fixtures/versions/20260101/layouts/standard15.txt").as_slice()),
            ),
            "kwg" => (format!("lexica/{name}.kwg"), None),
            "klv" => (format!("lexica/{name}.klv2"), None),
            _ => (format!("strategy/{name}.csv"), None),
        };
        sqlx::query_scalar(
            "INSERT INTO input_data (path, role, name, sha256, bytes, tarball_date, content)
             VALUES ($1, $2, $3, $4, 1, '20251004', $5) RETURNING id",
        )
        .bind(path)
        .bind(role)
        .bind(name)
        .bind(hex::encode(Sha256::digest(Uuid::new_v4().as_bytes())))
        .bind(content)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    pub async fn static_player(&self, name: &str, created_by: Uuid) -> Uuid {
        let kwg = self.input_data("kwg", &format!("NWL{name}")).await;
        let klv = self.input_data("klv", &format!("NWL{name}")).await;
        sqlx::query_scalar(
            "INSERT INTO player_configs
                 (name, recorder_type, sort_strategy, kwg_id, klv_id, num_plies, num_plays,
                  num_plies_recorded, num_plays_recorded, use_wordmap, use_rit,
                  use_wit, movegen_margin, created_by)
             VALUES ($1, 'best', 'equity', $2, $3, 0, 100, 2, 10, false, false, false, 5, $4)
             RETURNING id",
        )
        .bind(name)
        .bind(kwg)
        .bind(klv)
        .bind(created_by)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// A simulating player: [`Self::static_player`] made a 2-ply simmer, with
    /// every simulation setting the schema requires of one.
    pub async fn sim_player(&self, name: &str, created_by: Uuid) -> Uuid {
        let player = self.static_player(name, created_by).await;
        self.make_simmer(player, false).await;
        player
    }

    /// Makes `player` a 2-ply simmer, inferring or not.
    pub async fn make_simmer(&self, player: Uuid, use_inference: bool) {
        let winpct = self.input_data("winpct", &format!("winpct{player}")).await;
        sqlx::query(
            "UPDATE player_configs
             SET num_plies = 2, winpct_id = $2, max_iterations = 1000, stopping_pct = 99,
                 use_inference = $3, time_limit_secs = 0, min_play_iterations = 100,
                 threshold = 'none', sampling_rule = 'round_robin', inference_margin = 0,
                 utility_w_winpct = 1, utility_w_spread = 0, utility_spread_scale = 1,
                 sim_finish = false, lamc = jsonb_build_object('enabled', false), rlamc = jsonb_build_object('enabled', false)
             WHERE id = $1",
        )
        .bind(player)
        .bind(winpct)
        .bind(use_inference)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    /// Makes a games or pairs job's player 1 a simmer, for a test that submits
    /// simulated positions: a task whose players are all static cannot have
    /// produced one (`U-PLAUS-6`). Before the job's first claim, which reads
    /// its players into the template cache.
    pub async fn simulate_player1(&self, job: Uuid, use_inference: bool) {
        let player: Uuid = sqlx::query_scalar(
            "SELECT player1_config_id FROM job_game_config WHERE job_id = $1
             UNION ALL
             SELECT player1_config_id FROM job_game_pair_config WHERE job_id = $1",
        )
        .bind(job)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        self.make_simmer(player, use_inference).await;
    }

    /// A leave job's player on `kwg`: static, sorting on equity, as job
    /// creation requires. Its leaves are a row of their own,
    /// which the job must never pin -- leave generation plays the server's KLV.
    pub async fn leave_player(&self, kwg: Uuid, use_wordmap: bool, created_by: Uuid) -> Uuid {
        let name = format!("leave{}", Uuid::new_v4().simple());
        let klv = self.input_data("klv", &name).await;
        sqlx::query_scalar(
            "INSERT INTO player_configs
                 (name, recorder_type, sort_strategy, kwg_id, klv_id, num_plies, num_plays,
                  num_plies_recorded, num_plays_recorded, use_wordmap, use_rit,
                  use_wit, movegen_margin, created_by)
             VALUES ($1, 'best', 'equity', $2, $3, 0, 100, 2, 10, $4, false, false, 5, $5)
             RETURNING id",
        )
        .bind(name)
        .bind(kwg)
        .bind(klv)
        .bind(use_wordmap)
        .bind(created_by)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// An active `games` job at 50% allocation, with its config row. It runs
    /// the match test at the schema's default confidence, which the stats and finish tests read;
    /// at a floor and cap of a million games it never decides anything else.
    pub async fn games_job(&self, games_per_batch: i32) -> Uuid {
        let admin = self.user(&format!("admin{}", Uuid::new_v4().simple()), true).await;
        let p1 = self.static_player(&format!("p1{}", Uuid::new_v4().simple()), admin).await;
        let p2 = self.static_player(&format!("p2{}", Uuid::new_v4().simple()), admin).await;
        let job = self.bare_job("games", admin).await;
        sqlx::query(
            "INSERT INTO job_game_config
                 (job_id, player1_config_id, player2_config_id, games_per_batch, test_enabled,
                  min_games, max_games)
             VALUES ($1, $2, $3, $4, TRUE, 1000000, 1000000)",
        )
        .bind(job)
        .bind(p1)
        .bind(p2)
        .bind(games_per_batch)
        .execute(&self.pool)
        .await
        .unwrap();
        job
    }

    /// A `jobs` row and nothing else: active, allocation 50, floor 0.1.0.
    pub async fn bare_job(&self, job_type: &str, created_by: Uuid) -> Uuid {
        let ld = self.input_data("letterdist", "english").await;
        let layout = self.input_data("layout", "standard15").await;
        sqlx::query_scalar(
            "INSERT INTO jobs (job_type, allocation, status, created_by,
                               variant, letterdist_id, layout_id, bingo_bonus, sim_cutoff)
             VALUES ($1::job_type, 50, 'active', $2, 'classic', $3, $4, 50, 0.005)
             RETURNING id",
        )
        .bind(job_type)
        .bind(created_by)
        .bind(ld)
        .bind(layout)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let name = self.name.clone();
        let server = server_url();
        // Drop cannot await, and the test's runtime may already be gone, so
        // the database is dropped from a thread with its own runtime. FORCE
        // ends the pool's connections rather than waiting on them.
        let _ = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
            if let Ok(runtime) = runtime {
                runtime.block_on(async {
                    if let Ok(mut admin) = PgConnection::connect(&server).await {
                        let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
                            .execute(&mut admin)
                            .await;
                    }
                });
            }
        })
        .join();
    }
}

/// Sends `request` through `app` and returns the status and JSON body (Null
/// for an empty body).
pub async fn send(app: &Router, request: Request<Body>) -> (StatusCode, serde_json::Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024 * 1024).await.unwrap();
    let body = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::String(
            String::from_utf8_lossy(&bytes).into_owned(),
        ))
    };
    (status, body)
}

pub fn post_json(path: &str, headers: &[(&str, &str)], body: serde_json::Value) -> Request<Body> {
    let mut builder = Request::post(path).header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

pub fn put_json(path: &str, headers: &[(&str, &str)], body: serde_json::Value) -> Request<Body> {
    let mut builder = Request::put(path).header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

pub fn patch_json(path: &str, headers: &[(&str, &str)], body: serde_json::Value) -> Request<Body> {
    let mut builder = Request::patch(path).header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

/// Sets one job's allocation, the only way a job is activated (above 0%) or
/// deactivated (0%). Answers `{ "jobs": [the job] }`.
pub fn allocate(job: Uuid, allocation: i32, headers: &[(&str, &str)]) -> Request<Body> {
    put_json(
        "/api/admin/jobs/allocations",
        headers,
        serde_json::json!({ "allocations": [{ "job_id": job, "allocation": allocation }] }),
    )
}

/// Headers for an admin session: the session cookie plus the CSRF double-submit
/// pair.
pub fn admin_headers(cfg: &Config, user_id: Uuid) -> Vec<(String, String)> {
    let token = birdtest::auth::session::issue(cfg, user_id, "admin", true, 0).unwrap();
    vec![
        ("cookie".into(), format!("birdtest_session={token}; birdtest_csrf=testcsrf")),
        ("x-csrf-token".into(), "testcsrf".into()),
    ]
}

/// A claim from a default build: 15x15, 7-tile racks.
pub fn claim_body(version: &str, unsupported: &[Uuid]) -> serde_json::Value {
    serde_json::json!({
        "magpie_version": version, "board_dim": 15, "rack_size": 7,
        "unsupported_jobs": unsupported,
    })
}

pub fn games_result(games: i32, wins: i32) -> serde_json::Value {
    serde_json::json!({
        "all_games": {
            "games": games, "wins": wins, "losses": games - wins, "ties": 0,
            "p1_score_mean": 420.0, "p1_score_sd": 60.0,
            "p2_score_mean": 410.0, "p2_score_sd": 58.0
        }
    })
}

pub fn get_request(path: &str, headers: &[(String, String)]) -> Request<Body> {
    let mut builder = Request::get(path);
    for (name, value) in headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    builder.body(Body::empty()).unwrap()
}

/// A bucket that exists for one test. Dropping it deletes every object in it
/// and then the bucket, on a thread of its own because `Drop` cannot await --
/// blocking, so a test that ends does not leave its objects behind it.
pub struct TestBucket {
    pub name: String,
    endpoint: String,
}

fn s3_client(endpoint: &str, config: &aws_config::SdkConfig) -> aws_sdk_s3::Client {
    let conf = aws_sdk_s3::config::Builder::from(config)
        .endpoint_url(endpoint)
        .force_path_style(true)
        .build();
    aws_sdk_s3::Client::from_conf(conf)
}

impl TestBucket {
    async fn create(endpoint: &str, name: &str) -> Self {
        let config = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
        s3_client(endpoint, &config)
            .create_bucket()
            .bucket(name)
            .send()
            .await
            .unwrap_or_else(|e| panic!("could not create a test bucket on {endpoint}: {e:?}"));
        TestBucket { name: name.to_string(), endpoint: endpoint.to_string() }
    }

    /// Every key in the bucket, for asserting what a test left there.
    pub async fn keys(&self) -> Vec<String> {
        let config = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
        list_keys(&s3_client(&self.endpoint, &config), &self.name).await
    }
}

async fn list_keys(client: &aws_sdk_s3::Client, bucket: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut pages = client.list_objects_v2().bucket(bucket).into_paginator().send();
    while let Some(page) = pages.next().await {
        let page = page.expect("list the test bucket");
        keys.extend(page.contents().iter().filter_map(|o| o.key().map(str::to_string)));
    }
    keys
}

impl Drop for TestBucket {
    fn drop(&mut self) {
        let (endpoint, name) = (self.endpoint.clone(), self.name.clone());
        let cleanup = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async {
                let config = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
                let client = s3_client(&endpoint, &config);
                for key in list_keys(&client, &name).await {
                    let _ = client.delete_object().bucket(&name).key(key).send().await;
                }
                let uploads = client.list_multipart_uploads().bucket(&name).send().await;
                if let Ok(uploads) = uploads {
                    for upload in uploads.uploads() {
                        let _ = client
                            .abort_multipart_upload()
                            .bucket(&name)
                            .key(upload.key().unwrap_or_default())
                            .upload_id(upload.upload_id().unwrap_or_default())
                            .send()
                            .await;
                    }
                }
                let _ = client.delete_bucket().bucket(&name).send().await;
            });
        });
        let _ = cleanup.join();
    }
}
