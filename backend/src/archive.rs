//! Archiving a completed opening-rack job (ARCHIVE_PLAN.md).
//!
//! A completed opening-rack job is most of the database: the CSW24 job's
//! analyses were 25 GB of a 27 GB database, read by two things only -- the
//! results download and the rack search on the job's page. An archive keeps
//! both working from the object store and deletes the rows:
//!
//! - **The download** is the job's final export, copied server-side to
//!   `archives/<job>/<attempt>/results.ndjson.gz`, which no lifecycle rule
//!   expires (an export's own object goes after thirty days).
//! - **The search** is a file of every analysed rack's lookup, in the
//!   database's rack order: NDJSON lines `{"rack": .., "items": [..]}`, where
//!   `items` is exactly what `/api/jobs/:id/results?rack=` answers, written
//!   as gzip members of whole racks (about [`BLOCK_TARGET_BYTES`] each before
//!   compression) laid end to end. `job_archive_blocks` holds each member's
//!   first rack, offset and length, so a search is one index probe and one
//!   ranged GET, and a random rack one random block. A concatenated gzip
//!   stream is still a `.gz`, so `zcat` reads the whole file.
//!
//! The work runs on a background task, shaped like an export's
//! ([`crate::exports`]): `building` (copy, write, verify) -> `serving` (reads
//! switch to the archive; nothing deleted yet) -> `freeing` (the rows deleted
//! in batches by rack, resumable, or for a job that is most of the tables by
//! rebuilding them without it: [`free`]) -> `archived`. A failure while building
//! leaves the job as it was, its row `failed`, and it may be started again.
//! There is no unarchive: the undo is a restore of the job's rows from a dump
//! (`scripts/restore-job.sh` with `UNARCHIVE=1`, RUNBOOK "Archiving a job").

use crate::artifacts::MultipartUpload;
use crate::error::{AppError, AppResult};
use crate::models::job::{Job, JobStatus, JobType};
use crate::state::AppState;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::io::{Read, Write};
use std::sync::Arc;
use uuid::Uuid;

/// About how much NDJSON one block holds before it is compressed: a search
/// fetches and inflates one block, so this is what a lookup costs beyond its
/// probe -- a ranged GET of about a hundred kilobytes.
pub const BLOCK_TARGET_BYTES: usize = 256 * 1024;

/// Racks read per page of the build, each page its own short query on a pool
/// connection: no connection is held for the whole read.
const BUILD_PAGE_RACKS: i64 = 2000;

/// Racks whose analyses and standing one freeing batch deletes, in one
/// transaction: a few thousand rows of each table.
const FREE_BATCH_RACKS: i64 = 500;

/// Tasks whose requests one freeing batch deletes.
const FREE_BATCH_TASKS: i64 = 2000;

/// Racks whose archived lookup is checked against the live one before the
/// archive serves, drawn at random over the whole job; as many again are drawn
/// from the racks analysed more than once, so a consensus job's are covered.
const VERIFY_SAMPLE: usize = 2000;

/// The most blocks one `/rack-samples` request fetches for an archived job.
const SAMPLE_BLOCKS: usize = 4;

/// Decoded blocks kept in memory, for repeated lookups and random racks.
const BLOCK_CACHE: usize = 32;

/// Longer than any build of a real job takes: the 3 GB export's copy and
/// digest, and a read of every analysis.
const ARCHIVE_BUILD_LIMIT: std::time::Duration = std::time::Duration::from_secs(12 * 3600);

/// How often a `serving` or `freeing` archive that nothing is freeing is
/// picked up again: one whose free failed part way (a database blip), or one
/// left by a restart that startup's pass missed.
pub const RESUME_SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);

/// The archive's results copy.
pub fn results_key(job_id: Uuid, attempt: Uuid) -> String {
    format!("archives/{job_id}/{attempt}/results.ndjson.gz")
}

/// The archive's search file.
pub fn search_key(job_id: Uuid, attempt: Uuid) -> String {
    format!("archives/{job_id}/{attempt}/search.ndjson.gz")
}

/// A job's archive row, as the admin page reads it.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ArchiveRow {
    pub job_id: Uuid,
    pub state: String,
    #[serde(skip)]
    pub attempt: Uuid,
    pub export_id: Option<Uuid>,
    #[serde(skip)]
    pub results_key: Option<String>,
    pub results_bytes: Option<i64>,
    pub results_sha256: Option<String>,
    pub results_row_count: Option<i64>,
    #[serde(skip)]
    pub search_key: Option<String>,
    pub search_bytes: Option<i64>,
    pub search_sha256: Option<String>,
    pub search_racks: Option<i64>,
    pub search_blocks: Option<i32>,
    pub census: Option<String>,
    pub freed_through: Option<String>,
    pub error: Option<String>,
    pub requested_at: chrono::DateTime<chrono::Utc>,
    pub serving_at: Option<chrono::DateTime<chrono::Utc>>,
    pub completed_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The states in which reads use the archive.
const SERVED_STATES: &str = "('serving', 'freeing', 'archived')";

/// What a read of an archived job needs.
#[derive(Debug, Clone)]
pub struct Served {
    pub results_key: String,
    pub search_key: String,
    /// Names this search file in the block cache: a failed attempt and its
    /// retry are different files.
    pub search_sha256: String,
    pub search_blocks: i32,
}

/// The job's archive, if reads of it are to use one: from `serving` on. One
/// primary-key probe.
pub async fn served(pool: &sqlx::PgPool, job_id: Uuid) -> AppResult<Option<Served>> {
    Ok(sqlx::query_as::<_, (String, String, String, i32)>(&format!(
        "SELECT results_key, search_key, COALESCE(search_sha256, ''), search_blocks
         FROM job_archives WHERE job_id = $1 AND state IN {SERVED_STATES}"
    ))
    .bind(job_id)
    .fetch_optional(pool)
    .await?
    .map(|(results_key, search_key, search_sha256, search_blocks)| Served {
        results_key,
        search_key,
        search_sha256,
        search_blocks,
    }))
}

/// The job's archive row, if it has one.
pub async fn row(conn: &mut sqlx::PgConnection, job_id: Uuid) -> AppResult<Option<ArchiveRow>> {
    Ok(sqlx::query_as::<_, ArchiveRow>("SELECT * FROM job_archives WHERE job_id = $1")
        .bind(job_id)
        .fetch_optional(conn)
        .await?)
}

/// The archive's state, when the job has one that is not `failed`: one that
/// is being built, serves, is being freed, or is done.
pub async fn live_state(conn: &mut sqlx::PgConnection, job_id: Uuid) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar::<_, String>(
        "SELECT state FROM job_archives WHERE job_id = $1 AND state <> 'failed'",
    )
    .bind(job_id)
    .fetch_optional(conn)
    .await?)
}

/// Refuses `what` on a job archived or being archived: its analyses are, or
/// are about to be, only in the archive, which nothing changes. A `failed`
/// archive is no archive.
pub async fn refuse_if_archived(conn: &mut sqlx::PgConnection, job_id: Uuid, what: &str) -> AppResult<()> {
    match live_state(conn, job_id).await?.as_deref() {
        None => Ok(()),
        Some("archived") => Err(AppError::conflict(format!(
            "this job is archived: its analyses are in the archive, which nothing changes, so {what} \
             is refused"
        ))),
        Some(_) => Err(AppError::conflict(format!(
            "this job is being archived; {what} is refused while it is, and after"
        ))),
    }
}

/// For a purge or a delete, in its transaction and under its locks: refused
/// while an archive is being built, switched or freed, since the background
/// task is working on the job's rows and objects; otherwise the job's archive
/// rows go, and the objects they name are returned, to remove once the
/// transaction commits ([`crate::exports::remove_objects`]).
pub async fn purge(conn: &mut sqlx::PgConnection, job_id: Uuid) -> AppResult<Vec<String>> {
    let row = sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
        "SELECT state, results_key, search_key FROM job_archives WHERE job_id = $1 FOR UPDATE",
    )
    .bind(job_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((state, results, search)) = row else {
        return Ok(Vec::new());
    };
    if !matches!(state.as_str(), "archived" | "failed") {
        return Err(AppError::conflict(
            "this job is being archived; purge or delete it once its archive is done (or has failed)",
        ));
    }
    sqlx::query("DELETE FROM job_archive_blocks WHERE job_id = $1").bind(job_id).execute(&mut *conn).await?;
    sqlx::query("DELETE FROM job_archives WHERE job_id = $1").bind(job_id).execute(&mut *conn).await?;
    Ok([results, search].into_iter().flatten().collect())
}

