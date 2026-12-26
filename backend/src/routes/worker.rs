use crate::audit;
use crate::auth::{RegisteredWorker, WorkerIdentity};
use crate::extract::{ApiJson, ChargedJson};
use crate::error::{AppError, AppResult};
use crate::jobs::handler::TaskRequest;
use crate::jobstats;
use crate::models::job::{Job, JobStatus, JobType};
use crate::scheduler;
use crate::state::AppState;
use crate::extract::ApiQuery as Query;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

/// The largest result body `/api/worker/result` accepts.
///
/// Axum's default is 2 MB, which a `games_per_batch` of a few hundred with
/// `capture_positions` on already exceeds: every position of every game is
/// captured, at a few KB each. A body over the limit is refused before it is
/// parsed, so this is also the bound on how much memory one submission can
/// make the server allocate. Batch size is the admin's lever for staying under
/// it; see PLAN.md, "What bounds a submission?".
pub const MAX_RESULT_BYTES: usize = 64 * 1024 * 1024;

/// The largest body the other worker routes accept. A decline is a token and a
/// handful of short entries, a heartbeat a token. A claim is a version and the
/// jobs the worker cannot run: MAGPIE keeps that list for the life of its run
/// and does not cap it, at some 40 bytes a job, and a claim refused for its
/// size ends the run -- so this leaves room for some 26,000 (the server reads
/// the last `MAX_UNSUPPORTED_JOBS`). What bounds the memory all bodies take
/// together is `extract::read_body`'s tiers; this is the bound on one.
pub const WORKER_BODY_BYTES: usize = 1024 * 1024;

/// The largest claim a caller with no worker identity may send: see
/// `claim_task`.
const UNREGISTERED_CLAIM_BYTES: usize = 16 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/client-version", get(client_version))
        .route("/task", post(claim_task))
        .route("/decline", post(decline_task))
        .route("/heartbeat", post(heartbeat))
        .route(
            "/result",
            post(submit_result).layer(DefaultBodyLimit::max(MAX_RESULT_BYTES)),
        )
        .route("/artifact", get(artifact))
        .route("/input", get(input))
        // The result route's own limit, set on the route, is the one it gets.
        .layer(DefaultBodyLimit::max(WORKER_BODY_BYTES))
}

#[derive(Serialize)]
struct ClientVersion {
    /// The oldest MAGPIE a client may contribute with. Individual jobs can
    /// require newer still, via `min_magpie_version`.
    min_magpie_version: String,
    /// Where to get MAGPIE, for a human: the client is a compiled binary and
    /// does not update itself.
    download_url: String,
}

/// The fleet's version floor, for the admin new-job form (which pre-fills a
/// job's floor from it) and for a human checking a build. No worker asks:
/// MAGPIE learns the floor, and where to get a newer build, from the shutdown
/// directive a claim it is too old for answers (`scheduler::claim`).
async fn client_version(State(state): State<AppState>) -> Json<ClientVersion> {
    Json(ClientVersion {
        min_magpie_version: state.cfg.min_magpie_version.clone(),
        download_url: state.cfg.magpie_download_url.clone(),
    })
}

#[derive(Deserialize)]
struct ArtifactQuery {
    key: String,
}

/// Workers fetch previous-generation leave files through the server rather than
/// straight from S3, so a contributor never needs AWS credentials.
async fn artifact(
    State(state): State<AppState>,
    RegisteredWorker(_identity): RegisteredWorker,
    Query(query): Query<ArtifactQuery>,
) -> AppResult<Response> {

    // Only keys the server itself minted are reachable; an arbitrary key would
    // turn this into a read primitive for the whole bucket.
    let served = sqlx::query_scalar::<_, String>(
        "SELECT COALESCE(served_sha256, sha256) FROM leave_generation_artifacts
         WHERE artifact_key = $1",
    )
    .bind(&query.key)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::not_found("no such artifact"))?;

    let body = recent_artifacts::LEAVES.get(&state, &query.key, &served).await?;
    Ok((
        [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
        body,
    )
        .into_response())
}

#[derive(Deserialize)]
struct InputQuery {
    sha256: String,
}

/// A pinned input file, by digest: what `ExpectedFile::sources` points a
/// worker at when its own copy of a file a job pins is missing or is other
/// bytes.
///
/// A job pins bytes; where a worker gets them was, until this route, "the
/// tarball that carries them", and MAGPIE-DATA rebuilt a tarball under the
/// name it already had (2026-11-02). The CSW24 jobs went on pinning the leaves
/// it replaced, which no download installed any more, and the advice a
/// declined worker was given -- run `download_data.sh` -- reinstalled the
/// file it had just been declined for (MAGPIE issue 982). The server has
/// held every lexicon and leaves file since it began building derived files
/// from them, so it is the one place a pinned file can always be had.
///
/// Any file in `input_data` whose bytes the server holds, whether or not a
/// job pins it today: all of it is MAGPIE-DATA's, which is public, and the
/// digest is not a key into anything else -- the object read is the one the
/// row names, never one built from the query. A worker identity is required
/// as for every worker route, so the downloads are rate limited with the
/// rest of that worker's requests.
///
/// The worker checks what it is sent against the digest it asked for, so a
/// damaged object costs it a decline and never a wrong game; nothing is
/// verified here beyond what the cache keeps.
async fn input(
    State(state): State<AppState>,
    RegisteredWorker(_identity): RegisteredWorker,
    Query(query): Query<InputQuery>,
) -> AppResult<Response> {
    // Before the database sees it: the column holds only lowercase hex.
    let well_formed = query.sha256.len() == 64
        && query.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !well_formed {
        return Err(AppError::not_found("no such input file"));
    }
    // The same bytes under two paths are two rows; either will do, and one
    // with its bytes on the row saves a read of the object store.
    let row = sqlx::query_as::<_, (Option<Vec<u8>>, Option<String>)>(
        "SELECT content, object_key FROM input_data
         WHERE sha256 = $1 AND (content IS NOT NULL OR object_key IS NOT NULL)
         ORDER BY content IS NULL
         LIMIT 1",
    )
    .bind(&query.sha256)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::not_found("no such input file"))?;

    let body = match row {
        (Some(content), _) => axum::body::Bytes::from(content),
        (None, Some(key)) => recent_artifacts::INPUTS.get(&state, &key, &query.sha256).await?,
        (None, None) => unreachable!("the query selects only rows with bytes"),
    };
    Ok((
        [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
        body,
    )
        .into_response())
}

/// The last few objects served, kept in memory.
///
/// Every leave worker fetches the new KLV within one idle interval of a
/// generation opening, and each fetch was an S3 GET buffered whole (a few
/// megabytes) and held until it had gone out over the contributor's link: a
/// few hundred workers were a gigabyte or more at once on a 2 GB task. Now the
/// first fetch reads it and the rest share one copy. Keyed by the hash
/// workers are being sent as well as the key, so a rebuild that changes what
/// is served is never answered from here, and only bytes that hash to it are
/// kept; misses of one key are fetched one at a time, so a generation's
/// opening is one S3 GET, not one per worker.
///
/// Pinned input files (`/api/worker/input`) arrive the same way -- a job that
/// pins a file few workers have is fetched by each of them as it first claims
/// -- and are kept apart from the KLVs, so that neither kind's burst empties
/// the other's.
mod recent_artifacts {
    use crate::error::AppResult;
    use crate::state::AppState;
    use axum::body::Bytes;

    type Entry = (String, String, Bytes);
    type Fetching = std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>;

    pub(super) struct Recent {
        /// How many objects are kept.
        kept: usize,
        entries: std::sync::Mutex<Vec<Entry>>,
        fetching: std::sync::LazyLock<std::sync::Mutex<Fetching>>,
    }

    /// Leave-generation KLVs: 3.7 MB each, and a job serves one at a time.
    pub(super) static LEAVES: Recent = Recent::new(8);
    /// Pinned inputs: a lexicon is some 6 MB, leaves 3.7 MB, a win% model
    /// under 1 MB, so this is at most a few tens of megabytes -- two jobs'
    /// worth of files with room to spare.
    pub(super) static INPUTS: Recent = Recent::new(8);

    /// A fetch that has not answered in this long is given up, as a 503 the
    /// worker retries: the object store's client sets no timeout of its own,
    /// and a hung read held every worker waiting on that key.
    const FETCH_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

    impl Recent {
        const fn new(kept: usize) -> Self {
            Recent {
                kept,
                entries: std::sync::Mutex::new(Vec::new()),
                fetching: std::sync::LazyLock::new(Default::default),
            }
        }

        fn cached(&self, key: &str, served: &str) -> Option<Bytes> {
            self.entries
                .lock()
                .expect("artifact cache poisoned")
                .iter()
                .find(|(k, s, _)| k == key && s == served)
                .map(|(_, _, bytes)| bytes.clone())
        }

        pub(super) async fn get(&self, state: &AppState, key: &str, served: &str) -> AppResult<Bytes> {
            if let Some(bytes) = self.cached(key, served) {
                return Ok(bytes);
            }
            // One fetch per key at a time -- per key, so a slow read of one
            // generation's KLV holds up nobody asking for another.
            let lock = self
                .fetching
                .lock()
                .expect("artifact fetches poisoned")
                .entry(key.to_string())
                .or_default()
                .clone();
            let result = {
                let _turn = lock.lock().await;
                match self.cached(key, served) {
                    Some(bytes) => Ok(bytes),
                    None => self.fetch_and_keep(state, key, served).await,
                }
            };
            let mut fetching = self.fetching.lock().expect("artifact fetches poisoned");
            drop(lock);
            if fetching.get(key).is_some_and(|l| std::sync::Arc::strong_count(l) == 1) {
                fetching.remove(key);
            }
            result
        }

        async fn fetch_and_keep(&self, state: &AppState, key: &str, served: &str) -> AppResult<Bytes> {
            let bytes = tokio::time::timeout(FETCH_LIMIT, state.artifacts.get_bytes(key))
                .await
                .unwrap_or_else(|_| {
                    Err(crate::error::AppError {
                        retry_after: Some(30),
                        ..crate::error::AppError::new(
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            "unavailable",
                            format!("reading {key} from the object store timed out"),
                        )
                    })
                })?;
            // Only bytes that are what workers are told to expect. An object
            // that is not (RUNBOOK §3) is refused by every worker; kept here,
            // it would go on being served after an admin had put the right
            // one back.
            use sha2::Digest;
            if hex::encode(sha2::Sha256::digest(&bytes)) != served {
                return Ok(bytes);
            }
            let mut entries = self.entries.lock().expect("artifact cache poisoned");
            entries.retain(|(k, _, _)| k != key);
            if entries.len() >= self.kept {
                entries.remove(0);
            }
            entries.push((key.to_string(), served.to_string(), bytes.clone()));
            Ok(bytes)
        }
    }
}

/// What the worker says about itself. Required, not optional: the version
/// drives the per-job floor filter, and a server that has to assume a version
/// is giving a wrong answer dressed as a safe one.
#[derive(Deserialize)]
struct ClaimBody {
    magpie_version: String,
    /// The build's compile-time `BOARD_DIM` and `RACK_SIZE`. Neither is in
    /// the version, and a build with another rack size passes every other
    /// check while drawing other racks and scoring every bingo differently,
    /// so the build states both and a claim from one this server's jobs do
    /// not play with is sent away ([`unsupported_build`]).
    board_dim: u32,
    rack_size: u32,
    /// Jobs this worker has already found it cannot run, for any reason.
    /// Attacker-controlled, so it is capped and bound as an array rather than
    /// interpolated.
    #[serde(default)]
    unsupported_jobs: Vec<Uuid>,
}

/// Far above any honest client: the list is bounded by the jobs a worker has
/// actually been offered. Past the cap it is truncated rather than rejected --
/// a truncated list costs at most a wasted claim.
const MAX_UNSUPPORTED_JOBS: usize = 200;

#[derive(Serialize)]
struct TaskAssignment {
    claim_token: Uuid,
    job_id: Uuid,
    /// The job's name, for the worker to say what it is running (never empty:
    /// see `scheduler::TaskClaim::job_name`).
    job_name: String,
    /// The longest the worker may run this task, in seconds. The claim's
    /// deadline is its claim time plus this; a worker that reaches it stops,
    /// hands the task back unfinished and declines it `time_limit`. Past the
    /// deadline and `scheduler::DEADLINE_GRACE` the claim lapses whatever the
    /// worker does, and a result for it is refused.
    max_task_seconds: i32,
    task_request: TaskRequest,
    min_magpie_version: String,
    /// Every file this task will load, with the digest the worker must be able
    /// to reproduce from its own copy.
    expected_data: ExpectedData,
    /// Present only when the request carried no identity at all and the
    /// server just minted one. The client persists this and sends it as
    /// `X-Worker-UUID` on every later request.
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_uuid: Option<Uuid>,
}

#[derive(Serialize)]
struct ExpectedData {
    /// Always `sha256`. Named so that changing it is a change MAGPIE sees:
    /// a client that does not know the algorithm refuses the task rather than
    /// run it on input data it cannot check, so a new algorithm ships with a
    /// MAGPIE release and a `min_magpie_version` floor.
    algorithm: &'static str,
    files: std::sync::Arc<Vec<crate::jobs::ExpectedFile>>,
    /// The files the worker builds for itself -- a wordmap -- with the
    /// SHA-256 the server's own pinned MAGPIE got from the same inputs. It
    /// cannot be shipped (179 MB for CSW24), so the hash is what travels
    /// instead: the worker builds its own copy and uses
    /// it only if the bytes agree.
    ///
    /// Always serialized, empty included: `[]` says "this job needs no derived
    /// file". MAGPIE loads no derived file this list does not pin a hash for.
    derived: std::sync::Arc<Vec<crate::derived::ExpectedDerived>>,
}