// ---------------------------------------------------------------------------
// The search file's blocks
// ---------------------------------------------------------------------------

/// One line of the search file: a rack and its lookup. Written by hand rather
/// than through a map, so the rack comes first and a search can find its line
/// by prefix without parsing the others.
pub fn search_line(rack: &str, items: &[serde_json::Value]) -> Vec<u8> {
    let mut line = Vec::with_capacity(64 + items.len() * 200);
    line.extend_from_slice(b"{\"rack\":");
    serde_json::to_writer(&mut line, rack).expect("a string serializes");
    line.extend_from_slice(b",\"items\":");
    serde_json::to_writer(&mut line, items).expect("JSON values serialize");
    line.extend_from_slice(b"}\n");
    line
}

/// The prefix of `rack`'s line.
fn line_prefix(rack: &str) -> String {
    format!("{{\"rack\":{},", serde_json::Value::String(rack.to_string()))
}

/// Compresses one block's lines into a gzip member of its own.
pub fn encode_block(lines: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(lines.len() / 3), Compression::default());
    encoder.write_all(lines)?;
    encoder.finish()
}

/// Inflates one block: exactly one gzip member, as a ranged read of the file
/// at a block's offset and length returns.
pub fn decode_block(member: &[u8]) -> AppResult<String> {
    let mut text = String::new();
    flate2::read::GzDecoder::new(member)
        .read_to_string(&mut text)
        .map_err(|e| AppError::internal(format!("an archive block does not inflate: {e}")))?;
    Ok(text)
}

/// `rack`'s items in a decoded block, or `None` when the block has no line for
/// it (a rack never analysed).
pub fn find_in_block(text: &str, rack: &str) -> AppResult<Option<Vec<serde_json::Value>>> {
    let prefix = line_prefix(rack);
    for line in text.lines() {
        if line.starts_with(&prefix) {
            let parsed: SearchLine = serde_json::from_str(line)
                .map_err(|e| AppError::internal(format!("an archive line does not parse: {e}")))?;
            return Ok(Some(parsed.items));
        }
    }
    Ok(None)
}

/// Every rack a decoded block holds, in order.
pub fn racks_in_block(text: &str) -> AppResult<Vec<String>> {
    text.lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            #[derive(serde::Deserialize)]
            struct RackOnly {
                rack: String,
            }
            serde_json::from_str::<RackOnly>(line)
                .map(|r| r.rack)
                .map_err(|e| AppError::internal(format!("an archive line does not parse: {e}")))
        })
        .collect()
}

#[derive(serde::Deserialize)]
struct SearchLine {
    items: Vec<serde_json::Value>,
}

/// Where one block sits in the search file.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub block: i32,
    pub first_rack: String,
    pub byte_offset: i64,
    pub byte_length: i32,
}

/// Recently decoded blocks, newest last: `(search file's digest, block)`.
type CachedBlock = ((String, i32), Arc<String>);
static BLOCKS: std::sync::LazyLock<std::sync::Mutex<std::collections::VecDeque<CachedBlock>>> =
    std::sync::LazyLock::new(Default::default);

fn cached(key: &(String, i32)) -> Option<Arc<String>> {
    let mut blocks = BLOCKS.lock().expect("archive block cache poisoned");
    let at = blocks.iter().position(|(k, _)| k == key)?;
    let entry = blocks.remove(at)?;
    let text = entry.1.clone();
    blocks.push_back(entry);
    Some(text)
}

fn remember(key: (String, i32), text: Arc<String>) {
    let mut blocks = BLOCKS.lock().expect("archive block cache poisoned");
    if blocks.iter().any(|(k, _)| *k == key) {
        return;
    }
    if blocks.len() >= BLOCK_CACHE {
        blocks.pop_front();
    }
    blocks.push_back((key, text));
}

/// One block of the search file, decoded: from the cache, or one ranged GET.
async fn block_text(state: &AppState, served: &Served, block: &Block) -> AppResult<Arc<String>> {
    let key = (served.search_sha256.clone(), block.block);
    if let Some(text) = cached(&key) {
        return Ok(text);
    }
    let member = state
        .artifacts
        .get_range(&served.search_key, block.byte_offset as u64, block.byte_length as u64)
        .await?;
    let text = tokio::task::spawn_blocking(move || decode_block(&member))
        .await
        .map_err(|e| AppError::task_failed("inflating an archive block", e))??;
    let text = Arc::new(text);
    remember(key, text.clone());
    Ok(text)
}

/// The block that would hold `rack`: the one whose first rack is the
/// greatest at or before it, in the database's order (the order the file was
/// written in). `None` for a rack before the first block.
async fn block_for(pool: &sqlx::PgPool, job_id: Uuid, rack: &str) -> AppResult<Option<Block>> {
    Ok(sqlx::query_as::<_, (i32, String, i64, i32)>(
        "SELECT block, first_rack, byte_offset, byte_length FROM job_archive_blocks
         WHERE job_id = $1 AND first_rack <= $2
         ORDER BY first_rack DESC LIMIT 1",
    )
    .bind(job_id)
    .bind(rack)
    .fetch_optional(pool)
    .await?
    .map(|(block, first_rack, byte_offset, byte_length)| Block { block, first_rack, byte_offset, byte_length }))
}

/// One rack's lookup from the archive: the same items the live lookup
/// answered (`routes::public::live_rack_lookup`), and none for a rack never
/// analysed. `rack` is spelt as the job stores it.
pub async fn lookup(
    state: &AppState,
    job_id: Uuid,
    served: &Served,
    rack: &str,
) -> AppResult<Vec<serde_json::Value>> {
    let Some(block) = block_for(&state.read_pool, job_id, rack).await? else {
        return Ok(Vec::new());
    };
    let text = block_text(state, served, &block).await?;
    Ok(find_in_block(&text, rack)?.unwrap_or_default())
}

/// Up to `n` distinct racks of an archived job, drawn at random: from at most
/// [`SAMPLE_BLOCKS`] random blocks, so one request is at most that many
/// ranged GETs (one for the page's single "random rack").
pub async fn sample(state: &AppState, job_id: Uuid, served: &Served, n: usize) -> AppResult<Vec<String>> {
    use rand::seq::SliceRandom;
    use rand::Rng;
    if served.search_blocks <= 0 || n == 0 {
        return Ok(Vec::new());
    }
    let wanted = n.min(SAMPLE_BLOCKS).min(served.search_blocks as usize);
    let picks: Vec<i32> = {
        let mut rng = rand::thread_rng();
        let mut picks = std::collections::BTreeSet::new();
        while picks.len() < wanted {
            picks.insert(rng.gen_range(0..served.search_blocks));
        }
        picks.into_iter().collect()
    };
    let blocks: Vec<Block> = sqlx::query_as::<_, (i32, String, i64, i32)>(
        "SELECT block, first_rack, byte_offset, byte_length FROM job_archive_blocks
         WHERE job_id = $1 AND block = ANY($2)",
    )
    .bind(job_id)
    .bind(&picks)
    .fetch_all(&state.read_pool)
    .await?
    .into_iter()
    .map(|(block, first_rack, byte_offset, byte_length)| Block { block, first_rack, byte_offset, byte_length })
    .collect();
    let texts = futures::future::try_join_all(blocks.iter().map(|b| block_text(state, served, b))).await?;
    let mut pools: Vec<Vec<String>> = texts.iter().map(|t| racks_in_block(t)).collect::<AppResult<_>>()?;
    let mut rng = rand::thread_rng();
    for pool in &mut pools {
        pool.shuffle(&mut rng);
    }
    // Round robin over the blocks, so the racks come from all of them.
    let mut racks = Vec::with_capacity(n);
    while racks.len() < n && pools.iter().any(|p| !p.is_empty()) {
        for pool in &mut pools {
            if let Some(rack) = pool.pop() {
                if racks.len() < n {
                    racks.push(rack);
                }
            }
        }
    }
    racks.shuffle(&mut rng);
    Ok(racks)
}

// ---------------------------------------------------------------------------
// Starting
// ---------------------------------------------------------------------------

/// Why the job cannot be archived now, if it cannot: the preconditions, as
/// the admin page's button reads them. Cheap, and not under any lock; `start`
/// checks them again under the job's.
pub async fn refusal(conn: &mut sqlx::PgConnection, job: &Job) -> AppResult<Option<String>> {
    if job.job_type != JobType::OpeningRack {
        return Ok(Some("only an opening-rack job is archived".into()));
    }
    if job.status != JobStatus::Completed {
        return Ok(Some("only a completed job is archived".into()));
    }
    if job.racks_analyzed == 0 {
        return Ok(Some("the job has analysed no rack, so there is nothing to archive".into()));
    }
    if let Some(state) = live_state(&mut *conn, job.id).await? {
        return Ok(Some(match state.as_str() {
            "archived" => "the job is archived".into(),
            _ => "the job is being archived".into(),
        }));
    }
    if sqlx::query_scalar::<_, bool>(crate::routes::worker::JOB_HAS_OPEN_CLAIM)
        .bind(job.id)
        .fetch_one(&mut *conn)
        .await?
    {
        return Ok(Some(
            "the job completed with claims still in flight; archive it once they have landed or lapsed"
                .into(),
        ));
    }
    if final_export(&mut *conn, job.id).await?.is_none() {
        return Ok(Some(format!(
            "the job has no final export from the last {} days to keep as its download: export it first",
            crate::exports::EXPORT_LIFETIME_DAYS
        )));
    }
    Ok(None)
}

/// The export an archive copies: the job's newest final one, ready, whose
/// object the store still holds.
#[derive(Debug, Clone)]
struct ExportToCopy {
    id: Uuid,
    key: String,
    bytes: i64,
    sha256: String,
    row_count: i64,
}

async fn final_export(conn: &mut sqlx::PgConnection, job_id: Uuid) -> AppResult<Option<ExportToCopy>> {
    Ok(sqlx::query_as::<_, (Uuid, String, i64, String, i64)>(
        "SELECT id, artifact_key, bytes, sha256, row_count FROM job_exports
         WHERE job_id = $1 AND state = 'ready' AND is_final AND artifact_key IS NOT NULL
           AND bytes IS NOT NULL AND sha256 IS NOT NULL AND row_count IS NOT NULL
           AND completed_at > now() - make_interval(days => $2)
         ORDER BY requested_at DESC LIMIT 1",
    )
    .bind(job_id)
    .bind(crate::exports::EXPORT_LIFETIME_DAYS)
    .fetch_optional(conn)
    .await?
    .map(|(id, key, bytes, sha256, row_count)| ExportToCopy { id, key, bytes, sha256, row_count }))
}

/// Starts archiving `job`. Checks the preconditions -- an opening-rack job,
/// completed, with nothing in flight, a final export, and no archive but a
/// failed one -- first and then again under the job's row lock, which a
/// purge, a delete and a consensus edit hold while they run; records the
/// archive `building` with the job's census; and spawns the work.
pub async fn start(state: &AppState, job: &Job, requested_by: Uuid) -> AppResult<ArchiveRow> {
    // A lapsed claim is reclaimed first, so "in flight" below means live:
    // nothing else reclaims a completed job's claims (`exports::refuse_unsettled`).
    if job.status == JobStatus::Completed {
        crate::scheduler::reclaim_lapsed(state, &[job.id]).await?;
    }
    {
        let mut conn = state.pool.acquire().await?;
        if let Some(why) = refusal(&mut conn, job).await? {
            return Err(AppError::conflict(why));
        }
    }

    let mut tx = state.pool.begin().await?;
    let job = sqlx::query_as::<_, Job>("SELECT * FROM jobs WHERE id = $1 FOR UPDATE")
        .bind(job.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::not_found("no such job"))?;
    if let Some(why) = refusal(&mut tx, &job).await? {
        return Err(AppError::conflict(why));
    }
    let export = final_export(&mut tx, job.id)
        .await?
        .ok_or_else(|| AppError::conflict("the job's final export expired meanwhile"))?;
    // A failed attempt's row and anything it left: its objects were removed
    // when it failed.
    sqlx::query("DELETE FROM job_archive_blocks WHERE job_id = $1").bind(job.id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM job_archives WHERE job_id = $1 AND state = 'failed'")
        .bind(job.id)
        .execute(&mut *tx)
        .await?;
    let census = crate::routes::admin::job_census(&mut tx, job.id).await?;
    let attempt = Uuid::new_v4();
    let row = sqlx::query_as::<_, ArchiveRow>(
        "INSERT INTO job_archives (job_id, state, attempt, export_id, census, requested_by)
         VALUES ($1, 'building', $2, $3, $4, $5) RETURNING *",
    )
    .bind(job.id)
    .bind(attempt)
    .bind(export.id)
    .bind(&census)
    .bind(requested_by)
    .fetch_one(&mut *tx)
    .await?;
    crate::audit::log_detail(
        &mut tx,
        "job.archive.started",
        requested_by,
        "job",
        job.id.to_string(),
        Some(job.id),
        format!("export={} {census}", export.id),
    )
    .await?;
    tx.commit().await?;

    let state = state.clone();
    tokio::spawn(async move { run(state, job.id, attempt, export).await });
    Ok(row)
}

// ---------------------------------------------------------------------------
// Building
// ---------------------------------------------------------------------------

async fn run(state: AppState, job_id: Uuid, attempt: Uuid, export: ExportToCopy) {
    let _turn = crate::exports::EXPORT_BUILDS.acquire().await;
    if !still_building(&state.pool, job_id, attempt).await.unwrap_or(true) {
        return;
    }
    // On a task of its own and under a time limit, as an export's build is,
    // so a panic or a hang still ends in the row failed.
    let build_task = {
        let state = state.clone();
        tokio::spawn(async move { build(&state, job_id, attempt, &export).await })
    };
    let abort = build_task.abort_handle();
    let outcome = tokio::time::timeout(ARCHIVE_BUILD_LIMIT, build_task).await;
    if outcome.is_err() {
        abort.abort();
    }
    let result = match outcome {
        Ok(Ok(result)) => result,
        Ok(Err(panicked)) => Err(AppError::task_failed("the archive", panicked)),
        Err(_) => Err(AppError::internal("the archive did not finish building within its time limit")),
    };
    match result {
        Ok(()) => {
            tracing::info!(%job_id, "job archive serving; freeing its rows");
            crate::routes::worker::push_after_change(&state, job_id);
            if let Err(err) = free(&state, job_id).await {
                tracing::error!(%job_id, error = %err.message, "freeing an archived job's rows failed; the sweep resumes it");
            }
        }
        Err(err) => {
            tracing::warn!(%job_id, error = %err.message, "job archive failed");
            fail(&state, job_id, attempt, &err.message).await;
        }
    }
}

async fn still_building(pool: &sqlx::PgPool, job_id: Uuid, attempt: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM job_archives
                        WHERE job_id = $1 AND attempt = $2 AND state = 'building')",
    )
    .bind(job_id)
    .bind(attempt)
    .fetch_one(pool)
    .await?)
}

/// Marks this attempt failed and removes what it wrote: its blocks and its
/// objects. Only this attempt's: a row reaped by a restart and started again
/// is another attempt's, and its blocks and objects are left alone.
async fn fail(state: &AppState, job_id: Uuid, attempt: Uuid, why: &str) {
    let failed = async {
        let mut tx = state.pool.begin().await?;
        let ours = sqlx::query_scalar::<_, String>(
            "SELECT state FROM job_archives WHERE job_id = $1 AND attempt = $2 FOR UPDATE",
        )
        .bind(job_id)
        .bind(attempt)
        .fetch_optional(&mut *tx)
        .await?;
        match ours.as_deref() {
            Some("building") => {
                sqlx::query(
                    "UPDATE job_archives SET state = 'failed', error = $3, completed_at = now()
                     WHERE job_id = $1 AND attempt = $2",
                )
                .bind(job_id)
                .bind(attempt)
                .bind(why)
                .execute(&mut *tx)
                .await?;
                sqlx::query("DELETE FROM job_archive_blocks WHERE job_id = $1")
                    .bind(job_id)
                    .execute(&mut *tx)
                    .await?;
                crate::audit::log_server_detail(&mut tx, "job.archive.failed", job_id, why).await?;
            }
            // Reaped already (`failed`), or gone with a purge or delete: the
            // objects are this attempt's either way.
            Some("failed") | None => {}
            // Switched: nothing failed that the archive depends on.
            Some(_) => return Ok::<bool, AppError>(false),
        }
        tx.commit().await?;
        Ok(true)
    }
    .await;
    match failed {
        Ok(true) => remove_attempt_objects(state, job_id, attempt).await,
        Ok(false) => {}
        Err(err) => tracing::error!(%job_id, error = %err.message, "could not mark a failed archive"),
    }
}

async fn remove_attempt_objects(state: &AppState, job_id: Uuid, attempt: Uuid) {
    for key in [results_key(job_id, attempt), search_key(job_id, attempt)] {
        if let Err(err) = state.artifacts.delete(&key).await {
            tracing::warn!(%job_id, key, error = %err.message, "removing a failed archive's object failed");
        }
    }
}