#[derive(Serialize)]
struct ShutdownResponse {
    shutdown: scheduler::ShutdownDirective,
}

/// The shutdown for a build whose board or rack is not the one every job here
/// plays with: 15x15 ([`crate::board::MAGPIE_BOARD_DIM`], the only layout size
/// job creation accepts) and 7 tiles ([`crate::jobs::leave_gen::RACK_SIZE`],
/// what rack spaces and leave tables are counted in). `None` for a build that
/// matches.
///
/// A shutdown rather than a refusal of each task: nothing about the jobs on
/// offer changes the answer, and only a rebuild does. A 21x21 build already
/// failed loudly, but as a task failure five times over and then a layout
/// error to decode; an 8-tile build failed nothing at all -- its games drew
/// eight tiles and its opening-rack analyses gave a 7-tile bingo no bonus.
fn unsupported_build(board_dim: u32, rack_size: u32) -> Option<scheduler::ShutdownDirective> {
    let supported_dim = crate::board::MAGPIE_BOARD_DIM;
    let supported_rack = crate::jobs::leave_gen::RACK_SIZE;
    if board_dim as usize == supported_dim && rack_size as usize == supported_rack {
        return None;
    }
    Some(scheduler::ShutdownDirective {
        reason: "unsupported_build".to_string(),
        message: format!(
            "Every job on this server plays on a {supported_dim}x{supported_dim} board with \
             {supported_rack}-tile racks; this MAGPIE was built with BOARD_DIM {board_dim} and \
             RACK_SIZE {rack_size}."
        ),
        required_tarball_dates: Vec::new(),
        required_magpie_version: None,
        download_url: None,
    })
}

/// The task claim: "I am ready for work, here is what I am and what I cannot
/// do". Everything about the assignment itself is the server's decision.
async fn claim_task(
    State(state): State<AppState>,
    identity: WorkerIdentity,
    request: axum::extract::Request,
) -> AppResult<Response> {
    // Both before the body is read, which is why the body is taken here rather
    // than by an extractor: a caller with no identity is metered first, and
    // sends only what a first claim holds -- a version and, having never been
    // offered a job, no list -- rather than the megabyte a long run's list of
    // jobs it cannot run may need.
    identity.check_rate_limit(&state)?;
    let mut request = request;
    if matches!(identity, WorkerIdentity::Unregistered { .. }) {
        // The body itself is bounded, so one sent without a length (chunked)
        // stops at 16 KiB too; the header check below only answers a declared
        // one before a byte is read. Bounded by its header alone, as first
        // written, a chunked identity-less claim took the megabyte.
        request = request.map(|body| {
            axum::body::Body::new(http_body_util::Limited::new(body, UNREGISTERED_CLAIM_BYTES))
        });
        let declared = request
            .headers()
            .get(axum::http::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<usize>().ok());
        if declared.is_some_and(|bytes| bytes > UNREGISTERED_CLAIM_BYTES) {
            return Err(AppError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "a first claim, with no worker identity, is a few bytes: send the X-Worker-UUID \
                 the server issued with your first task",
            ));
        }
    }
    let body = <ApiJson<ClaimBody> as axum::extract::FromRequest<AppState>>::from_request(request, &state).await;

    // The one malformed request worth more than the generic answer. A claim
    // with no body, or without `magpie_version`, is what a MAGPIE older than
    // the contribute protocol sends, and this message is what its contributor
    // is shown -- so it names the fix rather than the parser's complaint alone.
    // Only a body that does not parse: any other refusal (a body too slow, or
    // too large) is passed on as it is, `Retry-After` and all.
    let ApiJson(body) = body.map_err(|err| {
        if err.code != "bad_request" {
            return err;
        }
        AppError::new(
            err.status,
            err.code,
            format!(
                "a task claim must carry a JSON body stating `magpie_version`, `board_dim` \
                 and `rack_size` (and any `unsupported_jobs`). A MAGPIE that does not state \
                 those three predates this protocol: update MAGPIE and start contribute \
                 again. ({})",
                err.message
            ),
        )
    })?;

    // Before any job is consulted: a build for another board or rack size can
    // run no job this server can hold, whatever its version or data.
    if let Some(directive) = unsupported_build(body.board_dim, body.rack_size) {
        return Ok(Json(ShutdownResponse { shutdown: directive }).into_response());
    }

    // The newest are kept: MAGPIE appends and never prunes, so a long run's
    // list starts with jobs long gone, and keeping the first 200 dropped the
    // live ones -- each then offered and declined again.
    let mut unsupported_jobs = body.unsupported_jobs;
    if unsupported_jobs.len() > MAX_UNSUPPORTED_JOBS {
        unsupported_jobs.drain(..unsupported_jobs.len() - MAX_UNSUPPORTED_JOBS);
    }
    let caps = scheduler::WorkerCapabilities {
        magpie_version: crate::version::Version::parse_or_zero(&body.magpie_version),
        unsupported_jobs,
    };

    match scheduler::claim(&state, &identity, &caps).await? {
        // 204 rather than an error: "no work right now" is the normal state of
        // a quiet server, and the client sleeps and asks again. This is not the
        // same as a shutdown, which says "you will never be useful until
        // something on your end changes" -- conflating them either spins a
        // doomed client forever or tells a contributor their data is stale
        // because the server happened to be idle.
        //
        // A request that arrived with no identity is not assigned one here:
        // there is no body to carry it in, and nothing was written for it. It
        // is issued one with its first task.
        scheduler::ClaimOutcome::Idle | scheduler::ClaimOutcome::NoWorkExists => {
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        scheduler::ClaimOutcome::Shutdown(directive) => {
            Ok(Json(ShutdownResponse { shutdown: directive }).into_response())
        }
        scheduler::ClaimOutcome::Task(claim) => Ok(Json(TaskAssignment {
            claim_token: claim.claim_token,
            job_id: claim.job_id,
            job_name: claim.job_name,
            max_task_seconds: claim.max_task_seconds,
            task_request: claim.request,
            min_magpie_version: claim.min_magpie_version,
            expected_data: ExpectedData {
                algorithm: "sha256",
                files: claim.expected_data,
                derived: claim.derived_data,
            },
            worker_uuid: identity.newly_assigned_uuid(),
        })
        .into_response()),
    }
}

/// A file the worker could not produce the expected digest for.
#[derive(Deserialize)]
struct MissingFile {
    role: String,
    name: String,
    expected: String,
    /// `None` means the file was not found at all; a hex string means it was
    /// found with different content.
    #[serde(default)]
    actual: Option<String>,
}

#[derive(Deserialize)]
struct DeclineBody {
    claim_token: Uuid,
    /// One of [`DECLINE_REASONS`].
    reason: String,
    #[serde(default)]
    missing: Vec<MissingFile>,
}

/// Why a worker hands a claim back. `task_failed` is a worker that ran the
/// task and could not produce a result the server accepted; `time_limit` one
/// that stopped it at the assignment's `max_task_seconds`, unfinished. The
/// rest say the worker cannot run the job at all: its data, its version, the
/// job type, or a derived file it built and got other bytes for.
const DECLINE_REASONS: [&str; 6] = [
    "missing_data",
    "magpie_version",
    "unknown_job_type",
    "derived_mismatch",
    "task_failed",
    "time_limit",
];

/// Tasks in a row that hit the time limit -- `time_limit` declines and
/// overruns (`task_claims.overrun`) -- with no task of the job completed
/// between, that set the job aside (`Job::time_limit_streak`). One is a slow
/// machine or an unlucky batch, and its task goes to another worker (none is
/// handed back a task it declined within the hour); three with nothing
/// completed between is a batch too big for the limit.
pub const TIME_LIMIT_STREAK: i32 = 3;

/// A task loads at most a handful of files, so an honest decline names a
/// handful. Past this the list is truncated: every entry is a row in
/// `worker_data_gaps`, and an unbounded list is an unbounded write.
const MAX_MISSING_FILES: usize = 32;
/// Role, name and digest are all short; anything longer is not one of them.
const MAX_GAP_FIELD_CHARS: usize = 128;

fn bounded(text: &str) -> String {
    text.chars().take(MAX_GAP_FIELD_CHARS).collect()
}