/// Copies the export, writes the search file and its blocks, verifies both,
/// and switches the job's reads to them.
async fn build(state: &AppState, job_id: Uuid, attempt: Uuid, export: &ExportToCopy) -> AppResult<()> {
    // The download: the export, copied by the store and checked byte for
    // byte against what the export recorded.
    let results = results_key(job_id, attempt);
    let size = state.artifacts.size(&export.key).await?.ok_or_else(|| {
        AppError::internal(format!("the final export's object {} is gone from the store", export.key))
    })?;
    if size != export.bytes as u64 {
        return Err(AppError::internal(format!(
            "the final export's object is {size} bytes, and its row says {}",
            export.bytes
        )));
    }
    state.artifacts.copy(&export.key, &results, size).await?;
    let (bytes, sha256) = state.artifacts.digest(&results).await?;
    if bytes != size || sha256 != export.sha256 {
        return Err(AppError::internal(format!(
            "the copy of the final export is {bytes} bytes with SHA-256 {sha256}; the export is {} \
             bytes with {}",
            export.bytes, export.sha256
        )));
    }
    let updated = sqlx::query(
        "UPDATE job_archives SET results_key = $3, results_bytes = $4, results_sha256 = $5,
                                 results_row_count = $6
         WHERE job_id = $1 AND attempt = $2 AND state = 'building'",
    )
    .bind(job_id)
    .bind(attempt)
    .bind(&results)
    .bind(export.bytes)
    .bind(&export.sha256)
    .bind(export.row_count)
    .execute(&state.pool)
    .await?
    .rows_affected();
    if updated == 0 {
        return Err(AppError::internal("the archive was failed or removed while it built"));
    }

    // The search.
    let search = search_key(job_id, attempt);
    let file = write_search(state, job_id, &search).await?;
    let mut tx = state.pool.begin().await?;
    if sqlx::query_scalar::<_, String>(
        "SELECT state FROM job_archives WHERE job_id = $1 AND attempt = $2 FOR UPDATE",
    )
    .bind(job_id)
    .bind(attempt)
    .fetch_optional(&mut *tx)
    .await?
    .as_deref()
        != Some("building")
    {
        return Err(AppError::internal("the archive was failed or removed while it built"));
    }
    insert_blocks(&mut tx, job_id, &file.blocks).await?;
    sqlx::query(
        "UPDATE job_archives SET search_key = $3, search_bytes = $4, search_sha256 = $5,
                                 search_racks = $6, search_blocks = $7
         WHERE job_id = $1 AND attempt = $2",
    )
    .bind(job_id)
    .bind(attempt)
    .bind(&search)
    .bind(file.bytes)
    .bind(&file.sha256)
    .bind(file.racks)
    .bind(file.blocks.len() as i32)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    verify(state, job_id, &file, Served {
        results_key: results.clone(),
        search_key: search.clone(),
        search_sha256: file.sha256.clone(),
        search_blocks: file.blocks.len() as i32,
    })
    .await?;

    // The switch. From this commit every read of the job uses the archive,
    // and nothing has been deleted yet.
    let mut tx = state.pool.begin().await?;
    let switched = sqlx::query(
        "UPDATE job_archives SET state = 'serving', serving_at = now()
         WHERE job_id = $1 AND attempt = $2 AND state = 'building'",
    )
    .bind(job_id)
    .bind(attempt)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if switched == 0 {
        return Err(AppError::internal("the archive was failed or removed while it was verified"));
    }
    crate::audit::log_server_detail(
        &mut tx,
        "job.archive.serving",
        job_id,
        &format!(
            "racks={} blocks={} search_bytes={} results_bytes={}",
            file.racks,
            file.blocks.len(),
            file.bytes,
            export.bytes
        ),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn insert_blocks(conn: &mut sqlx::PgConnection, job_id: Uuid, blocks: &[Block]) -> AppResult<()> {
    for chunk in blocks.chunks(5000) {
        let numbers: Vec<i32> = chunk.iter().map(|b| b.block).collect();
        let racks: Vec<&str> = chunk.iter().map(|b| b.first_rack.as_str()).collect();
        let offsets: Vec<i64> = chunk.iter().map(|b| b.byte_offset).collect();
        let lengths: Vec<i32> = chunk.iter().map(|b| b.byte_length).collect();
        sqlx::query(
            "INSERT INTO job_archive_blocks (job_id, block, first_rack, byte_offset, byte_length)
             SELECT $1, * FROM unnest($2::int[], $3::text[], $4::bigint[], $5::int[])",
        )
        .bind(job_id)
        .bind(&numbers)
        .bind(&racks)
        .bind(&offsets)
        .bind(&lengths)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// What writing the search file produced.
struct SearchFile {
    bytes: i64,
    sha256: String,
    racks: i64,
    blocks: Vec<Block>,
    /// Racks drawn at random over the job, and from those analysed more than
    /// once, for [`verify`].
    sample: Vec<String>,
}

/// One page of the build: up to [`BUILD_PAGE_RACKS`] racks after `$2`, in
/// the order of `position_analysis_records_job_rack_idx`, each with every row
/// its live lookup would return. The same columns, the same cap per analysis
/// (`$4 / analyses`) and the same numbering of analyses as
/// `routes::public::live_rack_lookup`: `analysis` counts only the records
/// with a move inside the cap, as the live query's `dense_rank` does after its
/// join. A record with no such move still brings its rack, with an empty
/// list, so the file has a line for every rack the job analysed.
fn build_page_query() -> String {
    format!(
        "WITH page AS (
             SELECT DISTINCT r.rack FROM position_analysis_records r
             WHERE r.job_id = $1 AND r.game_index IS NULL AND r.rack > $2
             ORDER BY r.rack LIMIT $3
         ), analyses AS (
             SELECT r.id, r.rack, COUNT(*) OVER (PARTITION BY r.rack) AS analyses
             FROM page
             JOIN position_analysis_records r
               ON r.job_id = $1 AND r.rack = page.rack AND r.game_index IS NULL
         )
         SELECT a.rack, a.analyses,
                CASE WHEN m.id IS NULL THEN NULL
                     ELSE dense_rank() OVER (PARTITION BY a.rack, m.id IS NULL ORDER BY a.id)::int
                END AS analysis,
                m.rank, m.move, m.score, m.equity, m.iterations, m.win_percentage,
                {plies}
         FROM analyses a
         LEFT JOIN position_analysis_moves m
           ON m.record_id = a.id AND m.rank <= $4 / GREATEST(a.analyses, 1)
         ORDER BY a.rack, a.id, m.rank",
        plies = crate::routes::public::FIRST_PLIES,
    )
}

/// A reservoir of up to `cap` items drawn uniformly from a stream.
struct Reservoir {
    cap: usize,
    seen: u64,
    items: Vec<String>,
}

impl Reservoir {
    fn new(cap: usize) -> Self {
        Self { cap, seen: 0, items: Vec::new() }
    }

    fn offer(&mut self, item: &str, rng: &mut impl rand::Rng) {
        self.seen += 1;
        if self.items.len() < self.cap {
            self.items.push(item.to_string());
        } else {
            let at = rng.gen_range(0..self.seen);
            if (at as usize) < self.cap {
                self.items[at as usize] = item.to_string();
            }
        }
    }
}

/// A block's first rack and its lines (or, once packed, its gzip member).
type OpenBlock = (String, Vec<u8>);

/// Blocks closed but not yet compressed, and the running digest, moved onto
/// the blocking pool and back once a page.
struct Packer {
    hasher: Sha256,
}

impl Packer {
    /// Compresses each block, and digests the members in file order.
    fn pack(mut self, blocks: Vec<OpenBlock>) -> AppResult<(Self, Vec<OpenBlock>)> {
        let mut packed = Vec::with_capacity(blocks.len());
        for (first_rack, lines) in blocks {
            let member =
                encode_block(&lines).map_err(|e| AppError::internal(format!("archive encode failed: {e}")))?;
            self.hasher.update(&member);
            packed.push((first_rack, member));
        }
        Ok((self, packed))
    }
}

/// Writes the search file: the job's racks in pages, each rack's lookup a
/// line, the lines in blocks of about [`BLOCK_TARGET_BYTES`], each block a
/// gzip member, the members uploaded as parts of one multipart upload. A rack
/// never spans two blocks. Nothing larger than a part and a page is ever
/// resident, and the compression runs on the blocking pool, as an export's
/// does (`exports::upload_rows` says why).
async fn write_search(state: &AppState, job_id: Uuid, key: &str) -> AppResult<SearchFile> {
    let mut upload = state.artifacts.start_multipart(key).await?;
    let written = write_search_into(state, job_id, &mut upload).await;
    match written {
        Ok(file) => {
            upload.finish().await?;
            Ok(file)
        }
        Err(err) => {
            upload.abort().await;
            Err(err)
        }
    }
}

async fn write_search_into(state: &AppState, job_id: Uuid, upload: &mut MultipartUpload) -> AppResult<SearchFile> {
    let sql = build_page_query();
    let mut cursor = String::new();
    let mut packer = Packer { hasher: Sha256::new() };
    let mut part: Vec<u8> = Vec::with_capacity(MultipartUpload::PART_SIZE + BLOCK_TARGET_BYTES);
    let mut offset: i64 = 0;
    let mut blocks: Vec<Block> = Vec::new();
    let mut racks: i64 = 0;
    let mut sampled = Reservoir::new(VERIFY_SAMPLE);
    let mut repeated = Reservoir::new(VERIFY_SAMPLE);
    // The block being filled.
    let mut lines: Vec<u8> = Vec::with_capacity(BLOCK_TARGET_BYTES + 64 * 1024);
    let mut first_rack: Option<String> = None;

    loop {
        let rows = sqlx::query(&sql)
            .bind(job_id)
            .bind(&cursor)
            .bind(BUILD_PAGE_RACKS)
            .bind(crate::routes::public::RACK_LOOKUP_MOVES)
            .fetch_all(&state.pool)
            .await?;
        if rows.is_empty() {
            break;
        }
        let mut closed: Vec<OpenBlock> = Vec::new();
        {
            let mut rng = rand::thread_rng();
            let mut i = 0;
            while i < rows.len() {
                let rack: String = rows[i].get("rack");
                let analyses: i64 = rows[i].get("analyses");
                let mut items = Vec::new();
                while i < rows.len() && rows[i].get::<String, _>("rack") == rack {
                    if rows[i].get::<Option<i16>, _>("rank").is_some() {
                        items.push(crate::routes::public::lookup_item(&rows[i]));
                    }
                    i += 1;
                }
                if first_rack.is_none() {
                    first_rack = Some(rack.clone());
                }
                lines.extend_from_slice(&search_line(&rack, &items));
                racks += 1;
                sampled.offer(&rack, &mut rng);
                if analyses > 1 {
                    repeated.offer(&rack, &mut rng);
                }
                if lines.len() >= BLOCK_TARGET_BYTES {
                    let full = std::mem::replace(&mut lines, Vec::with_capacity(BLOCK_TARGET_BYTES + 64 * 1024));
                    closed.push((first_rack.take().expect("a block has a first rack"), full));
                }
                cursor = rack;
            }
        }
        let (next, packed) = off_the_executor(move || packer.pack(closed)).await?;
        packer = next;
        for (first, member) in packed {
            push_block(&mut blocks, &mut offset, &mut part, first, member)?;
            if part.len() >= MultipartUpload::PART_SIZE {
                upload.upload_part(std::mem::take(&mut part)).await?;
            }
        }
    }
    if let Some(first) = first_rack.take() {
        let (next, packed) = off_the_executor(move || packer.pack(vec![(first, lines)])).await?;
        packer = next;
        for (first, member) in packed {
            push_block(&mut blocks, &mut offset, &mut part, first, member)?;
        }
    }
    if racks == 0 {
        return Err(AppError::internal("the job has no analysed rack to archive"));
    }
    if !part.is_empty() {
        upload.upload_part(part).await?;
    }
    let mut sample = sampled.items;
    sample.extend(repeated.items);
    sample.sort();
    sample.dedup();
    Ok(SearchFile { bytes: offset, sha256: hex::encode(packer.hasher.finalize()), racks, blocks, sample })
}

fn push_block(
    blocks: &mut Vec<Block>,
    offset: &mut i64,
    part: &mut Vec<u8>,
    first_rack: String,
    member: Vec<u8>,
) -> AppResult<()> {
    let byte_length = i32::try_from(member.len())
        .map_err(|_| AppError::internal("an archive block is over 2 GiB compressed"))?;
    blocks.push(Block { block: blocks.len() as i32, first_rack, byte_offset: *offset, byte_length });
    *offset += member.len() as i64;
    part.extend_from_slice(&member);
    Ok(())
}

async fn off_the_executor<T: Send + 'static>(work: impl FnOnce() -> AppResult<T> + Send + 'static) -> AppResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| AppError::task_failed("compressing an archive", e))?
}

/// Checks the archive before anything reads it: the file has a line for every
/// rack the job analysed -- as many as its distinct racks, and as the job's
/// own counter says -- and for every sampled rack the archived lookup, read
/// through the block index and a ranged GET as a search will, is the live one.
async fn verify(state: &AppState, job_id: Uuid, file: &SearchFile, served: Served) -> AppResult<()> {
    let (distinct, analyzed): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(DISTINCT rack) FROM position_analysis_records
                 WHERE job_id = $1 AND game_index IS NULL),
                (SELECT racks_analyzed FROM jobs WHERE id = $1)",
    )
    .bind(job_id)
    .fetch_one(&state.pool)
    .await?;
    if file.racks != distinct || distinct != analyzed {
        return Err(AppError::internal(format!(
            "the search file holds {} racks; the job's records hold {distinct} distinct racks, and \
             its counter says {analyzed} were analysed",
            file.racks
        )));
    }
    for rack in &file.sample {
        let archived = lookup_through(state, job_id, &served, rack).await?;
        let live = crate::routes::public::live_rack_lookup(&state.pool, job_id, rack).await?;
        if archived != live {
            return Err(AppError::internal(format!(
                "the archived lookup of {rack} differs from the live one ({} items archived, {} live)",
                archived.len(),
                live.len()
            )));
        }
    }
    Ok(())
}