/// "I claimed this and cannot do it." Releases the claim immediately rather
/// than waiting out the heartbeat timeout, and records what was missing.
///
/// The gaps are recorded for humans, not for routing: the client resends its
/// own unsupported set with every claim, which is what makes that state
/// self-correcting when a contributor updates their data.
async fn decline_task(
    State(state): State<AppState>,
    RegisteredWorker(identity): RegisteredWorker,
    ApiJson(body): ApiJson<DeclineBody>,
) -> AppResult<StatusCode> {

    // `task_failed` is a worker that ran the task and could not produce a
    // result the server accepted. Declining hands the slot straight back, where
    // stopping the heartbeat alone held it for the whole heartbeat timeout.
    // `derived_mismatch` is a worker that built the wordmap this job pins and
    // got different bytes. Distinct from `missing_data`,
    // which is a file the contributor was supposed to have downloaded: nothing
    // the contributor can do fixes this one, and the two hashes it carries are
    // the evidence that the fleet's builders disagree -- which is exactly what
    // should be visible in the admin view rather than worked around silently.
    //
    // `time_limit` is a worker that stopped the task at the assignment's
    // `max_task_seconds`. Counted against the job, since the cure is the
    // job's (a smaller batch), and a job whose tasks keep hitting it is set
    // aside (`record_time_limit`).
    if !DECLINE_REASONS.contains(&body.reason.as_str()) {
        return Err(AppError::bad_request(format!(
            "reason must be one of {}",
            DECLINE_REASONS.map(|r| format!("'{r}'")).join(", ")
        )));
    }

    // Postgres cannot store a NUL in a string: named in a missing file, it
    // failed at the insert as a `500` and left the claim open (the audit's
    // pass 21).
    let has_nul = |text: &str| text.contains('\0');
    if body.missing.iter().any(|f| {
        has_nul(&f.role) || has_nul(&f.name) || has_nul(&f.expected) || f.actual.as_deref().is_some_and(has_nul)
    }) {
        return Err(AppError::bad_request("a missing file's description holds a NUL character"));
    }

    refuse_if_claims_held(&state, body.claim_token).await?;
    let mut tx = state.pool.begin().await?;
    // Locked, so a timeout reclaiming this claim concurrently cannot release
    // it a second time.
    bound_claim_lock_wait(&mut tx).await?;
    let row = sqlx::query(
        "SELECT c.id, t.job_id,
                EXTRACT(EPOCH FROM c.deadline_at - c.claimed_at)::int AS max_task_seconds
         FROM task_claims c
         JOIN tasks t ON t.id = c.task_id
         WHERE c.claim_token = $1 AND c.state = 'claimed'
           AND c.claimed_by_user_id IS NOT DISTINCT FROM $2
           AND c.claimed_by_anon_uuid IS NOT DISTINCT FROM $3
         FOR UPDATE OF c",
    )
    .bind(body.claim_token)
    .bind(identity.user_id())
    .bind(identity.anon_uuid())
    .fetch_optional(&mut *tx)
    .await?;
    end_claim_lock_wait(&mut tx).await?;
    let Some(row) = row else {
        // Already released, already submitted, never existed, or claimed by
        // a different identity: nothing the client can do about it either way.
        tx.rollback().await?;
        return Err(AppError::not_found("no open claim with that token"));
    };
    let claim_id: Uuid = row.get("id");
    let job_id: Uuid = row.get("job_id");
    let max_task_seconds: i32 = row.get("max_task_seconds");

    scheduler::release_claim(&mut tx, claim_id, "declined").await?;
    // A worker that cannot run the job at all did not show where its pace
    // is: the settling its claim gave the job is undone (`scheduler::unsettle`).
    // A task that failed, or ran out of time, was a task it could run.
    if !matches!(body.reason.as_str(), "task_failed" | "time_limit") {
        scheduler::unsettle(&mut tx, job_id, state.cfg.heartbeat_timeout).await?;
    }
    // After the claim and its task, as every path takes the job's row.
    let set_aside = if body.reason == "time_limit" {
        record_time_limit(&mut tx, job_id, Some(max_task_seconds)).await?
    } else {
        false
    };

    // One statement for all of them: this runs with the claim and its task
    // locked, and a round trip per file was up to thirty-two.
    let missing: Vec<_> = body.missing.iter().take(MAX_MISSING_FILES).collect();
    if !missing.is_empty() {
        let column = |f: fn(&MissingFile) -> Option<String>| -> Vec<Option<String>> {
            missing.iter().map(|file| f(file)).collect()
        };
        sqlx::query(
            "INSERT INTO worker_data_gaps (job_id, claim_id, role, name, expected, actual)
             SELECT $1, $2, role, name, expected, actual
             FROM UNNEST($3::text[], $4::text[], $5::text[], $6::text[])
                  AS f(role, name, expected, actual)",
        )
        .bind(job_id)
        .bind(claim_id)
        .bind(column(|f| Some(bounded(&f.role))))
        .bind(column(|f| Some(bounded(&f.name))))
        .bind(column(|f| Some(bounded(&f.expected))))
        .bind(column(|f| f.actual.as_deref().map(bounded)))
        .execute(&mut *tx)
        .await?;
    }

    // The reason is recorded, not just validated. `worker_data_gaps` says what
    // was missing when a decline named files, but nothing said *why* a claim
    // came back, so a worker that declined and a worker that vanished were
    // indistinguishable afterwards -- and a client failing a task locally is
    // invisible to the server entirely. It goes on the audit row rather than on
    // `task_claims` because it describes an event rather than state.
    audit::log_worker_detail(
        &mut tx,
        "task.declined",
        identity.user_id(),
        identity.anon_uuid(),
        "claim",
        claim_id.to_string(),
        Some(job_id),
        body.reason.clone(),
    )
    .await?;
    tx.commit().await?;
    if set_aside {
        // No admin action is coming to push this to open pages.
        push_after_change(&state, job_id);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// Counts the tasks of a job that hit the time limit -- a `time_limit` decline
/// when `declined` gives its claim's limit, and every overrun reclamation has
/// marked on the job's claims and nobody has counted yet
/// (`task_claims.overrun`) -- and sets the job aside, inactive at 0% with the
/// reason on the job and in the audit log, once [`TIME_LIMIT_STREAK`] of them
/// have come in a row with no task of the job completed between. Whether it
/// did.
///
/// A job whose one unit outlasts the limit -- a game pair of deep simmers --
/// fails every task the same way on every worker, and handed out again each
/// time it was handed back it took a share of the fleet for nothing, for
/// ever. Set aside, it waits for the admin: a job's batch is fixed when it is
/// created, so the cure is a new job with a smaller batch, or a longer limit
/// (the job's own, `PATCH /api/admin/jobs/:id/time-limit`) and an allocation
/// again, which starts the run afresh.
///
/// The run is in order of when each happened. A decline is counted as it
/// arrives. An overrun is counted later than it happened -- reclamation marks
/// it without the job's row, and this, run by whoever next holds that row,
/// counts it -- so it joins the run only if its deadline came after the run
/// began (`jobs.time_limit_streak_since`: the last accepted result, or the
/// allocation that put the job back); one from before counts toward the
/// total alone. Called by the job's next claim (`scheduler::count_overruns`),
/// a `time_limit` decline, and a result refused past its deadline.
///
/// The job's row first, then its overruns: every caller takes them in that
/// order, so two of them queue on the row rather than lock the same claims
/// in two orders. Nothing else locks an abandoned claim -- a submission, a
/// decline, a heartbeat and reclamation take only open ones -- but a purge or
/// a delete, which holds the job's dispatch lock throughout (the claim path
/// takes it before calling this) and waits out the open claim a decline or a
/// refusal holds. Each of those callers holds its claim and task already: the
/// order every submission takes, claim, task, job.
///
/// Like `set_allocations` at 0%: the status and the allocation in one write,
/// keeping `jobs_allocation_is_status`, and one audit row with the share it
/// moved from. Only an active job is set aside; a job already off counts and
/// nothing more.
pub(crate) async fn record_time_limit(
    tx: &mut sqlx::PgConnection,
    job_id: Uuid,
    declined: Option<i32>,
) -> AppResult<bool> {
    let since: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT time_limit_streak_since FROM jobs WHERE id = $1 FOR UPDATE")
            .bind(job_id)
            .fetch_one(&mut *tx)
            .await?;
    // Through `task_claims_overrun_idx`, which holds only the uncounted.
    let (overruns, in_run, overrun_limit): (i64, i64, Option<i32>) = sqlx::query_as(
        "WITH counted AS (
             UPDATE task_claims SET overrun = 'counted'
             WHERE job_id = $1 AND overrun = 'pending'
             RETURNING deadline_at, EXTRACT(EPOCH FROM deadline_at - claimed_at)::int AS limit_secs
         )
         SELECT COUNT(*), COUNT(*) FILTER (WHERE $2::timestamptz IS NULL OR deadline_at > $2),
                (array_agg(limit_secs ORDER BY deadline_at DESC))[1]
         FROM counted",
    )
    .bind(job_id)
    .bind(since)
    .fetch_one(&mut *tx)
    .await?;
    // The limit the reason names: the decline's, or the latest overrun's.
    let Some(max_task_seconds) = declined.or(overrun_limit) else {
        return Ok(false);
    };
    let declined = i64::from(declined.is_some());
    let (streak, allocation): (i32, i32) = sqlx::query_as(
        "UPDATE jobs SET time_limit_declines = time_limit_declines + $2,
                         time_limit_streak = time_limit_streak + $3
         WHERE id = $1
         RETURNING time_limit_streak, allocation",
    )
    .bind(job_id)
    .bind(declined + overruns)
    .bind(i32::try_from(declined + in_run).unwrap_or(i32::MAX))
    .fetch_one(&mut *tx)
    .await?;
    if streak < TIME_LIMIT_STREAK || allocation == 0 {
        return Ok(false);
    }
    let reason = format!(
        "{streak} tasks in a row hit the {} time limit with none completed between: \
         a task's batch is more than a worker finishes in that time. Lower the batch \
         size (in a new job), or raise the job's time limit on its Manage page, and \
         give it an allocation again.",
        limit_text(max_task_seconds)
    );
    let set_aside = sqlx::query(
        "UPDATE jobs SET status = 'inactive', allocation = 0, set_aside_reason = $2
         WHERE id = $1 AND status = 'active'",
    )
    .bind(job_id)
    .bind(&reason)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    if set_aside {
        audit::log_server_set_aside(&mut *tx, job_id, &format!("{allocation}% -> 0%: {reason}")).await?;
    }
    Ok(set_aside)
}

/// A time limit as a reader says it: "1-hour", "90-minute", "45-second".
fn limit_text(seconds: i32) -> String {
    match seconds {
        s if s % 3600 == 0 => format!("{}-hour", s / 3600),
        s if s % 60 == 0 => format!("{}-minute", s / 60),
        s => format!("{s}-second"),
    }
}

/// How long a submission or a decline waits for its claim's row lock.
///
/// Ordinarily the only other holder is a heartbeat (skipped, never waited on)
/// or a reclaim (a few milliseconds). The one long holder is a purge or a
/// delete of the claim's job, which locks every open claim of the job for as
/// long as its deletes run -- minutes, for a large job -- and every submission
/// waiting on one held a pool connection throughout, with the pool twenty
/// connections wide. Past this bound the worker is answered `503` with
/// `Retry-After`, which MAGPIE backs off and retries, and its retry after the
/// purge finds the claim gone and is answered `accepted: false`.
const CLAIM_LOCK_WAIT: &str = "5s";

/// A purge or delete of this claim's job is running, and it holds the claim:
/// answer `503` now rather than wait out [`CLAIM_LOCK_WAIT`] on a connection.
/// MAGPIE backs a 5xx off by itself, starting at a second, so each worker
/// finishing a task mid-purge would otherwise spend most of the purge holding
/// a connection in five-second waits -- a few hundred workers on the job would
/// hold the pool.
///
/// Free when nothing is being purged: the job is looked up (without a lock,
/// which never waits) only while some job's claims are held.
async fn refuse_if_claims_held(state: &AppState, claim_token: Uuid) -> AppResult<()> {
    if !state.dispatch_holds.any_claims_held() {
        return Ok(());
    }
    let job_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT t.job_id FROM task_claims c JOIN tasks t ON t.id = c.task_id
         WHERE c.claim_token = $1",
    )
    .bind(claim_token)
    .fetch_optional(&state.pool)
    .await?;
    if job_id.is_some_and(|job_id| state.dispatch_holds.claims_held(job_id)) {
        return Err(claims_held_error());
    }
    Ok(())
}

fn claims_held_error() -> AppError {
    AppError {
        retry_after: Some(30),
        ..AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "this claim's job is being purged, deleted or having its consensus changed; try \
             again shortly",
        )
    }
}