/// [`lookup`] on the main pool, for the build: the display pool's replica may
/// not have the blocks just written.
async fn lookup_through(
    state: &AppState,
    job_id: Uuid,
    served: &Served,
    rack: &str,
) -> AppResult<Vec<serde_json::Value>> {
    let Some(block) = block_for(&state.pool, job_id, rack).await? else {
        return Ok(Vec::new());
    };
    let text = block_text(state, served, &block).await?;
    Ok(find_in_block(&text, rack)?.unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Freeing
// ---------------------------------------------------------------------------

/// Jobs whose rows this process is freeing now, so the sweep does not start a
/// second free beside one running.
static FREEING: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<Uuid>>> =
    std::sync::LazyLock::new(Default::default);

struct Freeing(Uuid);

impl Freeing {
    fn take(job_id: Uuid) -> Option<Self> {
        FREEING.lock().expect("freeing set poisoned").insert(job_id).then_some(Self(job_id))
    }
}

impl Drop for Freeing {
    fn drop(&mut self) {
        FREEING.lock().expect("freeing set poisoned").remove(&self.0);
    }
}

/// Deletes a serving archive's rows, batch by batch, and marks it archived:
/// the job's analyses (plies, moves, inference, then the records, by hand in
/// that order rather than by per-row cascades) and standings, by rack in the
/// index's order, saving the last rack after each batch; any record or
/// standing not reached that way; then its tasks' requests, by seed. Each
/// batch is a transaction of its own, followed by `Config::archive_free_pause`.
/// Every delete is idempotent, so a free stopped anywhere -- a restart, an
/// error -- is resumed by running it again (startup and the sweep do,
/// [`resume`]). Does nothing for a job this process is already freeing.
///
/// A job that holds most of the analyses is not freed rack by rack but by
/// rebuilding the four `position_analysis_*` tables around everything else
/// ([`rebuild_tables`]), and only while no job is active: until then the
/// archive keeps serving, says why in `error`, and the sweep tries again. See
/// [`free_plan`].
pub async fn free(state: &AppState, job_id: Uuid) -> AppResult<()> {
    let Some(_freeing) = Freeing::take(job_id) else {
        return Ok(());
    };
    let Some(mut cursor) = sqlx::query_scalar::<_, Option<String>>(
        // `error` cleared: on a serving or freeing archive it only ever says
        // why a rebuild is waiting (`wait_for_rebuild`), said again below if
        // it still is.
        "UPDATE job_archives SET state = 'freeing', error = NULL
         WHERE job_id = $1 AND state IN ('serving', 'freeing') RETURNING freed_through",
    )
    .bind(job_id)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(());
    };
    let pause = state.cfg.archive_free_pause;

    match free_plan(state, job_id).await? {
        FreePlan::ByRack => {}
        FreePlan::Rebuild { job_rows, total_rows } => {
            tracing::info!(%job_id, job_rows, total_rows, "freeing an archived job by rebuilding the analysis tables");
            match rebuild_tables(state, job_id).await {
                Ok(Rebuilt::Done { kept_records }) => {
                    tracing::info!(%job_id, kept_records, "rebuilt the analysis tables without the archived job");
                }
                Ok(Rebuilt::Deferred(why)) => return wait_for_rebuild(state, job_id, &why).await,
                Err(err) if err.db_code.as_deref() == Some(crate::error::LOCK_NOT_AVAILABLE) => {
                    let why = "a long query or write held the analysis tables past the lock wait: the nightly dump?";
                    return wait_for_rebuild(state, job_id, why).await;
                }
                Err(err) => return Err(err),
            }
        }
        FreePlan::Wait(why) => return wait_for_rebuild(state, job_id, &why).await,
    }

    // The analyses and standings, by rack.
    loop {
        let racks: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT r.rack FROM position_analysis_records r
             WHERE r.job_id = $1 AND r.game_index IS NULL AND r.rack > $2
             ORDER BY r.rack LIMIT $3",
        )
        .bind(job_id)
        .bind(cursor.as_deref().unwrap_or(""))
        .bind(FREE_BATCH_RACKS)
        .fetch_all(&state.pool)
        .await?;
        let Some(last) = racks.last().cloned() else {
            break;
        };
        let mut tx = state.pool.begin().await?;
        lock_freeing(&mut tx, job_id).await?;
        let records: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM position_analysis_records
             WHERE job_id = $1 AND game_index IS NULL AND rack = ANY($2)",
        )
        .bind(job_id)
        .bind(&racks)
        .fetch_all(&mut *tx)
        .await?;
        delete_records(&mut tx, &records).await?;
        sqlx::query("DELETE FROM opening_rack_progress WHERE job_id = $1 AND rack = ANY($2)")
            .bind(job_id)
            .bind(&racks)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE job_archives SET freed_through = $2 WHERE job_id = $1")
            .bind(job_id)
            .bind(&last)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        cursor = Some(last);
        tokio::time::sleep(pause).await;
    }

    // Whatever the racks did not reach: none, for an opening-rack job, whose
    // records are all opening racks and whose standings all have one.
    loop {
        let mut tx = state.pool.begin().await?;
        lock_freeing(&mut tx, job_id).await?;
        let records: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM position_analysis_records WHERE job_id = $1
             ORDER BY submitted_at DESC, id DESC LIMIT 1000",
        )
        .bind(job_id)
        .fetch_all(&mut *tx)
        .await?;
        let standings = sqlx::query(
            "DELETE FROM opening_rack_progress WHERE job_id = $1 AND rack IN (
                 SELECT rack FROM opening_rack_progress WHERE job_id = $1 LIMIT 5000)",
        )
        .bind(job_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        delete_records(&mut tx, &records).await?;
        tx.commit().await?;
        if records.is_empty() && standings == 0 {
            break;
        }
        tokio::time::sleep(pause).await;
    }

    // The requests, through `tasks_seed_unique_idx`. The cursor is not kept:
    // a resumed free walks the job's tasks again, deleting nothing for the
    // ones done, which is one pass over an index.
    let mut seed = i64::MIN;
    loop {
        let tasks: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT id, seed FROM tasks WHERE job_id = $1 AND seed > $2 ORDER BY seed LIMIT $3",
        )
        .bind(job_id)
        .bind(seed)
        .bind(FREE_BATCH_TASKS)
        .fetch_all(&state.pool)
        .await?;
        let Some(&(_, last)) = tasks.last() else {
            break;
        };
        let ids: Vec<Uuid> = tasks.iter().map(|(id, _)| *id).collect();
        let mut tx = state.pool.begin().await?;
        lock_freeing(&mut tx, job_id).await?;
        let deleted = sqlx::query("DELETE FROM opening_rack_requests WHERE task_id = ANY($1)")
            .bind(&ids)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        seed = last;
        if deleted > 0 {
            tokio::time::sleep(pause).await;
        }
    }

    let mut tx = state.pool.begin().await?;
    let census = sqlx::query_scalar::<_, Option<String>>(
        "UPDATE job_archives SET state = 'archived', completed_at = now()
         WHERE job_id = $1 AND state = 'freeing' RETURNING census",
    )
    .bind(job_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(census) = census {
        crate::audit::log_server_detail(&mut tx, "job.archived", job_id, &census.unwrap_or_default()).await?;
    }
    tx.commit().await?;
    tracing::info!(%job_id, "job archived");
    crate::routes::worker::push_after_change(state, job_id);
    Ok(())
}

/// The archive's row, locked for one batch, and still `freeing`: a purge or
/// delete waits for the batch, and is refused while the free goes on.
async fn lock_freeing(conn: &mut sqlx::PgConnection, job_id: Uuid) -> AppResult<()> {
    let state = sqlx::query_scalar::<_, String>("SELECT state FROM job_archives WHERE job_id = $1 FOR UPDATE")
        .bind(job_id)
        .fetch_optional(&mut *conn)
        .await?;
    if state.as_deref() != Some("freeing") {
        return Err(AppError::internal("the archive is no longer freeing"));
    }
    Ok(())
}

/// How [`free`] deletes an archived job's analyses.
#[derive(Debug, PartialEq)]
enum FreePlan {
    /// Rack by rack, a batch a transaction, resumable from `freed_through`.
    ByRack,
    /// By rebuilding the analysis tables around every other job's rows.
    Rebuild { job_rows: i64, total_rows: i64 },
    /// It should be rebuilt and cannot be yet, for this reason.
    Wait(String),
}

/// Rack by rack suits a job that is a small part of the analysis tables and
/// is hopeless for one that is most of them. A batch reaches its rows through
/// indexes, and the rows lie in the order they were written -- a job's racks
/// spread over its whole run, other jobs' between them -- so nearly every row
/// deleted costs a page read of its own. Freeing fa99891d that way (6.7
/// million records, 70 million moves and 142 million plies: 94% of the
/// tables) on db.t3.micro managed about 250 racks a minute while the
/// instance's I/O burst lasted, which is nine days for 3.2 million racks. It
/// drained the burst in forty minutes, and the site then answered 503s
/// (2026-12-10, ARCHIVE_PLAN.md "As built"). Reading the tables once in
/// order and keeping only the other jobs' rows took about twenty minutes.
/// So a job holding at least half of the records, and at least
/// `archive_rebuild_min_records` of them, is rebuilt. Below that the batches
/// finish in an hour or two, and are not worth the rebuild's table locks.
///
/// The share is the planner's: the job's frequency among `pg_stats`' most
/// common values of `job_id`, times `pg_class.reltuples`. Autovacuum's
/// ANALYZE keeps both, and reading them is free. A job holding half a table
/// is always among its most common values. A job missing from them, or a
/// table never analysed, is counted exactly instead, through the feed index;
/// either way that job is a small one.
///
/// A rebuild keeps writers off the tables while it copies (minutes), so it
/// waits for a moment when no job is active, rather than stall every
/// worker's upload.
async fn free_plan(state: &AppState, job_id: Uuid) -> AppResult<FreePlan> {
    let (total, freq): (f64, Option<f64>) = sqlx::query_as(
        "SELECT c.reltuples::float8,
                (SELECT s.most_common_freqs[array_position(s.most_common_vals::text::uuid[], $1)]
                   FROM pg_stats s
                  WHERE s.schemaname = current_schema()
                    AND s.tablename = 'position_analysis_records' AND s.attname = 'job_id')::float8
           FROM pg_class c WHERE c.oid = 'position_analysis_records'::regclass",
    )
    .bind(job_id)
    .fetch_one(&state.pool)
    .await?;
    let (job_rows, total_rows) = match freq {
        Some(freq) if total >= 0.0 => ((freq * total) as i64, total as i64),
        _ => {
            let job: i64 = sqlx::query_scalar("SELECT count(*) FROM position_analysis_records WHERE job_id = $1")
                .bind(job_id)
                .fetch_one(&state.pool)
                .await?;
            // -1: never vacuumed or analysed, so a table no bigger than
            // autovacuum's thresholds, and cheap to count.
            let total = if total >= 0.0 {
                (total as i64).max(job)
            } else {
                sqlx::query_scalar("SELECT count(*) FROM position_analysis_records").fetch_one(&state.pool).await?
            };
            (job, total)
        }
    };
    let min = i64::try_from(state.cfg.archive_rebuild_min_records).unwrap_or(i64::MAX);
    if job_rows < min || job_rows.saturating_mul(2) < total_rows {
        return Ok(FreePlan::ByRack);
    }
    if let Some(active) = active_job(&state.pool).await? {
        return Ok(FreePlan::Wait(format!("job {active} is active")));
    }
    Ok(FreePlan::Rebuild { job_rows, total_rows })
}

async fn active_job<'e>(conn: impl sqlx::PgExecutor<'e>) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar("SELECT id FROM jobs WHERE status = 'active' ORDER BY created_at LIMIT 1")
        .fetch_optional(conn)
        .await?)
}

/// Leaves a free that should rebuild for the sweep to try again: the archive
/// stays `freeing`, serving from the archive with every row still present,
/// and its `error` says why (the admin page shows it; [`free`] clears it).
async fn wait_for_rebuild(state: &AppState, job_id: Uuid, why: &str) -> AppResult<()> {
    let note = format!(
        "waiting to rebuild the analysis tables ({why}); tried again every {} minutes",
        RESUME_SWEEP_INTERVAL.as_secs() / 60
    );
    sqlx::query("UPDATE job_archives SET error = $2 WHERE job_id = $1 AND state = 'freeing'")
        .bind(job_id)
        .bind(&note)
        .execute(&state.pool)
        .await?;
    tracing::warn!(%job_id, why, "an archived job's rebuild waits; the sweep tries again");
    Ok(())
}

#[derive(Debug)]
enum Rebuilt {
    Done { kept_records: u64 },
    Deferred(String),
}

/// The analysis tables, parents first.
const ANALYSIS_TABLES: &str =
    "position_analysis_records, position_analysis_moves, position_analysis_plies, position_analysis_inference";

/// Frees an archived job's analyses by rebuilding the four tables without
/// them: every other job's records, moves, plies and inference are copied
/// into temporary tables, the four are truncated, and the copies are put
/// back. TRUNCATE gives the files' space back at commit, which deleting rows
/// never does (no `VACUUM FULL` of these tables after). The ids are kept, and
/// the sequences are not reset.
///
/// One transaction, so a rebuild stopped anywhere -- a restart, an error, a
/// lock it could not get -- leaves nothing changed and nothing behind (the
/// temporary tables go with it), and is simply run again. While it copies it
/// holds SHARE ROW EXCLUSIVE on the tables. That lets every read through,
/// the site's lookups and pages and the nightly dump included, and keeps
/// every write out, so no row can be written after its table is copied and
/// lost to the truncate. That mode conflicts with itself too, so two
/// rebuilds never both copy and then deadlock on the upgrade. The swap then
/// takes ACCESS EXCLUSIVE, which every read waits for, for the few minutes
/// of putting the rows back. Both locks wait at most
/// `archive_rebuild_lock_wait`. A long reader (the dump) fails the rebuild
/// rather than queue the site behind it, and the sweep tries again. The
/// archive's row is locked throughout, as for a batch ([`lock_freeing`]).
///
/// Memory stays at the session's `work_mem`: the instance has 1 GB. The
/// copies need disk for the kept rows twice over, briefly, which is small
/// beside what the truncate gives back: a rebuild only runs for a job that
/// holds most of the rows.
///
/// The standings and requests are not rebuilt. [`free`]'s later loops
/// delete them through `(job_id, rack)` and the task index, whose rows were
/// written together, so their batches read pages in a row: 3.2 million
/// standings took 27 minutes in production.
async fn rebuild_tables(state: &AppState, job_id: Uuid) -> AppResult<Rebuilt> {
    let started = std::time::Instant::now();
    let mut tx = state.pool.begin().await?;
    lock_freeing(&mut tx, job_id).await?;
    sqlx::query(&format!("SET LOCAL lock_timeout = '{}ms'", state.cfg.archive_rebuild_lock_wait.as_millis()))
        .execute(&mut *tx)
        .await?;
    sqlx::query(&format!("LOCK TABLE {ANALYSIS_TABLES} IN SHARE ROW EXCLUSIVE MODE")).execute(&mut *tx).await?;
    // Under the lock: a job activated since the plan writes nothing until it
    // is released, and would only wait the copy out, but it is the moment the
    // plan said to wait for.
    if let Some(active) = active_job(&mut *tx).await? {
        tx.rollback().await?;
        return Ok(Rebuilt::Deferred(format!("job {active} is active")));
    }

    // Temporary tables, dropped at commit or with a rollback. Each statement
    // naming one is not kept prepared on the pooled connection: the next
    // rebuild's tables are new ones of the same names.
    let ddl = [
        "CREATE TEMP TABLE archive_keep_records (LIKE position_analysis_records) ON COMMIT DROP",
        "CREATE TEMP TABLE archive_keep_moves (LIKE position_analysis_moves) ON COMMIT DROP",
        "CREATE TEMP TABLE archive_keep_plies (LIKE position_analysis_plies) ON COMMIT DROP",
        "CREATE TEMP TABLE archive_keep_inference (LIKE position_analysis_inference) ON COMMIT DROP",
    ];
    for statement in ddl {
        sqlx::query(statement).persistent(false).execute(&mut *tx).await?;
    }
    let records = sqlx::query(
        "INSERT INTO archive_keep_records SELECT * FROM position_analysis_records WHERE job_id <> $1",
    )
    .bind(job_id)
    .persistent(false)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    // Keyed and analysed, so the children's copies below join to it by hash
    // or by index as the planner judges, with sizes it knows.
    for statement in ["ALTER TABLE archive_keep_records ADD PRIMARY KEY (id)", "ANALYZE archive_keep_records"] {
        sqlx::query(statement).persistent(false).execute(&mut *tx).await?;
    }
    let moves = sqlx::query(
        "INSERT INTO archive_keep_moves SELECT m.* FROM position_analysis_moves m
         WHERE m.record_id IN (SELECT id FROM archive_keep_records)",
    )
    .persistent(false)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    for statement in ["ALTER TABLE archive_keep_moves ADD PRIMARY KEY (id)", "ANALYZE archive_keep_moves"] {
        sqlx::query(statement).persistent(false).execute(&mut *tx).await?;
    }
    let plies = sqlx::query(
        "INSERT INTO archive_keep_plies SELECT p.* FROM position_analysis_plies p
         WHERE p.move_id IN (SELECT id FROM archive_keep_moves)",
    )
    .persistent(false)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let inference = sqlx::query(
        "INSERT INTO archive_keep_inference SELECT i.* FROM position_analysis_inference i
         WHERE i.record_id IN (SELECT id FROM archive_keep_records)",
    )
    .persistent(false)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let copied = started.elapsed();

    sqlx::query(&format!("LOCK TABLE {ANALYSIS_TABLES} IN ACCESS EXCLUSIVE MODE")).execute(&mut *tx).await?;
    sqlx::query(
        "TRUNCATE position_analysis_plies, position_analysis_moves, position_analysis_inference,
                  position_analysis_records",
    )
    .execute(&mut *tx)
    .await?;
    for (table, copy, expected) in [
        ("position_analysis_records", "archive_keep_records", records),
        ("position_analysis_moves", "archive_keep_moves", moves),
        ("position_analysis_plies", "archive_keep_plies", plies),
        ("position_analysis_inference", "archive_keep_inference", inference),
    ] {
        let put = sqlx::query(&format!("INSERT INTO {table} SELECT * FROM {copy}"))
            .persistent(false)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if put != expected {
            // Unreachable while the lock holds; a rollback undoes the truncate.
            return Err(AppError::internal(format!("{table}: copied {expected} rows, put back {put}")));
        }
    }
    tx.commit().await?;
    tracing::info!(
        %job_id, records, moves, plies, inference,
        copy_seconds = copied.as_secs(), total_seconds = started.elapsed().as_secs(),
        "analysis tables rebuilt"
    );
    // Fresh statistics: the planner's were of the tables before.
    sqlx::query(&format!("ANALYZE {ANALYSIS_TABLES}")).execute(&state.pool).await?;
    Ok(Rebuilt::Done { kept_records: records })
}