async fn bound_claim_lock_wait(tx: &mut sqlx::PgConnection) -> AppResult<()> {
    sqlx::query(&format!("SET LOCAL lock_timeout = '{CLAIM_LOCK_WAIT}'"))
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// The bound covers the claim lookup only: the rest of the transaction takes
/// the task and job rows in the usual order and waits for them as it always
/// has.
async fn end_claim_lock_wait(tx: &mut sqlx::PgConnection) -> AppResult<()> {
    sqlx::query("SET LOCAL lock_timeout = DEFAULT").execute(&mut *tx).await?;
    Ok(())
}

#[derive(Deserialize)]
struct HeartbeatBody {
    claim_token: Uuid,
}

/// Pure liveness ping. Leave-gen progress is derived server-side from accepted
/// results, so a heartbeat carries no payload.
async fn heartbeat(
    State(state): State<AppState>,
    RegisteredWorker(identity): RegisteredWorker,
    ApiJson(body): ApiJson<HeartbeatBody>,
) -> AppResult<StatusCode> {

    // A claim somebody holds locked is skipped rather than waited on. Its
    // holder is a submission, a decline, a purge or a delete, and in every case
    // the heartbeat is moot: the claim is about to stop being open, or already
    // has. Waiting was a pool connection held for as long as the holder ran --
    // for a purge of a large job, minutes -- and every worker on that job
    // heartbeats every thirty seconds, so the pool was gone in one cycle. At
    // worst a skipped heartbeat is one refresh missed against a five-minute
    // timeout.
    sqlx::query(
        "UPDATE task_claims SET last_heartbeat_at = now()
         WHERE id = (
             SELECT id FROM task_claims
             WHERE claim_token = $1 AND state = 'claimed'
               AND claimed_by_user_id IS NOT DISTINCT FROM $2
               AND claimed_by_anon_uuid IS NOT DISTINCT FROM $3
             FOR UPDATE SKIP LOCKED
         )",
    )
    .bind(body.claim_token)
    .bind(identity.user_id())
    .bind(identity.anon_uuid())
    .execute(&state.pool)
    .await?;

    // A heartbeat for a claim that already timed out is not an error the client
    // can do anything with; it will find out when it submits.
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ResultBody {
    claim_token: Uuid,
    /// Kept as text until the job type is known: see `registry::store_result`.
    result: Box<serde_json::value::RawValue>,
    /// The move generations MAGPIE performed for this task, on every thread:
    /// what its contributor is credited with. Beside the result rather than in
    /// it, since every job type reports it alike. Required -- no build that
    /// leaves it out is supported -- and read by [`movegens_of`], so that a
    /// refusal names the field rather than quoting serde.
    #[serde(default)]
    movegens: Option<serde_json::Value>,
    /// The derived files the task's players use that this worker ran without,
    /// for want of disk or memory: `"wmp"`, `"wit"`, `"rit"`. (`"wit"` and
    /// `"rit"`, the retired word and rack info tables, are no longer pinned by
    /// any claim; they are still accepted because older workers send them.) The tables are a
    /// best attempt -- without them a static player plays the same moves and a
    /// simming one equally valid games -- so nothing depends on it; it is kept
    /// on the claim so an admin can see why a job's tasks run slow. Absent from a build before 0.1.3, which is read as none skipped.
    #[serde(default)]
    derived_skipped: Option<serde_json::Value>,
}

/// A submission's `derived_skipped`: the roles it ran without, sorted and
/// once each, or `None` for none (absent, `null` or `[]`).
fn derived_skipped_of(value: Option<&serde_json::Value>) -> AppResult<Option<Vec<String>>> {
    let refuse = || {
        Err(AppError::bad_request("derived_skipped must be a list of \"wmp\", \"wit\" and \"rit\"")
            .with_field("derived_skipped", "must be a list of wmp, wit and rit"))
    };
    let items = match value {
        None | Some(serde_json::Value::Null) => return Ok(None),
        Some(serde_json::Value::Array(items)) => items,
        Some(_) => return refuse(),
    };
    let mut roles = Vec::with_capacity(items.len());
    for item in items {
        match item.as_str() {
            Some(role @ ("wmp" | "wit" | "rit")) => roles.push(role.to_string()),
            _ => return refuse(),
        }
    }
    roles.sort();
    roles.dedup();
    Ok((!roles.is_empty()).then_some(roles))
}

/// A submission's `movegens`: a whole number from 0 to `i64::MAX`.
fn movegens_of(value: Option<&serde_json::Value>) -> AppResult<i64> {
    let refuse = |why: &str| {
        Err(AppError::bad_request(format!("movegens {why}")).with_field("movegens", why.to_string()))
    };
    match value {
        None | Some(serde_json::Value::Null) => {
            refuse("is required: this MAGPIE build does not report its move generations")
        }
        Some(serde_json::Value::Number(n)) => match n.as_i64() {
            Some(m) if m >= 0 => Ok(m),
            _ => refuse("must be a whole number from 0 to 9223372036854775807"),
        },
        Some(_) => refuse("must be a whole number"),
    }
}

/// The most move generations a claim may report per millisecond it was held.
/// Movegens are the one contribution measure the server cannot check -- the
/// others are its own clock or derived from the result -- so a figure no
/// machine could reach is refused rather than credited: a thousand times what
/// a many-core machine generates. It stops nonsense (a broken client, a typo'd
/// test harness) from owning the contributor list, not a determined liar,
/// which is what bans are for.
const MAX_MOVEGENS_PER_MS: i64 = 1_000_000;

#[derive(Serialize)]
struct ResultAck {
    accepted: bool,
}

/// A completed claim `c`'s compute, as its contributor is credited with it:
/// the whole milliseconds it was held, claim to submission. One expression for
/// the submission that adds it and the purge that gives it back, so the two
/// agree to the millisecond.
pub(crate) const CLAIM_COMPUTE_MS: &str =
    "GREATEST((EXTRACT(EPOCH FROM c.completed_at - c.claimed_at) * 1000)::bigint, 0)";

async fn submit_result(
    State(state): State<AppState>,
    RegisteredWorker(identity): RegisteredWorker,
    // Charged to the body budget until this returns: the result is held as
    // text until its job type is known, then while it waits for its turn.
    ChargedJson(body, _charged): ChargedJson<ResultBody>,
) -> AppResult<Json<ResultAck>> {

    // Decoded before the transaction, with nothing locked and no connection
    // held: see `registry::decode_result`. The claim's job is read without a
    // lock for it -- a task never changes job -- and the claim itself is
    // locked and checked below as before, so a stale claim still ends as
    // `accepted: false`, having cost only the decode.
    let Some(job) = sqlx::query_as::<_, Job>(
        "SELECT j.* FROM task_claims c
         JOIN tasks t ON t.id = c.task_id
         JOIN jobs j ON j.id = t.job_id
         WHERE c.claim_token = $1 AND c.state = 'claimed'
           AND c.claimed_by_user_id IS NOT DISTINCT FROM $2
           AND c.claimed_by_anon_uuid IS NOT DISTINCT FROM $3",
    )
    .bind(body.claim_token)
    .bind(identity.user_id())
    .bind(identity.anon_uuid())
    .fetch_optional(&state.pool)
    .await?
    else {
        tracing::debug!(claim_token = %body.claim_token, "ignoring result for stale claim");
        return Ok(Json(ResultAck { accepted: false }));
    };
    // The purge count the finish check's second witness compares against
    // (`complete_unless_purged`), read before the hold check: a purge whose
    // hold was taken before this read is refused just below, or has already
    // committed and deleted this claim; any later one changes the count. Read
    // after the commit, as it was, it already counted a purge that had been
    // waiting on this very submission's claim.
    let purges_before = state.dispatch_holds.claims_holds_taken(job.id);
    // The same question `refuse_if_claims_held` asks, answered from the row
    // just read rather than a second lookup of the token.
    if state.dispatch_holds.claims_held(job.id) {
        return Err(claims_held_error());
    }
    // Checked once the claim is known to be live, as a stale one is answered
    // `accepted: false` whatever it carries.
    let movegens = movegens_of(body.movegens.as_ref())?;
    let derived_skipped = derived_skipped_of(body.derived_skipped.as_ref())?;
    // Held until the handler returns, after the commit.
    let turn = crate::jobs::registry::large_result_turn(body.result.get().len()).await?;
    // The job's immutable half: its batch size, its players' reporting caps,
    // its rack space. Read once per process -- and a hit takes no connection:
    // acquiring one to ask the cache was a wait on the pool per submission.
    let template = match state.templates.get(job.id) {
        Some(template) => template,
        None => {
            let mut conn = state.pool.acquire().await?;
            state.templates.get_or_load(&mut conn, &job).await?
        }
    };
    crate::jobs::plausibility::refuse_nul(body.result.get())?;
    let decoded = crate::jobs::registry::decode_result(&template, body.result).await?;

    let mut tx = state.pool.begin().await?;

    // The claim is looked up and locked inside the transaction that completes
    // it. Looked up outside it, a timeout could reclaim the claim between the
    // lookup and the write -- the claim would then be marked both abandoned and
    // completed, the task's live-claim counter decremented twice, and a task
    // another worker had just been handed would read as unclaimed. The same
    // lock is what makes a retried submission of an already-accepted result a
    // clean `accepted: false` instead of a duplicate-key error.
    bound_claim_lock_wait(&mut tx).await?;
    let claim = sqlx::query(
        "SELECT c.id, c.task_id, t.job_id,
                c.deadline_at < now() - make_interval(secs => $4) AS past_deadline
         FROM task_claims c JOIN tasks t ON t.id = c.task_id
         WHERE c.claim_token = $1 AND c.state = 'claimed'
           AND c.claimed_by_user_id IS NOT DISTINCT FROM $2
           AND c.claimed_by_anon_uuid IS NOT DISTINCT FROM $3
         FOR UPDATE OF c",
    )
    .bind(body.claim_token)
    .bind(identity.user_id())
    .bind(identity.anon_uuid())
    .bind(scheduler::DEADLINE_GRACE.as_secs_f64())
    .fetch_optional(&mut *tx)
    .await?;
    end_claim_lock_wait(&mut tx).await?;

    // A token is bound to the identity it was issued to (the checks above), so
    // a ban or an audit row means what it says: a token handed to another
    // identity is treated exactly like an unknown one.
    //
    // A stale token means the claim timed out and was reclaimed, or this
    // result was already accepted. The work is reassigned or done, and the
    // worker has nothing useful to do with an error.
    let Some(claim) = claim else {
        tx.rollback().await?;
        tracing::debug!(claim_token = %body.claim_token, "ignoring result for stale claim");
        return Ok(Json(ResultAck { accepted: false }));
    };

    let claim_id: Uuid = claim.get("id");
    let task_id: Uuid = claim.get("task_id");
    let job_id: Uuid = claim.get("job_id");

    // Past its deadline and the grace, the claim has lapsed whether or not a
    // sweep has got to it -- one of a job nobody claims from is never swept
    // -- and its result is answered as a lapsed claim's is. Released here,
    // as the sweep would, so the task goes back out now. Not while the sweep
    // would spare it (`scheduler::deadlines_enforced`).
    //
    // It is an overrun as the sweep marks one -- the worker is plainly alive,
    // and ran the task past the limit -- and counted against the job now,
    // with the claim and its task held, as a decline is
    // (`record_time_limit`): a job whose tasks all finish a little too late
    // would otherwise be handed out for ever.
    if claim.get::<bool, _>("past_deadline") && scheduler::deadlines_enforced(&state, job_id) {
        scheduler::release_claim(&mut tx, claim_id, "abandoned").await?;
        sqlx::query("UPDATE task_claims SET overrun = 'pending' WHERE id = $1")
            .bind(claim_id)
            .execute(&mut *tx)
            .await?;
        let set_aside = record_time_limit(&mut tx, job_id, None).await?;
        tx.commit().await?;
        if set_aside {
            push_after_change(&state, job_id);
        }
        tracing::debug!(claim_token = %body.claim_token, "refusing a result past its claim's deadline");
        return Ok(Json(ResultAck { accepted: false }));
    }

    // The task row is locked by the update below anyway; taking it before
    // anything is stored keeps the order every path uses -- claim, then task,
    // then job. A task has one slot, and its claim is locked above, so no
    // other submission for it can be in flight.
    sqlx::query("SELECT 1 FROM tasks WHERE id = $1 FOR UPDATE")
        .bind(task_id)
        .execute(&mut *tx)
        .await?;

    if job_id != job.id {
        return Err(AppError::internal("a claim's task changed job"));
    }

    let progress = crate::jobs::registry::store_result(
        &mut tx,
        &template,
        task_id,
        claim_id,
        decoded,
    )
    .await?;

    // The claim keeps what it did, which is what a purge gives back to its
    // contributor (`Contributions` in routes/admin.rs), and says how long it
    // was held: the compute its contributor is credited with. Whole
    // milliseconds, and never negative (`now()` is this transaction's start,
    // which follows the claim's).
    let compute_ms: i64 = sqlx::query_scalar(&format!(
        "UPDATE task_claims c
         SET state = 'completed', completed_at = now(), movegens = $2, derived_skipped = $3
         WHERE c.id = $1
         RETURNING {CLAIM_COMPUTE_MS}"
    ))
    .bind(claim_id)
    .bind(movegens)
    .bind(&derived_skipped)
    .fetch_one(&mut *tx)
    .await?;
    // Checked against the time held, which only the update above measures; a
    // refusal rolls back everything this submission stored.
    if movegens > compute_ms.max(1).saturating_mul(MAX_MOVEGENS_PER_MS) {
        return Err(AppError::bad_request(format!(
            "movegens ({movegens}) is more than any machine generates in the {compute_ms} ms the claim was held"
        ))
        .with_field("movegens", "implausible for the time the claim was held"));
    }

    // A task has one slot, so its one accepted result completes it.
    // `RETURNING` whether this was that result is what tells the job's
    // `tasks_completed` counter that a task has actually *reached* completed.
    // A task makes that transition exactly once -- a completed task is not
    // dispatched again, and a claim that lapsed before it was submitted is
    // abandoned, so its late submission is refused above -- which is what
    // makes counting on the transition safe rather than approximate. The
    // `COALESCE` and the `= 1` cannot matter under one slot: they are cheap
    // defence against a counter that drifted, not a second result.
    let task_completed = sqlx::query_scalar::<_, bool>(
        "UPDATE tasks t
         SET accepted_count = t.accepted_count + 1,
             active_claim_count = GREATEST(t.active_claim_count - 1, 0),
             state = 'completed'::task_state,
             completed_at = COALESCE(t.completed_at, now())
         WHERE t.id = $1
         RETURNING t.accepted_count = 1",
    )
    .bind(task_id)
    .fetch_one(&mut *tx)
    .await?;

    // The contributor's own running totals, which are what the leaderboards
    // read instead of summing this identity's claims: this claim, the time it
    // was held, and the move generations it reported -- this claim's own, not
    // what it added to the job's progress (`progress`, which counts an
    // opening rack analysed again for consensus once). One
    // statement, on the row the identity already owns. Deliberately not rolled
    // back by account deletion: the account is anonymized in place and keeps
    // its claims, so no donated compute is lost. `purge_job` and `delete_job`
    // *do* decrement them, because unlike the counters on `jobs` these span
    // every job the identity ever worked on.
    let (table, key, id) = match (identity.user_id(), identity.anon_uuid()) {
        (Some(user_id), _) => ("users", "id", user_id),
        (None, Some(uuid)) => ("anonymous_workers", "uuid", uuid),
        (None, None) => return Err(AppError::internal("a submission with no identity")),
    };
    sqlx::query(&format!(
        "UPDATE {table} SET tasks_completed = tasks_completed + 1,
                            compute_ms = compute_ms + $2,
                            movegens = movegens + $3,
                            last_completed_at = now()
         WHERE {key} = $1"
    ))
    .bind(id)
    .bind(compute_ms)
    .bind(movegens)
    .execute(&mut *tx)
    .await?;

    // The job's running progress totals, in one statement and last: it takes
    // the job's row lock, which every claim for the job also takes (last, in
    // `issue_claim`), so it is held from here to the commit and no longer.
    // They were two separate updates, the first made while storing the result
    // -- a claim for the job then waited on this whole transaction.
    //
    // `last_completed_at` rides along. Every accepted submission completes its
    // task, so every one takes the lock regardless -- which is also what ends
    // a run of tasks that hit the time limit (`time_limit_streak`, and when
    // the next began, `record_time_limit`): a completed task shows the job's
    // batch fits the limit.
    //
    // So do the claim's `movegens` and `compute_ms`, the same figures its
    // contributor was credited with above: the job's share of the
    // contributors' totals, kept here rather than summed from the claims on
    // every view, at no lock this statement did not already take.
    {
        sqlx::query(
            "UPDATE jobs SET games_completed = games_completed + $2,
                             racks_analyzed = racks_analyzed + $3,
                             tasks_completed = tasks_completed + $4,
                             racks_settled = racks_settled + $5,
                             racks_without_consensus = racks_without_consensus + $6,
                             movegens = movegens + $7,
                             compute_ms = compute_ms + $8,
                             time_limit_streak = 0, time_limit_streak_since = now(),
                             last_completed_at = now()
             WHERE id = $1
               AND ($2 <> 0 OR $3 <> 0 OR $4 <> 0 OR $5 <> 0 OR $6 <> 0 OR $7 <> 0 OR $8 <> 0
                    OR last_completed_at IS NULL
                    OR last_completed_at < now() - interval '1 minute')",
        )
        .bind(job_id)
        .bind(progress.games_completed)
        .bind(progress.racks_analyzed)
        .bind(i64::from(task_completed))
        .bind(progress.racks_settled)
        .bind(progress.racks_without_consensus)
        .bind(movegens)
        .bind(compute_ms)
        .execute(&mut *tx)
        .await?;
    }

    // Ratings are deliberately not touched here. A fit is global to a rating
    // pool and nothing in the submission path depends on it, so it runs on a
    // periodic sweep (see ratings::recompute_stale) rather than inside every
    // result transaction.
    //
    // No audit row either: the claim, now `completed` with its
    // `completed_at`, and the stored result say everything a
    // `result.submitted` row said, and the row was a write per submission on
    // the path a worker waits on.

    tx.commit().await?;
    // The stored result is out of memory's way; the finish check below does
    // not need the turn.
    drop(turn);

    // The result is committed; nothing below can un-accept it. Failing the
    // request now would tell the worker to retry a submission that already
    // landed, so a failure here is logged. The next submission's check picks
    // the job up -- or, when this was the last, the first claim to find the
    // job with nothing left to hand out (`finish_idle_job`).
    //
    // `job` is the row read before the transaction above, so before this
    // result was stored and before the finish check reads any result --
    // which is the order `complete_unless_purged`'s witness needs -- and it
    // is reused rather than read again on the path the worker waits on.
    if let Err(err) = after_submission(&state, &job, purges_before).await {
        tracing::error!(job_id = %job_id, error = %err.message, "post-submission bookkeeping failed");
    }

    Ok(Json(ResultAck { accepted: true }))
}

/// Everything that has to happen after a result lands, split by whether the
/// submitting worker has to wait for it.
///
/// **Inline:** the finish conditions. The match test gates whether the job keeps
/// dispatching, so it is evaluated on every submission and the aggregates it
/// needs are read once, here.
///
/// **Spawned:** the live stats payload. It is display-only -- nothing in the
/// claim path reads a statistic -- and it is the most expensive thing in this
/// path, several aggregates over the job's whole history. Building it before
/// answering the worker made the next claim wait on a dashboard nobody may
/// have open. It is coalesced per job (`sse::begin_push`), so a busy job
/// builds one payload at a time rather than one per submission, and they stay
/// ordered because one task issues them.
async fn after_submission(state: &AppState, job: &Job, purges_before: u64) -> AppResult<()> {
    let job_id = job.id;

    // Leave generation finishes in its own transition and has no finish
    // condition here, so it skips the in-flight query `should_check_finish`
    // would otherwise run on seven submissions out of eight.
    //
    // `job.status` is as of the submit transaction. A job deactivated or
    // completed since is guarded by `complete_unless_purged`'s own predicate,
    // so a stale `active` here costs a check and never a wrong write.
    let finished = if job.status == JobStatus::Active
        && job.job_type != JobType::LeaveGeneration
        && should_check_finish(state, job_id).await?
    {
        finish_condition_met(state, job).await?
    } else {
        None
    };
    if let Some(finish) = finished {
        complete_finished(state, job, finish, purges_before).await?;
    }

    // Checked here so a job nobody is watching costs nothing at all; the
    // payload itself is built off this request.
    if state.sse.has_subscribers(job_id) && state.sse.begin_push(job_id) {
        let state = state.clone();
        tokio::spawn(async move { push_stats_until_idle(&state, job_id).await });
    }
    Ok(())
}

/// Completes `job`, whose finish condition `finish_condition_met` found met,
/// unless it was purged since `job` and `purges_before` were read.
async fn complete_finished(
    state: &AppState,
    job: &Job,
    finish: crate::jobs::Finish,
    purges_before: u64,
) -> AppResult<bool> {
    let job_id = job.id;
    // `job` was loaded before the results were read, which is what lets
    // its `claims_issued` tell a purge in between from no purge at all.
    let purged_since = || {
        state.dispatch_holds.claims_holds_taken(job_id) != purges_before
            || state.dispatch_holds.claims_held(job_id)
    };
    let completed =
        crate::jobs::complete_unless_purged(&state.pool, job_id, job.claims_issued, finish, purged_since)
            .await?;
    if completed {
        tracing::info!(job_id = %job_id, "job auto-completed");
        // No submission is coming to push this to open pages.
        push_after_change(state, job_id);
        // Nothing checks a completed job. A consensus edit that reopens it
        // starts its counters afresh.
        state.finish_checks.forget(job_id);
    }
    Ok(completed)
}

/// The finish check for a games, pairs or opening-rack job that just answered
/// a claim with nothing (see `FinishCheckCounters::should_check_idle`).
///
/// Only a submission to an active job checks the finish condition, so a job
/// whose last results landed while it was inactive -- deactivated with its
/// final tasks out -- or whose last check failed stayed active with nothing to
/// hand out and nothing coming in, at its allocation, for good. With no claim
/// in flight, nothing else will ever check it; with one, that claim's
/// submission will.
pub(crate) async fn finish_idle_job(state: &AppState, job_id: Uuid) -> AppResult<bool> {
    // Read before the job and its results, as a submission reads it; see
    // `complete_unless_purged`.
    let purges_before = state.dispatch_holds.claims_holds_taken(job_id);
    let job = jobstats::load_job(&state.pool, job_id).await?;
    if job.status != JobStatus::Active || job.job_type == JobType::LeaveGeneration {
        return Ok(false);
    }
    let in_flight: bool =
        sqlx::query_scalar(JOB_HAS_OPEN_CLAIM).bind(job_id).fetch_one(&state.pool).await?;
    if in_flight {
        return Ok(false);
    }
    match finish_condition_met(state, &job).await? {
        Some(finish) => complete_finished(state, &job, finish, purges_before).await,
        None => Ok(false),
    }
}

/// Build and publish the job's stats, then wait out the interval, and go round
/// again if anything asked meanwhile. Owned by one task per job, so pushes never
/// overtake each other, and at most one build per interval per job.
async fn push_stats_until_idle(state: &AppState, job_id: Uuid) {
    loop {
        // Reloaded each round rather than carried in: the status may have
        // changed since the submission that asked for this, and a payload
        // saying `active` for a job that just completed is exactly the
        // staleness the dashboard would notice.
        // On the display pool: this is a dashboard payload, and must not take
        // a connection from the pool the submission that asked for it used.
        // Built fresh -- this is what submissions asked for -- and kept, so
        // the page and new subscribers read it rather than build it. A build
        // an admin action (or a newer build) superseded while it ran is not
        // sent: it would put the pre-action status back on every open page;
        // it is built again instead, a bounded number of times.
        for _ in 0..3 {
            // An urgent ask made before this build starts is reflected by it
            // (every ask forgets the cached payload first), so its wake-up is
            // spent here. One left after the build belongs to a change the
            // published payload may lack, and skips the cool-down, as it
            // should. Drained after the publish instead, a third superseded
            // build's change waited out the whole interval.
            if let Some(urgent) = state.sse.urgent(job_id) {
                let _ = futures::FutureExt::now_or_never(urgent.notified());
            }
            let built = jobstats::refresh_payload(
                &state.read_pool,
                job_id,
                state.cfg.stats_cache,
                state.cfg.contributors_cache,
            )
            .await;
            match built {
                Ok(Some(payload)) => {
                    state.sse.publish(job_id, payload);
                    break;
                }
                Ok(None) => continue,
                // Deleted since the push was asked for: nothing to send, and
                // nothing wrong -- and nothing more to push, ever.
                Err(err) if err.status == axum::http::StatusCode::NOT_FOUND => {
                    state.sse.abandon_push(job_id);
                    return;
                }
                Err(err) => {
                    tracing::warn!(
                        job_id = %job_id, error = %err.message, "building live job stats failed"
                    );
                    break;
                }
            }
        }
        // The cool-down comes after every build, with the push still in
        // flight, so a submission meanwhile only marks it to go round again.
        // Paused only when a submission had arrived during the build, a job
        // whose submissions came slower than a build was rebuilt from scratch
        // for each one -- six full builds in two seconds under a ten-second
        // interval (thirty-second audit). An admin's change cuts the wait
        // short: its pages should not show the job active for ten seconds more.
        let interval = MIN_STATS_PUSH_INTERVAL.max(state.cfg.stats_cache);
        if let Some(urgent) = state.sse.urgent(job_id) {
            tokio::select! {
                _ = tokio::time::sleep(interval) => {}
                _ = urgent.notified() => {}
            }
        }
        if !state.sse.end_push(job_id) {
            return;
        }
    }
}

/// Sends open pages the job's stats after a change no submission pushes: an
/// admin's activate, deactivate, complete, purge or merge. Without it an open
/// page went on showing the job active after it was deactivated, until
/// reloaded -- no submission would come to push the change.
pub(crate) fn push_after_change(state: &AppState, job_id: Uuid) {
    jobstats::forget(job_id);
    if state.sse.has_subscribers(job_id) && state.sse.begin_urgent_push(job_id) {
        let state = state.clone();
        tokio::spawn(async move { push_stats_until_idle(&state, job_id).await });
    }
}

/// The shortest gap between two live stats pushes for one job, when
/// `Config::stats_cache` is shorter still. The dashboard lags a busy job by
/// the longer of the two.
const MIN_STATS_PUSH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// Whether this submission is the one that evaluates the job's finish
/// conditions.
///
/// Every `TEST_CHECK_EVERY`th, which bounds how much work a job can do past its
/// stopping point at `TEST_CHECK_EVERY - 1` tasks — see the constant for why
/// the first several of those cost nothing.
///
/// **Plus, unconditionally, when this job has nothing left in flight.** The
/// check is triggered *by* submissions, so a job whose contributors all stop
/// between checks would not be evaluated again until work resumed — which for a
/// job that has already reached its stopping point means never, leaving it
/// `active` and holding its allocation. [`JOB_HAS_OPEN_CLAIM`] is
/// bounded by the number of claims open across the fleet, not by anything that
/// grows with the job, and it is only reached when the debounce would otherwise
/// skip.
async fn should_check_finish(state: &AppState, job_id: Uuid) -> AppResult<bool> {
    if state.finish_checks.should_check(job_id) {
        return Ok(true);
    }
    let in_flight: bool =
        sqlx::query_scalar(JOB_HAS_OPEN_CLAIM).bind(job_id).fetch_one(&state.pool).await?;
    Ok(!in_flight)
}

/// Whether the job has a claim open: the finish checks' "anything still in
/// flight", and an export's of a completed job.
///
/// Asked of `task_claims` alone, through its own `job_id` (copied from the
/// task at claim time and never changed), not by joining `tasks` for the job:
/// that walked every claim open in the fleet with a `tasks` probe each until
/// one was this job's -- all of them for a job whose last claims are landing,
/// the very submissions that decide it -- and without statistics (after a
/// restore, before ANALYZE) Postgres turned it round into a scan of every task
/// the job ever had: 311 ms at 250,000. This way it is the open-claims index
/// and those claims' rows, bounded by the fleet's open claims, with or without
/// statistics; the export's final check, the job list's `stalled` and leave
/// generation's in-flight reads ask the same way. Public so a test can check
/// its plan (`I-STATS-9k`).
pub const JOB_HAS_OPEN_CLAIM: &str =
    "SELECT EXISTS (SELECT 1 FROM task_claims c WHERE c.job_id = $1 AND c.state = 'claimed')";

/// Whether the job is done: for a games or pairs job with a match test, its
/// decision (only after `min_units`) or the hard cap; for one without, its
/// target of `max_units` played; for opening racks, an exhausted and fully
/// completed rack space.
///
/// `None` while the job goes on. `Some` when it is done, saying what on --
/// for a job with a test the verdict and the units it had, which the
/// completion stores: later results move the live interval, but not what was
/// decided.
async fn finish_condition_met(state: &AppState, job: &Job) -> AppResult<Option<crate::jobs::Finish>> {
    use crate::jobs::Finish;
    Ok(match job.job_type {
        JobType::Games | JobType::GamePairs => {
            jobstats::game_stats(&state.pool, job).await?.and_then(|games| match games.test {
                Some(test) => {
                    test.status.is_finished().then_some(Finish::Test(test, games.units_completed))
                }
                // The same count the cap gates on for a job with a test, so a
                // job stops at the same point with the test on or off.
                None => (games.units_completed >= games.max_units as u64)
                    .then_some(Finish::ReachedTarget),
            })
        }
        JobType::OpeningRack => {
            // Tasks are generated on demand, so "all tasks complete" is not
            // enough -- it is trivially true before anything is dispatched.
            // The job is done once every rack is settled: analysed, and, for a
            // job seeking a consensus, agreed on or analysed its most times.
            // A rack settles in the transaction that stores its analysis, so
            // the running count is exact.
            sqlx::query_scalar::<_, bool>(OPENING_RACK_FINISHED)
                .bind(job.id)
                .fetch_optional(&state.pool)
                .await?
                .unwrap_or(false)
                .then_some(Finish::RacksAnalysed)
        }
        // Leave generation completes in `run_transition` once the final
        // generation is aggregated.
        JobType::LeaveGeneration => None,
    })
}

/// Whether an opening-rack job is done: every rack settled, at least one task
/// made, and none still out -- nothing `available` (a reissue, or a declined
/// task, waiting to go out again) and no claim open. A task not completed is
/// one or the other: `available`, or `claimed` with exactly one open claim
/// (`task_claims_one_slot_idx`).
///
/// Asked through indexes bounded by the job's front, its queue and the
/// fleet's open claims (`tasks_seed_unique_idx`, `tasks_queue_idx`,
/// `task_claims_open_idx`), not as `EXISTS` over the job's tasks and
/// `NOT EXISTS (... state <> 'completed')`: both were planned as sequential
/// scans of `tasks`, every job's history, the second reading the whole table
/// exactly when the job was done. 395-414 ms at 3.2 million tasks, on the
/// submission that settles the job's last rack, before its worker is
/// answered; 0.3 ms this way. "Any task at all" is a scalar subquery in seed
/// order, not `EXISTS`, which Postgres would plan the same way again.
/// Public so a test can check its plan (`I-STATS-9j`).
pub const OPENING_RACK_FINISHED: &str = "SELECT j.racks_settled >= c.total_racks
        AND (SELECT 1 FROM tasks t WHERE t.job_id = j.id ORDER BY t.seed LIMIT 1) IS NOT NULL
        AND NOT EXISTS (SELECT 1 FROM tasks t WHERE t.job_id = j.id AND t.state = 'available')
        AND NOT EXISTS (SELECT 1 FROM task_claims k
                        WHERE k.job_id = j.id AND k.state = 'claimed')
     FROM jobs j JOIN job_opening_rack_config c ON c.job_id = j.id
     WHERE j.id = $1";

// ---------------------------------------------------------------------------

/// The worker API is a cross-repo boundary: birdtest serves it and MAGPIE's
/// `contribute` command speaks it, released independently. `contract-fixtures/`
/// holds one committed example of each message either side has to produce or
/// read; these tests are what make those files load-bearing on this side, so a
/// field renamed here fails a test rather than a contributor's run.
///
/// Client → server messages are checked by parsing the fixture into the type
/// that actually handles the request. Server → client messages are checked by
/// key structure rather than byte equality: fields are still free to move
/// before the first release, so pinning exact bytes would make every additive
/// change a fixture edit, but a *renamed* or *dropped* field is exactly what
/// this needs to catch.
#[cfg(test)]
mod movegens_tests {
    use super::movegens_of;
    use serde_json::json;

    #[test]
    fn movegens_is_a_whole_number_in_i64_and_every_refusal_names_it() {
        assert_eq!(movegens_of(Some(&json!(0))).unwrap(), 0);
        assert_eq!(movegens_of(Some(&json!(i64::MAX))).unwrap(), i64::MAX);
        for bad in [None, Some(json!(null)), Some(json!(-1)), Some(json!(1.5)),
                    Some(json!(u64::MAX)), Some(json!("12")), Some(json!([1]))] {
            let err = movegens_of(bad.as_ref()).expect_err(&format!("{bad:?} is refused"));
            assert!(err.message.starts_with("movegens "), "{bad:?}: {}", err.message);
        }
        assert!(movegens_of(None).unwrap_err().message.contains("MAGPIE build"));
    }
}

#[cfg(test)]
mod contract_fixtures {
    use super::*;
    use serde_json::{json, Value};

    /// The set of keys at every level, as a comparable tree. Values are
    /// ignored; only shape matters.
    fn shape(v: &Value) -> Value {
        match v {
            Value::Object(map) => Value::Object(
                map.iter().map(|(k, v)| (k.clone(), shape(v))).collect(),
            ),
            // An array's elements must agree, so the first one stands for
            // all. An array of scalars pins nothing whether it is empty or
            // not, since a scalar carries no field names -- and that
            // distinction is load-bearing here: a `magpie_too_old` shutdown
            // legitimately has an empty `required_tarball_dates` where a
            // `data_out_of_date` one does not.
            Value::Array(items) => match items.first() {
                Some(first) if first.is_object() || first.is_array() => json!([shape(first)]),
                _ => json!([]),
            },
            _ => Value::Null,
        }
    }

    fn assert_same_shape(fixture: &Value, produced: &Value, what: &str) {
        assert_eq!(
            shape(fixture),
            shape(produced),
            "{what}: contract-fixtures/ and the wire type disagree on field names.\n\
             Update both repositories together, or the fixture is now a lie."
        );
    }

    #[test]
    fn claim_request_parses_as_a_claim_body() {
        let body: ClaimBody =
            serde_json::from_str(include_str!("../../../contract-fixtures/claim-request.json"))
                .expect("claim-request.json no longer parses as ClaimBody");
        assert_eq!(body.magpie_version, "1.4.0");
        assert_eq!(body.unsupported_jobs.len(), 1);
        // A default build's, which the server dispatches to.
        assert!(unsupported_build(body.board_dim, body.rack_size).is_none());
    }

    /// C-10
    #[test]
    fn decline_parses_as_a_decline_body() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../contract-fixtures/decline-missing-data.json"
        ))
        .unwrap();
        let body: DeclineBody = serde_json::from_value(fixture.clone())
            .expect("decline-missing-data.json no longer parses as DeclineBody");
        assert_eq!(body.reason, "missing_data");
        // One file absent entirely and one present with the wrong bytes: the
        // two cases `actual` exists to tell apart.
        assert_eq!(body.missing.len(), 2);
        assert!(body.missing.iter().any(|m| m.actual.is_none()));
        assert!(body.missing.iter().any(|m| m.actual.is_some()));

        // MAGPIE leaves `actual` out for a file it did not find rather than
        // writing the fixture's null (its test checks it builds this body
        // otherwise key for key): the absence reads the same.
        let mut magpie = fixture;
        for entry in magpie["missing"].as_array_mut().unwrap() {
            if entry["actual"].is_null() {
                entry.as_object_mut().unwrap().remove("actual");
            }
        }
        let theirs: DeclineBody = serde_json::from_value(magpie).unwrap();
        assert_eq!(
            theirs.missing.iter().map(|m| m.actual.clone()).collect::<Vec<_>>(),
            body.missing.iter().map(|m| m.actual.clone()).collect::<Vec<_>>()
        );
    }

    // Captured from a real `magpie contribute` exchange by
    // scripts/capture_contract.py (see contract-fixtures/README.md), where the
    // three above were written by hand.
    const GAME_PAIRS_ASSIGNMENT: &str =
        include_str!("../../../contract-fixtures/assignment-game-pairs.json");
    const ANON_UUID_ASSIGNMENT: &str =
        include_str!("../../../contract-fixtures/anon-uuid-assignment.json");
    const EXPECTED_DATA: &str = include_str!("../../../contract-fixtures/expected-data.json");
    const HEARTBEAT: &str = include_str!("../../../contract-fixtures/heartbeat.json");
    const RESULT_GAMES: &str = include_str!("../../../contract-fixtures/result-games.json");
    const RESULT_GAME_PAIRS: &str =
        include_str!("../../../contract-fixtures/result-game-pairs.json");
    // Written by hand in MAGPIE's key layout, which MAGPIE's own test checks
    // its output against (see contract-fixtures/README.md).
    const RESULT_GAMES_INFERENCE: &str =
        include_str!("../../../contract-fixtures/result-games-inference.json");
    const RESULT_OPENING_RACK: &str =
        include_str!("../../../contract-fixtures/result-opening-rack.json");
    const RESULT_LEAVE_GENERATION: &str =
        include_str!("../../../contract-fixtures/result-leave-generation.json");

    /// Written by hand: a PlayChooser player with all three data tables
    /// against a simmer that steers its inferences.
    const PLAY_CHOOSER_ASSIGNMENT: &str =
        include_str!("../../../contract-fixtures/assignment-games-play-chooser.json");

    const OPENING_RACK_CANDIDATES_ASSIGNMENT: &str =
        include_str!("../../../contract-fixtures/assignment-opening-rack-candidates.json");

    /// A reissue's request names its candidates, one list per rack, and a
    /// first pass's names none: the key is left out rather than sent null,
    /// so a first-pass request is what it was before reissues sent them.
    #[test]
    fn a_reissue_carries_one_candidate_list_per_rack() {
        let value: Value = serde_json::from_str(OPENING_RACK_CANDIDATES_ASSIGNMENT).unwrap();
        let TaskRequest::OpeningRack(request) = serde_json::from_value(value["task_request"].clone()).unwrap()
        else {
            panic!("assignment-opening-rack-candidates.json is an opening_rack assignment");
        };
        let candidates = request.candidates.as_ref().expect("a reissue sends candidates");
        assert_eq!(candidates.len(), request.racks.len());
        assert!(candidates.iter().all(|moves| !moves.is_empty()));

        let first_pass = include_str!("../../../contract-fixtures/assignment-opening-rack.json");
        let value: Value = serde_json::from_str(first_pass).unwrap();
        assert!(value["task_request"].get("candidates").is_none());
        let TaskRequest::OpeningRack(request) = serde_json::from_value(value["task_request"].clone()).unwrap()
        else {
            panic!("assignment-opening-rack.json is an opening_rack assignment");
        };
        assert!(request.candidates.is_none());
        let written = serde_json::to_value(TaskRequest::OpeningRack(request)).unwrap();
        assert!(written.get("candidates").is_none(), "{written}");
    }

    #[test]
    fn assignments_carry_a_task_request_this_build_understands() {
        for (name, fixture) in [
            ("games", include_str!("../../../contract-fixtures/assignment-games.json")),
            (
                "opening-rack",
                include_str!("../../../contract-fixtures/assignment-opening-rack.json"),
            ),
            ("opening-rack-candidates", OPENING_RACK_CANDIDATES_ASSIGNMENT),
            (
                "leave-generation",
                include_str!("../../../contract-fixtures/assignment-leave-generation.json"),
            ),
            ("game-pairs", GAME_PAIRS_ASSIGNMENT),
            ("games-play-chooser", PLAY_CHOOSER_ASSIGNMENT),
            ("anon-uuid", ANON_UUID_ASSIGNMENT),
        ] {
            let value: Value = serde_json::from_str(fixture).unwrap();
            let request: TaskRequest =
                serde_json::from_value(value["task_request"].clone())
                    .unwrap_or_else(|e| panic!("assignment-{name}.json task_request: {e}"));
            // Round-trips: the client reads what the server would have written.
            assert_same_shape(
                &value["task_request"],
                &serde_json::to_value(&request).unwrap(),
                &format!("assignment-{name} task_request"),
            );
        }
    }

    /// A digest list with one entry of each kind, as the server builds one.
    fn expected_data() -> ExpectedData {
        ExpectedData {
            algorithm: "sha256",
            files: std::sync::Arc::new(vec![crate::jobs::ExpectedFile {
                role: "kwg".into(),
                name: "NWL23".into(),
                path: "lexica/NWL23.kwg".into(),
                sha256: "3e74af98".into(),
                tarball_date: Some("20251004".into()),
                bytes: 4_719_596,
                sources: vec![crate::jobs::input_source("3e74af98")],
            }]),
            derived: std::sync::Arc::new(vec![crate::derived::ExpectedDerived {
                role: "wmp".into(),
                name: "NWL23".into(),
                sha256: "214a46d7".into(),
                builder: "wmp-1".into(),
                build_target: "nehalem".into(),
                bytes: 104_000_000,
            }]),
        }
    }

    /// The envelope the server would send around `fixture`'s own request.
    fn envelope_for(fixture: &Value, worker_uuid: Option<Uuid>) -> Value {
        let request: TaskRequest =
            serde_json::from_value(fixture["task_request"].clone()).unwrap();
        let mut expected_data = expected_data();
        // A job that needs no derived file says so with an empty list; the
        // fixture decides which of the two this envelope is.
        if fixture["expected_data"]["derived"] == serde_json::json!([]) {
            expected_data.derived = std::sync::Arc::new(Vec::new());
        }
        serde_json::to_value(TaskAssignment {
            claim_token: Uuid::nil(),
            job_id: Uuid::nil(),
            job_name: "a job".into(),
            max_task_seconds: 3600,
            task_request: request,
            min_magpie_version: "1.4.0".into(),
            expected_data,
            worker_uuid,
        })
        .unwrap()
    }

    #[test]
    fn the_assignment_envelope_matches_what_the_server_sends() {
        for (name, fixture) in [
            ("games", include_str!("../../../contract-fixtures/assignment-games.json")),
            ("game-pairs", GAME_PAIRS_ASSIGNMENT),
            ("games-play-chooser", PLAY_CHOOSER_ASSIGNMENT),
            (
                "opening-rack",
                include_str!("../../../contract-fixtures/assignment-opening-rack.json"),
            ),
            (
                "leave-generation",
                include_str!("../../../contract-fixtures/assignment-leave-generation.json"),
            ),
        ] {
            let fixture: Value = serde_json::from_str(fixture).unwrap();
            // Absent from both: it is sent only to a worker that arrived with
            // no identity at all, which these did not.
            assert_same_shape(
                &fixture,
                &envelope_for(&fixture, None),
                &format!("assignment-{name} envelope"),
            );
        }
    }

    /// C-11: every assignment names its job and states its time limit, a whole
    /// number of seconds within what the settings allow; a games or pairs
    /// request states its threading mode, `igp` or `pgp`, and no other request
    /// does.
    #[test]
    fn every_assignment_names_its_job_its_time_limit_and_a_games_threading_mode() {
        for (name, fixture) in [
            ("games", include_str!("../../../contract-fixtures/assignment-games.json")),
            (
                "opening-rack",
                include_str!("../../../contract-fixtures/assignment-opening-rack.json"),
            ),
            (
                "leave-generation",
                include_str!("../../../contract-fixtures/assignment-leave-generation.json"),
            ),
            ("game-pairs", GAME_PAIRS_ASSIGNMENT),
            ("games-play-chooser", PLAY_CHOOSER_ASSIGNMENT),
            ("anon-uuid", ANON_UUID_ASSIGNMENT),
        ] {
            let value: Value = serde_json::from_str(fixture).unwrap();
            let job_name = value["job_name"].as_str().unwrap_or_else(|| panic!("{name}: no job_name"));
            assert!(!job_name.is_empty(), "{name}");
            let limit = value["max_task_seconds"].as_i64().unwrap_or_else(|| panic!("{name}: no max_task_seconds"));
            assert!((600..=86_400).contains(&limit), "{name}: {limit}");
            let request: TaskRequest = serde_json::from_value(value["task_request"].clone()).unwrap();
            match request {
                TaskRequest::Games(r) | TaskRequest::GamePairs(r) => {
                    assert!(matches!(r.threading_mode.as_str(), "igp" | "pgp"), "{name}");
                }
                _ => assert!(value["task_request"].get("threading_mode").is_none(), "{name}"),
            }
        }
    }

    /// C-14: every player in an assignment states `sim_finish`, `lamc` and
    /// `rlamc` -- set for a simmer, each search `{"enabled": false}` or on
    /// with every setting, and null for a player with no plies -- and a games or
    /// pairs request `autoplay_static_bag`, no other request type one. The
    /// games fixture's simmer has all three on, a deeper RLAMC included, so
    /// every key MAGPIE 0.2.0 reads is in a fixture.
    #[test]
    fn every_player_states_its_rollout_search_and_games_their_static_bag() {
        let lamc_keys = [
            "enabled", "pool_size", "keep", "seed_plays", "shallow_samples", "max_rounds",
            "stable_rounds", "explore_share", "max_universe", "max_evaluated", "max_bag",
            "num_finalists", "static_finalists", "refine", "skip_twins", "length_scale", "ucb_beta",
            "features",
        ];
        let level_keys = [
            "last_ply", "num_candidates", "num_samples", "horizon_plies", "margin", "decision_cache",
            "search", "pool_size", "rounds", "finish",
        ];
        let keys = |v: &Value| -> Vec<String> {
            let mut keys: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            keys
        };
        let sorted = |k: &[&str]| -> Vec<String> {
            let mut k: Vec<String> = k.iter().map(|s| s.to_string()).collect();
            k.sort();
            k
        };
        let mut seen_on = (false, false, false);
        for (name, fixture) in [
            ("games", include_str!("../../../contract-fixtures/assignment-games.json")),
            ("opening-rack", include_str!("../../../contract-fixtures/assignment-opening-rack.json")),
            ("opening-rack-candidates", OPENING_RACK_CANDIDATES_ASSIGNMENT),
            ("leave-generation", include_str!("../../../contract-fixtures/assignment-leave-generation.json")),
            ("game-pairs", GAME_PAIRS_ASSIGNMENT),
            ("games-play-chooser", PLAY_CHOOSER_ASSIGNMENT),
            ("anon-uuid", ANON_UUID_ASSIGNMENT),
        ] {
            let value: Value = serde_json::from_str(fixture).unwrap();
            let request = &value["task_request"];
            match request["job_type"].as_str().unwrap() {
                "games" | "game_pairs" => {
                    let bag = request["autoplay_static_bag"].as_i64().unwrap_or_else(|| panic!("{name}"));
                    assert!((0..=100).contains(&bag), "{name}: {bag}");
                }
                _ => assert!(request.get("autoplay_static_bag").is_none(), "{name}"),
            }
            let players = request.as_object().unwrap().iter().filter(|(k, _)| k.starts_with("player"));
            for (seat, player) in players {
                let what = format!("{name} {seat}");
                if player["num_plies"].as_i64().unwrap() == 0 {
                    for key in ["sim_finish", "lamc", "rlamc"] {
                        assert!(player.get(key).is_some_and(Value::is_null), "{what}: {key}");
                    }
                    continue;
                }
                seen_on.0 |= player["sim_finish"].as_bool().unwrap_or_else(|| panic!("{what}"));
                let lamc = &player["lamc"];
                if lamc["enabled"] == json!(true) {
                    seen_on.1 = true;
                    assert_eq!(keys(lamc), sorted(&lamc_keys), "{what} lamc");
                } else {
                    assert_eq!(lamc, &json!({ "enabled": false }), "{what}");
                }
                let rlamc = &player["rlamc"];
                if rlamc["enabled"] == json!(true) {
                    seen_on.2 = true;
                    assert_eq!(keys(rlamc), sorted(&["enabled", "depth", "pre_endgame", "levels"]), "{what}");
                    let levels = rlamc["levels"].as_array().unwrap();
                    assert_eq!(levels.len() as i64, rlamc["depth"].as_i64().unwrap(), "{what}");
                    for level in levels {
                        assert_eq!(keys(level), sorted(&level_keys), "{what} level");
                    }
                } else {
                    assert_eq!(rlamc, &json!({ "enabled": false }), "{what}");
                }
            }
        }
        assert_eq!(seen_on, (true, true, true), "a fixture turns each on");
    }

    /// C-15: every player in an assignment states `opening_book`, and no
    /// fixture's player has one: a fixture is a task MAGPIE's tests run, and
    /// no test machine holds a 1.3 GB book. A book's name is a string, and
    /// its bytes an `expected_data` file of role `book` with no tarball and
    /// no source, which is what an assignment carries for one (`I-BOOK-*`).
    #[test]
    fn every_player_states_its_opening_book() {
        for (name, fixture) in [
            ("games", include_str!("../../../contract-fixtures/assignment-games.json")),
            ("opening-rack", include_str!("../../../contract-fixtures/assignment-opening-rack.json")),
            ("opening-rack-candidates", OPENING_RACK_CANDIDATES_ASSIGNMENT),
            ("leave-generation", include_str!("../../../contract-fixtures/assignment-leave-generation.json")),
            ("game-pairs", GAME_PAIRS_ASSIGNMENT),
            ("games-play-chooser", PLAY_CHOOSER_ASSIGNMENT),
            ("anon-uuid", ANON_UUID_ASSIGNMENT),
        ] {
            let value: Value = serde_json::from_str(fixture).unwrap();
            let request = &value["task_request"];
            let players = request.as_object().unwrap().iter().filter(|(k, _)| k.starts_with("player"));
            for (seat, player) in players {
                assert!(player.get("opening_book").is_some_and(Value::is_null), "{name} {seat}");
            }
        }

        let book = crate::opening_book::OpeningBookPin::from(&crate::opening_book::BOOKS[0]);
        let file = crate::jobs::ExpectedFile {
            role: crate::opening_book::ROLE.into(),
            name: book.name.clone(),
            path: book.path(),
            sha256: book.sha256.clone(),
            tarball_date: None,
            bytes: book.bytes,
            sources: Vec::new(),
        };
        assert_eq!(
            serde_json::to_value(file).unwrap(),
            json!({
                "role": "book", "name": "CSW24", "path": "books/CSW24.obk",
                "sha256": crate::opening_book::BOOKS[0].sha256, "tarball_date": null,
                "bytes": 1_305_489_072_i64, "sources": [],
            })
        );
    }

    /// C-16: a PlayChooser player states its book, whose bytes are not among
    /// the files the job pins, a budget and what PlayChooser reads, and none
    /// of what PlayChooser decides; a simmer states its steering when it is
    /// on; and every table a player names is a pinned file of that role. The
    /// floor is the build that reads all of it. No other fixture's player has
    /// any of the five keys, so a request without them is what it was.
    #[test]
    fn a_play_chooser_assignment_states_its_budget_book_and_tables() {
        let new_keys = ["play_chooser", "inference_steer", "pat", "inference_temperatures", "peg_adjust"];
        let value: Value = serde_json::from_str(PLAY_CHOOSER_ASSIGNMENT).unwrap();
        assert_eq!(value["min_magpie_version"], crate::play_chooser::MIN_MAGPIE_VERSION.to_string());
        let request = &value["task_request"];
        assert_eq!(request["threading_mode"], "igp");

        let chooser = &request["player1"];
        assert_eq!(chooser["play_chooser"], json!({ "book": "CSW24" }));
        for key in ["movegens_per_move", "win_pct_model", "utility_w_winpct", "utility_w_spread",
                    "utility_spread_scale", "inference_margin"] {
            assert!(!chooser[key].is_null(), "{key}");
        }
        for key in ["num_plies", "endgame_plies", "peg_max_bag"] {
            assert_eq!(chooser[key], 0, "{key}");
        }
        for key in ["max_iterations", "stopping_pct", "use_inference", "time_limit_secs",
                    "min_play_iterations", "threshold", "sampling_rule", "sim_finish", "lamc", "rlamc",
                    "opening_book"] {
            assert!(chooser.get(key).is_some_and(Value::is_null), "{key}");
        }
        assert!(chooser.get("inference_steer").is_none());

        let simmer = &request["player2"];
        assert!(simmer.get("play_chooser").is_none());
        assert_eq!(simmer["use_inference"], true);
        assert_eq!(
            simmer["inference_steer"],
            json!({ "enabled": true, "racks": 500, "rollouts": 60, "max_bag": 20 })
        );

        let files = value["expected_data"]["files"].as_array().unwrap();
        let pinned = |role: &str, name: &Value| {
            files.iter().any(|f| f["role"] == role && f["name"] == *name && f["sources"][0].is_string())
        };
        for (key, role) in [("pat", "pat"), ("inference_temperatures", "inftemp"), ("peg_adjust", "pegadjust")] {
            assert!(pinned(role, &chooser[key]), "{key}");
        }
        assert!(pinned("inftemp", &simmer["inference_temperatures"]));
        assert!(pinned("winpct", &json!("winpct_english")));
        assert!(files.iter().all(|f| f["role"] != crate::opening_book::ROLE), "the book is not pinned");

        for fixture in [
            include_str!("../../../contract-fixtures/assignment-games.json"),
            include_str!("../../../contract-fixtures/assignment-opening-rack.json"),
            OPENING_RACK_CANDIDATES_ASSIGNMENT,
            include_str!("../../../contract-fixtures/assignment-leave-generation.json"),
            GAME_PAIRS_ASSIGNMENT,
            ANON_UUID_ASSIGNMENT,
        ] {
            let value: Value = serde_json::from_str(fixture).unwrap();
            let request = value["task_request"].as_object().unwrap();
            for (seat, player) in request.iter().filter(|(k, _)| k.starts_with("player")) {
                assert!(new_keys.iter().all(|key| player.get(key).is_none()), "{seat}");
            }
        }
    }

    /// C-12: a decline at the time limit is a token and its reason alone.
    #[test]
    fn a_time_limit_decline_parses_as_a_decline_body() {
        let body: DeclineBody = serde_json::from_str(include_str!(
            "../../../contract-fixtures/decline-time-limit.json"
        ))
        .expect("decline-time-limit.json no longer parses as DeclineBody");
        assert_eq!(body.reason, "time_limit");
        assert!(DECLINE_REASONS.contains(&body.reason.as_str()));
        assert!(body.missing.is_empty());
    }

    #[test]
    fn a_time_limit_reads_as_a_reader_says_it() {
        assert_eq!(limit_text(3600), "1-hour");
        assert_eq!(limit_text(7200), "2-hour");
        assert_eq!(limit_text(5400), "90-minute");
        assert_eq!(limit_text(90), "90-second");
    }

    /// C-2: the pairs assignment is a `game_pairs` request, and only its tag
    /// says so: no flag in the body repeats it.
    #[test]
    fn the_game_pairs_assignment_is_a_pairs_request() {
        let fixture: Value = serde_json::from_str(GAME_PAIRS_ASSIGNMENT).unwrap();
        let request: TaskRequest =
            serde_json::from_value(fixture["task_request"].clone()).unwrap();
        let TaskRequest::GamePairs(pairs) = request else {
            panic!("assignment-game-pairs.json decoded as {request:?}");
        };
        assert!(
            fixture["task_request"].get("game_pairs").is_none(),
            "the tag says it is a pairs request; a flag repeating it could disagree"
        );
        assert!(pairs.num_games > 0);
        assert!(fixture.get("worker_uuid").is_none());
    }

    /// C-9: a first claim with no identity is answered with the identity the
    /// server minted, in an otherwise ordinary assignment.
    #[test]
    fn a_first_claim_is_assigned_a_worker_uuid() {
        let fixture: Value = serde_json::from_str(ANON_UUID_ASSIGNMENT).unwrap();
        let minted: Uuid = serde_json::from_value(fixture["worker_uuid"].clone())
            .expect("anon-uuid-assignment.json carries no worker_uuid");
        // Its job pins no derived file, and says so with an empty list rather
        // than leaving the key out: the shape the fixture pins. (MAGPIE reads
        // the two alike: a player asking for a wordmap or table the list does
        // not pin is refused, `derived_mismatch`.)
        assert_eq!(fixture["expected_data"]["derived"], serde_json::json!([]));
        let envelope = envelope_for(&fixture, Some(minted));
        assert_same_shape(&fixture, &envelope, "anon-uuid-assignment envelope");
        // The value, not only the key: MAGPIE takes an identity only in the
        // fixture's form (8-4-4-4-12 hex digits) and ignores any other, so a
        // server that began sending another form would pass the shape check
        // while every new anonymous worker threw its identity away.
        assert_eq!(envelope["worker_uuid"], fixture["worker_uuid"]);
        let text = fixture["worker_uuid"].as_str().unwrap();
        assert_eq!(text, minted.hyphenated().to_string());
    }

    /// C-8: the digest list on an assignment -- input files and derived ones
    /// -- has the shape the server writes, and pins a derived file.
    #[test]
    fn the_expected_data_block_matches_what_the_server_sends() {
        let fixture: Value = serde_json::from_str(EXPECTED_DATA).unwrap();
        assert_same_shape(
            &fixture,
            &serde_json::to_value(expected_data()).unwrap(),
            "expected-data",
        );
        assert_eq!(fixture["algorithm"], "sha256");
        let derived: Vec<crate::derived::ExpectedDerived> =
            serde_json::from_value(fixture["derived"].clone()).unwrap();
        assert!(!derived.is_empty(), "expected-data.json pins no derived file");
    }

    /// C-7
    #[test]
    fn heartbeat_parses_as_a_heartbeat_body() {
        let body: HeartbeatBody = serde_json::from_str(HEARTBEAT)
            .expect("heartbeat.json no longer parses as HeartbeatBody");
        assert!(!body.claim_token.is_nil());
    }

    /// A result fixture's body, decoded and validated as `store_result`
    /// would a submission of it: the envelope, then the job type's response
    /// type, then its handler's checks. Returns the claim token and record.
    fn submitted<H: crate::jobs::handler::JobHandler>(fixture: &str, what: &str) -> (Uuid, H::Record) {
        let body: ResultBody = serde_json::from_str(fixture)
            .unwrap_or_else(|e| panic!("{what} no longer parses as ResultBody: {e}"));
        // Every task generates moves; a submission reporting none is a client
        // that stopped counting.
        let movegens = movegens_of(body.movegens.as_ref())
            .unwrap_or_else(|e| panic!("{what}'s movegens would be refused: {}", e.message));
        assert!(movegens > 0, "{what} reports no movegens");
        let response: H::Response = serde_json::from_str(body.result.get())
            .unwrap_or_else(|e| panic!("{what}'s result is malformed: {e}"));
        let record = H::process_response(response)
            .unwrap_or_else(|e| panic!("{what} would be refused: {}", e.message));
        (body.claim_token, record)
    }

    /// The players an assignment dispatched, by the keys its request gives
    /// them, for the check that a result's analyses are ones they could run.
    fn assigned_players(fixture: &str, keys: &[&str]) -> Vec<crate::jobs::handler::PlayerSpec> {
        let value: Value = serde_json::from_str(fixture).unwrap();
        keys.iter()
            .map(|key| serde_json::from_value(value["task_request"][key].clone()).unwrap())
            .collect()
    }

    fn assignment_games(fixture: &str) -> (Uuid, i32) {
        let value: Value = serde_json::from_str(fixture).unwrap();
        let token = serde_json::from_value(value["claim_token"].clone()).unwrap();
        let request: TaskRequest = serde_json::from_value(value["task_request"].clone()).unwrap();
        match request {
            TaskRequest::Games(r) | TaskRequest::GamePairs(r) => (token, r.num_games),
            other => panic!("not a games request: {other:?}"),
        }
    }

    /// C-3: a games result with captured positions, answering the first
    /// assignment of the same exchange -- so its batch is checked against the
    /// batch that assignment asked for, as the server checks it.
    #[test]
    fn the_games_result_is_accepted_as_a_submission() {
        let (token, record) =
            submitted::<crate::jobs::game::GameHandler>(RESULT_GAMES, "result-games.json");
        let (assigned, num_games) = assignment_games(ANON_UUID_ASSIGNMENT);
        assert_eq!(token, assigned, "the result answers another claim than the assignment");
        crate::jobs::plausibility::check_batch_size(
            record.all_games.games,
            crate::jobs::plausibility::games_dispatched(num_games, false),
        )
        .unwrap();
        assert!(record.pentanomial.is_none());
        assert!(!record.positions.is_empty(), "result-games.json captured no positions");
        assert!(record.positions.iter().all(|p| p.position.is_some() && !p.moves.is_empty()));
        // Real MAGPIE's static, endgame and pre-endgame turns, against the
        // two solving players it was dispatched with (U-PLAUS-6).
        let players = assigned_players(ANON_UUID_ASSIGNMENT, &["player1", "player2"]);
        crate::jobs::plausibility::check_analyses_against_players(
            &record.positions,
            &[&players[0], &players[1]],
            "result-games.json",
        )
        .unwrap();
    }

    /// C-3b: a games result from simming players that infer: a first-turn
    /// position with no inference, and a later one with what was inferred of
    /// the opponent's leave, kept with the position.
    #[test]
    fn the_inferring_games_result_is_accepted_and_keeps_its_inference() {
        let (_, record) = submitted::<crate::jobs::game::GameHandler>(
            RESULT_GAMES_INFERENCE,
            "result-games-inference.json",
        );
        let first = record.positions.iter().find(|p| p.turn_number == Some(0)).unwrap();
        assert!(first.inference.is_none(), "nothing to infer from on a game's first turn");
        let later = record.positions.iter().find(|p| p.inference.is_some()).unwrap();
        let inference = later.inference.as_ref().unwrap();
        assert!(inference.num_leaves >= inference.leaves.len() as i64);
        assert!(!inference.leaves.is_empty());
        assert!(later.moves.iter().all(|m| m.win_percentage.is_some() && !m.plies.is_empty()));
    }

    /// A games result as MAGPIE sends one for [`PLAY_CHOOSER_ASSIGNMENT`],
    /// decoded, validated and checked against its players as a submission is,
    /// with what a PlayChooser result is for: a position the player simulated,
    /// and one whose inference weighed the leaves it states.
    fn check_play_chooser_result(fixture: &str, what: &str) {
        let (_, record) = submitted::<crate::jobs::game::GameHandler>(fixture, what);
        let players = assigned_players(PLAY_CHOOSER_ASSIGNMENT, &["player1", "player2"]);
        crate::jobs::plausibility::check_analyses_against_players(
            &record.positions,
            &[&players[0], &players[1]],
            what,
        )
        .unwrap();
        let (_, num_games) = assignment_games(PLAY_CHOOSER_ASSIGNMENT);
        crate::jobs::plausibility::check_batch_size(
            record.all_games.games,
            crate::jobs::plausibility::games_dispatched(num_games, false),
        )
        .unwrap();
        assert!(
            record.positions.iter().any(|p| p.player == Some(1) && p.analysis == crate::jobs::handler::Analysis::Sim),
            "{what}: PlayChooser simulated no captured position"
        );
        let mut inferences = record.positions.iter().filter_map(|p| p.inference.as_ref()).peekable();
        assert!(inferences.peek().is_some(), "{what}: no position has an inference");
        for inference in inferences {
            assert!(
                inference.leaves.iter().all(|leaf| leaf.share.is_some()),
                "{what}: an inference with temperatures states every leave's share"
            );
        }
    }

    /// C-17: results from a PlayChooser player and a steered simmer.
    #[test]
    fn the_play_chooser_results_are_accepted_as_submissions() {
        let plies = json!([{ "ply": 0, "bingo_percentage": 20.0, "average_score": 34.9 },
                           { "ply": 1, "bingo_percentage": 10.0, "average_score": 36.4 }]);
        let sim = |play: &str, score: i32, wins: f64| json!({
            "move": play, "score": score, "equity": 52.063, "iterations": 40,
            "win_percentage": wins, "blended_utility": wins / 100.0, "plies": plies,
        });
        let hand_made = json!({
            "claim_token": "7a5e2c94-61d8-4b0f-a3c7-9e84d2f1b635",
            "derived_skipped": [],
            "movegens": 1_234_567,
            "result": {
                "all_games": { "games": 2, "wins": 1, "losses": 1, "ties": 0,
                               "p1_score_mean": 402.5, "p1_score_sd": 41.7193,
                               "p2_score_mean": 418.0, "p2_score_sd": 33.941125 },
                "positions": [{
                    "game_index": 0, "turn_number": 3, "player": 1, "rack": "BEGLSTX",
                    "position": "15/15/15/15/15/15/15/6HUH6/4FAM1MURR3/15/15/15/15/15/15 AIORRVY/BEGLSTX 37/21 0",
                    "analysis": "sim", "previous_move": "9I MURR", "previous_move_score": 19,
                    "played_move": "10D LEX", "played_move_score": 56, "num_moves": 2,
                    "inference": {
                        "num_leaves": 212, "total_draws": 5310, "average_equity": 9.874,
                        "leaves": [
                            { "leave": "AEINT", "draws": 81, "equity": 14.902, "share": 0.31 },
                            { "leave": "AEIOT", "draws": 96, "equity": 7.215, "share": 0.12 },
                            { "leave": "AEIOV", "draws": 60, "equity": -1.338, "share": 0.0004 },
                        ],
                    },
                    "moves": [sim("10D LEX", 56, 63.4), sim("10E EX", 55, 58.0)],
                }],
            },
        });
        check_play_chooser_result(&hand_made.to_string(), "a hand-made result");
        // And one as MAGPIE 0.3.0 sent it (`e2e_magpie.py --cases capture`).
        check_play_chooser_result(
            include_str!("../../../contract-fixtures/result-games-play-chooser.json"),
            "result-games-play-chooser.json",
        );
    }

    /// C-4: a pairs result carries the pentanomial, and both of its
    /// invariants hold against the game tally -- which `process_response`
    /// enforces, so accepting it is the assertion.
    #[test]
    fn the_game_pairs_result_is_accepted_as_a_submission() {
        let (token, record) = submitted::<crate::jobs::game_pair::GamePairHandler>(
            RESULT_GAME_PAIRS,
            "result-game-pairs.json",
        );
        let (assigned, num_pairs) = assignment_games(GAME_PAIRS_ASSIGNMENT);
        assert_eq!(token, assigned, "the result answers another claim than the assignment");
        crate::jobs::plausibility::check_batch_size(
            record.all_games.games,
            crate::jobs::plausibility::games_dispatched(num_pairs, true),
        )
        .unwrap();
        let pentanomial = record.pentanomial.expect("a pairs result without a pentanomial");
        assert_eq!(pentanomial.iter().sum::<i64>() * 2, i64::from(record.all_games.games));
        let players = assigned_players(GAME_PAIRS_ASSIGNMENT, &["player1", "player2"]);
        crate::jobs::plausibility::check_analyses_against_players(
            &record.positions,
            &[&players[0], &players[1]],
            "result-game-pairs.json",
        )
        .unwrap();
    }

    /// C-5: an opening-rack result from a simulating player, statistics and
    /// all.
    #[test]
    fn the_opening_rack_result_is_accepted_as_a_submission() {
        let (_, record) = submitted::<crate::jobs::opening_rack::OpeningRackHandler>(
            RESULT_OPENING_RACK,
            "result-opening-rack.json",
        );
        assert!(!record.positions.is_empty());
        let best = &record.positions[0].moves[0];
        assert!(best.win_percentage.is_some() && best.blended_utility.is_some());
        assert!(!best.plies.is_empty(), "the simulation's per-ply statistics are missing");
        let assignment = include_str!("../../../contract-fixtures/assignment-opening-rack.json");
        let player = &assigned_players(assignment, &["player"])[0];
        crate::jobs::plausibility::check_analyses_against_players(
            &record.positions,
            &[player],
            "result-opening-rack.json",
        )
        .unwrap();
    }

    /// C-6
    #[test]
    fn the_leave_generation_result_is_accepted_as_a_submission() {
        let (_, record) = submitted::<crate::jobs::leave_gen::LeaveGenHandler>(
            RESULT_LEAVE_GENERATION,
            "result-leave-generation.json",
        );
        assert!(record.racks.iter().all(|r| r.count > 0));
    }

    #[test]
    fn every_shutdown_reason_matches_what_the_server_sends() {
        for (reason, fixture) in [
            (
                "data_out_of_date",
                include_str!("../../../contract-fixtures/shutdown-data-out-of-date.json"),
            ),
            (
                "magpie_too_old",
                include_str!("../../../contract-fixtures/shutdown-magpie-too-old.json"),
            ),
            ("both", include_str!("../../../contract-fixtures/shutdown-both.json")),
            (
                "unsupported_build",
                include_str!("../../../contract-fixtures/shutdown-unsupported-build.json"),
            ),
        ] {
            let value: Value = serde_json::from_str(fixture).unwrap();
            assert_eq!(
                value["shutdown"]["reason"], reason,
                "shutdown fixture for {reason} names a different reason"
            );

            let produced = serde_json::to_value(ShutdownResponse {
                shutdown: scheduler::ShutdownDirective {
                    reason: reason.into(),
                    message: "…".into(),
                    required_tarball_dates: vec!["20260101".into()],
                    required_magpie_version: Some("1.6.0".into()),
                    download_url: Some("https://github.com/jvc56/MAGPIE".into()),
                },
            })
            .unwrap();
            assert_same_shape(&value, &produced, &format!("shutdown ({reason})"));
        }

        // "both" leads with the MAGPIE version, because updating MAGPIE is the
        // remedy that fixes both: a release bumps DATA_VERSION and the
        // contributor runs download_data.sh as part of updating.
        let both: Value =
            serde_json::from_str(include_str!("../../../contract-fixtures/shutdown-both.json"))
                .unwrap();
        assert!(
            !both["shutdown"]["required_magpie_version"].is_null(),
            "the `both` shutdown must name a MAGPIE version to lead with"
        );

        // The build shutdown is the one the server builds itself, for the
        // build the fixture names.
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../contract-fixtures/shutdown-unsupported-build.json"
        ))
        .unwrap();
        let produced = serde_json::to_value(ShutdownResponse {
            shutdown: unsupported_build(21, 7).expect("a 21x21 build is not supported"),
        })
        .unwrap();
        assert_eq!(fixture, produced, "shutdown-unsupported-build.json is not what is sent");
    }

    #[test]
    fn decline_gap_fields_are_bounded() {
        let long = "x".repeat(10_000);
        assert_eq!(bounded(&long).chars().count(), MAX_GAP_FIELD_CHARS);
        assert_eq!(bounded("kwg"), "kwg");
    }
}