/// Deletes records and everything under them, children first: each child
/// table by its parent's index, so the cascades the records' delete would
/// run find nothing left to do.
async fn delete_records(conn: &mut sqlx::PgConnection, records: &[i64]) -> AppResult<()> {
    if records.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "DELETE FROM position_analysis_plies p USING position_analysis_moves m
         WHERE p.move_id = m.id AND m.record_id = ANY($1)",
    )
    .bind(records)
    .execute(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM position_analysis_moves WHERE record_id = ANY($1)")
        .bind(records)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM position_analysis_inference WHERE record_id = ANY($1)")
        .bind(records)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM position_analysis_records WHERE id = ANY($1)")
        .bind(records)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Startup and the sweep
// ---------------------------------------------------------------------------

/// Startup reaper. A row left `building` belongs to a process that is gone:
/// failed, and what it wrote removed, as an export left `running` is failed.
pub async fn fail_orphaned(state: &AppState) -> AppResult<u64> {
    let mut tx = state.pool.begin().await?;
    let orphans: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "UPDATE job_archives
         SET state = 'failed', completed_at = now(),
             error = 'the server restarted while this archive was building'
         WHERE state = 'building' RETURNING job_id, attempt",
    )
    .fetch_all(&mut *tx)
    .await?;
    for (job_id, _) in &orphans {
        sqlx::query("DELETE FROM job_archive_blocks WHERE job_id = $1").bind(job_id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    for (job_id, attempt) in &orphans {
        remove_attempt_objects(state, *job_id, *attempt).await;
    }
    Ok(orphans.len() as u64)
}

/// Picks up every archive that is serving or freeing and that this process is
/// not freeing, each on a task of its own: at startup, and every
/// [`RESUME_SWEEP_INTERVAL`] after.
pub async fn resume(state: &AppState) -> AppResult<usize> {
    let jobs: Vec<Uuid> =
        sqlx::query_scalar("SELECT job_id FROM job_archives WHERE state IN ('serving', 'freeing')")
            .fetch_all(&state.pool)
            .await?;
    let mut started = 0;
    for job_id in jobs {
        if FREEING.lock().expect("freeing set poisoned").contains(&job_id) {
            continue;
        }
        started += 1;
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(err) = free(&state, job_id).await {
                tracing::error!(%job_id, error = %err.message, "resuming an archive's free failed; the sweep tries again");
            }
        });
    }
    Ok(started)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn items(rack: &str) -> Vec<serde_json::Value> {
        vec![
            json!({"analysis": 1, "rank": 1, "move": format!("8G {rack}"), "score": 30, "equity": 32.5,
                   "iterations": null, "win_percentage": null, "plies": []}),
            json!({"analysis": 1, "rank": 2, "move": "8H ZA", "score": 22, "equity": 0.1 + 0.2,
                   "iterations": 7, "win_percentage": 51.25,
                   "plies": [{"ply": 0, "bingo_percentage": 1.5, "average_score": 20.0}]}),
        ]
    }

    /// Lays racks out in blocks the way the build does: whole racks, a block
    /// closed once it reaches `target` bytes.
    fn blocks_of(racks: &[String], target: usize) -> (Vec<u8>, Vec<Block>) {
        let mut file = Vec::new();
        let mut blocks = Vec::new();
        let mut lines = Vec::new();
        let mut first: Option<String> = None;
        let close = |first: String, lines: Vec<u8>, file: &mut Vec<u8>, blocks: &mut Vec<Block>| {
            let member = encode_block(&lines).unwrap();
            blocks.push(Block {
                block: blocks.len() as i32,
                first_rack: first,
                byte_offset: file.len() as i64,
                byte_length: member.len() as i32,
            });
            file.extend_from_slice(&member);
        };
        for rack in racks {
            first.get_or_insert_with(|| rack.clone());
            lines.extend_from_slice(&search_line(rack, &items(rack)));
            if lines.len() >= target {
                close(first.take().unwrap(), std::mem::take(&mut lines), &mut file, &mut blocks);
            }
        }
        if let Some(first) = first {
            close(first, lines, &mut file, &mut blocks);
        }
        (file, blocks)
    }

    /// The block a lookup would read: the greatest first rack at or before
    /// the rack, as the index query picks it.
    fn block_for_in<'a>(blocks: &'a [Block], rack: &str) -> Option<&'a Block> {
        blocks.iter().filter(|b| b.first_rack.as_str() <= rack).max_by(|a, b| a.first_rack.cmp(&b.first_rack))
    }

    fn racks(n: usize) -> Vec<String> {
        let mut racks: Vec<String> = (0..n).map(|i| format!("A{i:06}")).collect();
        racks.sort();
        racks
    }

    /// U-ARCH-1: a block inflates to the lines that went in, and every rack's
    /// items come back from the block a lookup picks -- the first rack of a
    /// block, its last, and those between -- exactly as written.
    #[test]
    fn every_rack_is_found_in_the_block_a_lookup_picks() {
        let racks = racks(500);
        let (file, blocks) = blocks_of(&racks, 4096);
        assert!(blocks.len() > 5, "several blocks: {}", blocks.len());
        for rack in &racks {
            let block = block_for_in(&blocks, rack).expect("a block");
            let member = &file[block.byte_offset as usize..(block.byte_offset + block.byte_length as i64) as usize];
            let text = decode_block(member).unwrap();
            assert_eq!(find_in_block(&text, rack).unwrap(), Some(items(rack)), "{rack}");
        }
        // The first and last rack of a block are the edges.
        let second = &blocks[1];
        let member = &file[second.byte_offset as usize..(second.byte_offset + second.byte_length as i64) as usize];
        let held = racks_in_block(&decode_block(member).unwrap()).unwrap();
        assert_eq!(held.first(), Some(&second.first_rack));
        let next = racks.iter().position(|r| *r == blocks[2].first_rack).unwrap();
        assert_eq!(held.last(), Some(&racks[next - 1]), "the block ends just before the next one starts");
    }

    /// U-ARCH-2: a rack is never split across two blocks, however long its
    /// line is beside the block size.
    #[test]
    fn a_rack_never_spans_two_blocks() {
        let racks = racks(200);
        let (file, blocks) = blocks_of(&racks, 100);
        let mut seen = Vec::new();
        for block in &blocks {
            let member = &file[block.byte_offset as usize..(block.byte_offset + block.byte_length as i64) as usize];
            let text = decode_block(member).unwrap();
            assert!(text.ends_with('\n'), "a block ends at a line's end");
            seen.extend(racks_in_block(&text).unwrap());
        }
        assert_eq!(seen, racks, "every rack once, in order, whole");
    }

    /// U-ARCH-3: a rack before the first block, between two racks, or after
    /// the last finds nothing, and no rack is found by a prefix of its name.
    #[test]
    fn a_rack_never_analysed_is_found_nowhere() {
        let racks = racks(50);
        let (file, blocks) = blocks_of(&racks, 1024);
        assert!(block_for_in(&blocks, "A").is_none(), "before the first block");
        for missing in ["A0000045", "A00004", "B"] {
            let block = block_for_in(&blocks, missing).unwrap();
            let member = &file[block.byte_offset as usize..(block.byte_offset + block.byte_length as i64) as usize];
            assert_eq!(find_in_block(&decode_block(member).unwrap(), missing).unwrap(), None, "{missing}");
        }
    }

    /// U-ARCH-4: the file is one `.gz` to anything that reads concatenated
    /// members, as `zcat` does.
    #[test]
    fn the_file_reads_whole_as_one_gzip_stream() {
        let racks = racks(300);
        let (file, blocks) = blocks_of(&racks, 2048);
        assert!(blocks.len() > 1);
        let mut whole = String::new();
        flate2::read::MultiGzDecoder::new(&file[..]).read_to_string(&mut whole).unwrap();
        let expected: Vec<u8> = racks.iter().flat_map(|r| search_line(r, &items(r))).collect();
        assert_eq!(whole.as_bytes(), &expected[..]);
    }

    /// U-ARCH-5: a line is the rack, then its items, and parses back as JSON
    /// whatever the rack holds.
    #[test]
    fn a_line_starts_with_its_rack() {
        let line = search_line("??AEIRT", &items("X"));
        let text = std::str::from_utf8(&line).unwrap();
        assert!(text.starts_with("{\"rack\":\"??AEIRT\",\"items\":["), "{text}");
        let parsed: serde_json::Value = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(parsed["rack"], "??AEIRT");
        assert_eq!(parsed["items"], json!(items("X")));
    }

    /// U-ARCH-6: the sample reservoir holds what it is offered until full,
    /// then stays at its size.
    #[test]
    fn a_reservoir_keeps_its_size() {
        let mut rng = rand::thread_rng();
        let mut reservoir = Reservoir::new(10);
        for i in 0..5 {
            reservoir.offer(&i.to_string(), &mut rng);
        }
        assert_eq!(reservoir.items.len(), 5);
        for i in 5..1000 {
            reservoir.offer(&i.to_string(), &mut rng);
        }
        assert_eq!(reservoir.items.len(), 10);
        assert_eq!(reservoir.seen, 1000);
    }
}
