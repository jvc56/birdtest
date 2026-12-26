pub mod dispatch;
pub mod game;
pub mod game_pair;
pub mod handler;
pub mod leave_gen;
pub mod opening_rack;
pub mod plausibility;
pub mod racks;
pub mod registry;

use crate::error::AppResult;
use crate::models::job::NamedPlayerConfig;
use handler::{
    GameRequest, GameResultsRecord, InferenceSummary, MoveEntry, PlayerSpec, PlyStats,
    PositionAnalysis,
};
use racks::LetterDistribution;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// The advisory-lock namespace for dispatch decisions. Postgres advisory locks
/// are a single flat 64-bit space shared by every user of them, so the
/// two-argument form's first key is a namespace and the second identifies the
/// job.
const DISPATCH_LOCK_NAMESPACE: i32 = 1;

/// Serialize one job's dispatch decisions against each other, for the rest of
/// the caller's transaction.
///
/// Every job type needs this, for the same reason: what to hand out next is
/// decided from reads that a concurrent claim's uncommitted writes are
/// invisible to.
///
/// - **Games, game pairs and opening racks** pick the next seed with
///   `MAX(seed)`, so two overlapping claims compute the same one. The
///   `(job_id, seed)` unique index catches that, but only by failing the loser,
///   and `scheduler::claim` gave up after three attempts (it has eight rounds
///   now) -- so past three-way contention on one job a worker was told `204`
///   while work existed. The lock costs nothing that was not already being
///   paid: `issue_claim` bumps
///   `jobs.claims_issued`, which takes the job's row lock until commit, so
///   claims against one job already serialize. This only moves the start of
///   that window earlier, turning a lost race into a short wait.
/// - **Leave generation** additionally decides which racks are still out and
///   whether the generation can close; see `leave_gen::next_step`.
///
/// Per job, so claims for other jobs are unaffected, and transaction-scoped, so
/// it is released on commit, on rollback, and on a dropped connection.
/// `hashtext` may collide, which costs two unrelated jobs a little
/// serialization and nothing else.
pub(crate) async fn lock_job_dispatch(conn: &mut PgConnection, job_id: Uuid) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2::text))")
        .bind(DISPATCH_LOCK_NAMESPACE)
        .bind(job_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Jobs whose dispatch lock this process is holding for a long time: a leave
/// generation's universe being seeded (tens of seconds), a purge, a delete or
/// an opening-rack job's consensus edit (minutes, for a large job).
///
/// A claim for such a job skips it without asking the database. The bounded
/// wait of [`try_lock_job_dispatch`] alone was not enough: each waiter holds a
/// pool connection for the whole [`DISPATCH_LOCK_WAIT_MS`], and a job that
/// handed out nothing fell behind its share and so headed every worker's
/// candidate list (it is lifted as it is passed over now) -- a fleet of idle workers polling every five seconds held
/// the twenty-connection pool on it, and submissions for every other job
/// queued. In-process is enough because the service is a single instance
/// (`desired_count` is validated to at most one); the advisory lock is still
/// what makes the hold safe, and this only spares the wait.
///
/// A purge, a delete or a consensus edit also holds every open claim of the
/// job ([`HoldKind::Claims`]), so a submission or decline for one of them is
/// answered at once rather than waiting out its lock timeout on a connection;
/// and if it ends without committing -- the request dropped at the load
/// balancer's timeout, a deadlock -- the job's claims are not reclaimed for a
/// heartbeat timeout afterwards: their heartbeats were skipped while it held
/// them, not missed. (An edit's claims outlive it even when it commits, so
/// its hold never says it committed.) The consensus edit came after the
/// rest and took the same locks without the hold, stalling the pool as a
/// purge once did, until the October 2026 audit.
#[derive(Clone, Default)]
pub struct DispatchHolds(std::sync::Arc<std::sync::Mutex<HoldsInner>>);

#[derive(Default)]
struct HoldsInner {
    /// Per job, how many holds of each kind: `[dispatch only, claims]`.
    held: std::collections::HashMap<Uuid, [usize; 2]>,
    /// Jobs whose claims-holding hold ended without committing, and until
    /// when their claims are not reclaimed.
    reclaim_not_before: std::collections::HashMap<Uuid, std::time::Instant>,
    /// Per job, how many purges and deletes have taken a claims hold: what
    /// an action that waited on the job's row compares, since the hold itself
    /// can be gone by the time it wakes. A consensus edit's hold is not
    /// counted: it empties nothing.
    claims_holds_taken: std::collections::HashMap<Uuid, u64>,
}

/// What a [`DispatchHold`] holds besides the job's dispatch lock.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HoldKind {
    /// Nothing else: a seeding. Submissions go ahead.
    DispatchOnly,
    /// Every open claim of the job as well: a purge, a delete or a consensus
    /// edit.
    Claims,
}

impl DispatchHolds {
    /// Marks the job held until the returned guard is dropped. `grace` is how
    /// long the job's claims are spared reclamation if a [`HoldKind::Claims`]
    /// hold is dropped without [`DispatchHold::committed`].
    pub fn hold(&self, job_id: Uuid, kind: HoldKind, grace: std::time::Duration) -> DispatchHold {
        let mut inner = self.0.lock().expect("dispatch holds poisoned");
        inner.held.entry(job_id).or_insert([0, 0])[kind as usize] += 1;
        DispatchHold { holds: self.clone(), job_id, kind, grace, committed: false }
    }

    /// A [`HoldKind::Claims`] hold for a purge or a delete, unless one is
    /// already held on the job: the check and the hold under one lock, so of
    /// two purges or deletes arriving together exactly one gets it. Counted
    /// in [`Self::claims_holds_taken`].
    pub fn try_hold_claims(&self, job_id: Uuid, grace: std::time::Duration) -> Option<DispatchHold> {
        self.try_claims(job_id, grace, true)
    }

    /// The same for a consensus edit, which is not counted: the count is the
    /// finish check's purge witness, and an edit deletes nothing.
    pub fn try_hold_claims_uncounted(
        &self,
        job_id: Uuid,
        grace: std::time::Duration,
    ) -> Option<DispatchHold> {
        self.try_claims(job_id, grace, false)
    }

    fn try_claims(&self, job_id: Uuid, grace: std::time::Duration, counted: bool) -> Option<DispatchHold> {
        let mut inner = self.0.lock().expect("dispatch holds poisoned");
        let counts = inner.held.entry(job_id).or_insert([0, 0]);
        if counts[HoldKind::Claims as usize] > 0 {
            return None;
        }
        counts[HoldKind::Claims as usize] += 1;
        if counted {
            *inner.claims_holds_taken.entry(job_id).or_insert(0) += 1;
        }
        Some(DispatchHold { holds: self.clone(), job_id, kind: HoldKind::Claims, grace, committed: false })
    }

    /// How many purges or deletes of the job have started in this process
    /// (consensus edits are not counted).
    pub fn claims_holds_taken(&self, job_id: Uuid) -> u64 {
        self.0
            .lock()
            .expect("dispatch holds poisoned")
            .claims_holds_taken
            .get(&job_id)
            .copied()
            .unwrap_or(0)
    }

    /// Whether claims should skip the job.
    pub fn is_held(&self, job_id: Uuid) -> bool {
        self.0.lock().expect("dispatch holds poisoned").held.contains_key(&job_id)
    }

    /// Whether the job's open claims are held, so a submission or decline for
    /// one would only wait.
    pub fn claims_held(&self, job_id: Uuid) -> bool {
        self.0
            .lock()
            .expect("dispatch holds poisoned")
            .held
            .get(&job_id)
            .is_some_and(|counts| counts[HoldKind::Claims as usize] > 0)
    }

    /// Whether any job's claims are held at all -- the cheap check that lets a
    /// submission skip looking up its job the rest of the time.
    pub fn any_claims_held(&self) -> bool {
        self.0
            .lock()
            .expect("dispatch holds poisoned")
            .held
            .values()
            .any(|counts| counts[HoldKind::Claims as usize] > 0)
    }

    /// `job_ids` less the jobs whose claims are in their post-hold grace.
    pub fn reclaimable(&self, job_ids: &[Uuid]) -> Vec<Uuid> {
        let mut inner = self.0.lock().expect("dispatch holds poisoned");
        let now = std::time::Instant::now();
        inner.reclaim_not_before.retain(|_, until| *until > now);
        job_ids.iter().copied().filter(|id| !inner.reclaim_not_before.contains_key(id)).collect()
    }
}

/// See [`DispatchHolds::hold`].
pub struct DispatchHold {
    holds: DispatchHolds,
    job_id: Uuid,
    kind: HoldKind,
    grace: std::time::Duration,
    committed: bool,
}

impl DispatchHold {
    /// The holder's transaction committed: its claims are gone, not spared.
    pub fn committed(&mut self) {
        self.committed = true;
    }
}

impl Drop for DispatchHold {
    fn drop(&mut self) {
        let mut inner = self.holds.0.lock().expect("dispatch holds poisoned");
        if let Some(counts) = inner.held.get_mut(&self.job_id) {
            counts[self.kind as usize] -= 1;
            if counts == &[0, 0] {
                inner.held.remove(&self.job_id);
            }
        }
        if self.kind == HoldKind::Claims && !self.committed {
            inner
                .reclaim_not_before
                .insert(self.job_id, std::time::Instant::now() + self.grace);
        }
    }
}

/// How long a claim waits for a job's dispatch lock before giving up on that
/// job and trying the next one.
///
/// Ordinary contention is milliseconds -- a claim transaction is a handful of
/// indexed statements -- so this is never reached in normal operation. It
/// exists for the one holder that is not ordinary: seeding a leave-generation
/// generation's rack universe is millions of rows and tens of seconds, and the
/// task that seeds it holds this very lock throughout. Without a bound,
/// every other claim for that job blocks for the duration *while holding a
/// pool connection*, and the pool is twenty -- so one slow claim on one job
/// stalls submissions and the dashboard for the whole server. With it, the
/// waiting workers go elsewhere (`Acquired::Busy`).
const DISPATCH_LOCK_WAIT_MS: u32 = 2_000;

/// Take the job's dispatch lock, giving up after [`DISPATCH_LOCK_WAIT_MS`].
///
/// `false` means another claim holds it: `Acquired::Busy`, which the scheduler
/// does not read as "no work" -- the job is not lifted as passed over, only left
/// out of the rest of that request. The caller must not
/// issue further statements on this connection, since the timed-out statement
/// aborted the transaction; every caller returns straight away and the claim
/// path rolls back. Public for the tests that make a leave claim decision by
/// hand, under the lock a claim takes.
pub async fn try_lock_job_dispatch(
    conn: &mut PgConnection,
    job_id: Uuid,
) -> AppResult<bool> {
    sqlx::query(&format!("SET LOCAL lock_timeout = '{DISPATCH_LOCK_WAIT_MS}ms'"))
        .execute(&mut *conn)
        .await?;
    let taken = sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2::text))")
        .bind(DISPATCH_LOCK_NAMESPACE)
        .bind(job_id)
        .execute(&mut *conn)
        .await;
    match taken {
        Ok(_) => {
            // The bound covers the wait for *this* lock only; the rest of the
            // claim transaction takes ordinary row locks and should wait for
            // them as it always has.
            sqlx::query("SET LOCAL lock_timeout = DEFAULT")
                .execute(&mut *conn)
                .await?;
            Ok(true)
        }
        Err(err) => {
            let err: crate::error::AppError = err.into();
            if err.db_code.as_deref() == Some(crate::error::LOCK_NOT_AVAILABLE) {
                tracing::debug!(%job_id, "another claim holds this job's dispatch lock");
                Ok(false)
            } else {
                Err(err)
            }
        }
    }
}

/// Take the job's dispatch lock only if nobody holds it, without waiting.
///
/// For background work that any later claim will ask for again if it does not
/// happen now: waiting would hold a pool connection for as long as the holder
/// runs, and the holder may be another copy of the same work.
pub(crate) async fn try_lock_job_dispatch_now(
    conn: &mut PgConnection,
    job_id: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_xact_lock($1, hashtext($2::text))")
        .bind(DISPATCH_LOCK_NAMESPACE)
        .bind(job_id)
        .fetch_one(conn)
        .await?)
}

/// Mark a job completed because its finish condition was met -- unless it was
/// purged after the evidence for that decision was read.
///
/// The finish check reads a job's results and then writes its status, holding
/// no lock across the two: one held across the read would stall that job's
/// claims or submissions for an aggregate over its whole history. A purge that
/// landed in between left the job `completed` with every result the check had
/// seen deleted, and a completed job cannot be reactivated, so the admin's
/// restart was undone for good.
///
/// `claims_issued` is the witness. It only ever grows, except that a purge
/// zeroes it, and the caller reads it before reading the results -- so a purge
/// in between leaves it below what was observed, and the update does nothing.
/// Returns whether the job was completed.
///
/// `purged_since` is a second witness, asked after the update and before its
/// commit: a purge of a small job, then as many fresh claims as the check
/// observed, all between its reads and its update, would pass the first. It
/// is `DispatchHolds::claims_holds_taken` compared with a count read before
/// the check read anything.
///
/// `finish` is what the check completed the job on. A match-test verdict is
/// stored with the completion (`jobs.test_decided_*`), and it or
/// `reached_target` is the audit row's reason.
///
/// An opening-rack job is also re-checked here for every rack settled. A
/// consensus edit is neither a purge nor a status change: it leaves the job
/// active and moves `racks_settled` down. A check that read the job settled
/// before the edit committed, and whose update then waited on the edit's row
/// lock, completed the job with the racks the edit had just unsettled, never
/// to be reissued. In the update's own predicate, Postgres re-evaluates it
/// on the row the edit committed.
pub async fn complete_unless_purged(
    pool: &sqlx::PgPool,
    job_id: Uuid,
    observed_claims_issued: i64,
    finish: Finish,
    purged_since: impl Fn() -> bool,
) -> AppResult<bool> {
    let decided = match finish {
        Finish::Test(test, units) => Some((test, units)),
        Finish::ReachedTarget | Finish::RacksAnalysed => None,
    };
    let status = decided.map(|(test, _)| test.status.as_str());
    let mut tx = pool.begin().await?;
    let completed = sqlx::query(
        "UPDATE jobs SET status = 'completed', allocation = 0,
                         test_decided_status = $3, test_decided_lower = $4,
                         test_decided_upper = $5, test_decided_units = $6
         WHERE id = $1 AND status = 'active' AND claims_issued >= $2
           AND (job_type <> 'opening_rack'
                OR racks_settled >= (SELECT c.total_racks FROM job_opening_rack_config c
                                     WHERE c.job_id = jobs.id))",
    )
    .bind(job_id)
    .bind(observed_claims_issued)
    .bind(status)
    .bind(decided.map(|(test, _)| test.lower))
    .bind(decided.map(|(test, _)| test.upper))
    .bind(decided.map(|(_, units)| units as i64))
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    // Asked with the job's row locked: a purge that has not yet committed
    // waits for this commit, and then purges the completed job as it would
    // any other.
    if completed && purged_since() {
        tx.rollback().await?;
        return Ok(false);
    }
    if completed {
        crate::audit::log_server_completion(&mut tx, job_id, finish.reason()).await?;
    }
    tx.commit().await?;
    Ok(completed)
}

/// What a job's own finish condition completed it on.
#[derive(Debug, Clone, Copy)]
pub enum Finish {
    /// A games or pairs job's match-test verdict, and the units it had then.
    /// Kept with the job (`jobs.test_decided_*`): results still in flight
    /// move the live interval afterwards, and this is the decision that
    /// stands.
    Test(crate::stats::match_test::TestResult, u64),
    /// A games or pairs job that runs no test played its `max_units`. There
    /// is no verdict to keep, so `test_decided_*` stay NULL and the audit
    /// row's reason is what says why it stopped.
    ReachedTarget,
    /// An opening-rack job's racks were all handed out and settled.
    RacksAnalysed,
}

impl Finish {
    /// The `job.completed` audit row's reason, which is what the job page
    /// reads (`jobstats::Completion`). None for the one job type with a single
    /// way to finish.
    pub fn reason(self) -> Option<&'static str> {
        match self {
            Finish::Test(test, _) => Some(test.status.as_str()),
            Finish::ReachedTarget => Some("reached_target"),
            Finish::RacksAnalysed => None,
        }
    }
}

pub async fn load_player_spec(
    conn: &mut PgConnection,
    player_config_id: Uuid,
) -> AppResult<PlayerSpec> {
    let config = sqlx::query_as::<_, NamedPlayerConfig>(&format!(
        "{} WHERE pc.id = $1",
        NamedPlayerConfig::SELECT
    ))
    .bind(player_config_id)
    .fetch_one(conn)
    .await?;
    Ok(config.into())
}

/// What a job pins that is not per-player: the rules variant, the board, and
/// the letter distribution -- the last as the actual bytes of the row, parsed.
///
/// The server enumerates rack universes and builds KLVs from that
/// distribution, so it must be the pinned bytes rather than a file on the
/// server's disk. There is no server-side copy of the data to disagree with.
pub struct JobData {
    pub variant: String,
    pub letterdist_name: String,
    pub letterdist: LetterDistribution,
    /// The pinned board layout's name, which is what the worker's request
    /// states. The bytes stay on the row: nothing server-side reads a layout.
    pub layout_name: String,
    /// Run-wide MAGPIE settings every request states.
    pub bingo_bonus: i32,
    pub sim_cutoff: f64,
}

/// The job settings every request and every rack enumeration is built from.
/// `pub` rather than crate-private so a test can make one claim decision the
/// way the claim path makes it.
pub async fn load_job_data(conn: &mut PgConnection, job_id: Uuid) -> AppResult<JobData> {
    let row = sqlx::query(
        "SELECT j.variant, j.bingo_bonus, j.sim_cutoff, ld.name AS ld_name,
                ld.content AS ld_content, layout.name AS layout_name
         FROM jobs j
         JOIN input_data ld ON ld.id = j.letterdist_id
         JOIN input_data layout ON layout.id = j.layout_id
         WHERE j.id = $1",
    )
    .bind(job_id)
    .fetch_one(conn)
    .await?;

    // NOT NULL by the role/content equivalence check on input_data: a
    // letterdist row without bytes cannot exist, so this is a schema
    // violation rather than a case to handle.
    let content: Vec<u8> = row.get("ld_content");
    let letterdist_name: String = row.get("ld_name");
    Ok(JobData {
        variant: row.get("variant"),
        letterdist: LetterDistribution::parse(&content, &letterdist_name)?,
        letterdist_name,
        layout_name: row.get("layout_name"),
        bingo_bonus: row.get("bingo_bonus"),
        sim_cutoff: row.get("sim_cutoff"),
    })
}

/// Writes the typed request row for a game or game-pair task.
///
/// The player ids are passed in rather than looked up from the names on the
/// request: the caller read them out of the job's config a moment ago, so
/// resolving them again was two round trips per claim, inside the job's
/// dispatch lock, to recover something already in hand.
pub(crate) async fn insert_game_request(
    conn: &mut PgConnection,
    task_id: Uuid,
    req: &GameRequest,
    player1_config_id: Uuid,
    player2_config_id: Uuid,
) -> AppResult<()> {
    let (p1, p2) = (player1_config_id, player2_config_id);
    sqlx::query(
        "INSERT INTO game_requests
             (task_id, variant, seed, num_games, player1_config_id,
              player2_config_id, capture_positions, letter_distribution,
              board_layout, capture_first_divergence)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(task_id)
    .bind(&req.variant)
    .bind(req.seed as i64)
    .bind(req.num_games)
    .bind(p1)
    .bind(p2)
    .bind(req.capture_positions)
    .bind(&req.letter_distribution)
    .bind(&req.board_layout)
    .bind(req.capture_first_divergence)
    .execute(conn)
    .await?;
    Ok(())
}

/// Reads a game or game-pair task's request back. The row carries what differs
/// per task; the players and the run-wide settings are the job's, from its
/// template.
pub(crate) async fn load_game_request(
    conn: &mut PgConnection,
    template: &dispatch::JobTemplate,
    task_id: Uuid,
) -> AppResult<GameRequest> {
    // The threading mode and the static bag are the job's, like the players,
    // and fixed at its creation: no task row repeats them.
    let (player1, player2, threading_mode, static_bag) = match &template.kind {
        dispatch::JobKind::Games { player1, player2, config } => {
            (player1, player2, &config.threading_mode, config.autoplay_static_bag)
        }
        dispatch::JobKind::GamePairs { player1, player2, config } => {
            (player1, player2, &config.threading_mode, config.autoplay_static_bag)
        }
        _ => return Err(template.mismatch("games")),
    };
    let row = game::load_game_request_row(conn, task_id).await?;
    Ok(GameRequest {
        variant: row.get("variant"),
        seed: game::seed_from_row(&row),
        num_games: row.get("num_games"),
        capture_positions: row.get("capture_positions"),
        capture_first_divergence: row.get("capture_first_divergence"),
        bingo_bonus: template.data.bingo_bonus,
        sim_cutoff: template.data.sim_cutoff,
        threading_mode: threading_mode.clone(),
        autoplay_static_bag: static_bag,
        letter_distribution: row.get("letter_distribution"),
        board_layout: row.get("board_layout"),
        player1: player1.clone(),
        player2: player2.clone(),
    })
}

/// How many ranked moves and plies a stored position keeps: its mover's
/// `num_plays_recorded` and `num_plies_recorded`. An opening rack has no mover
/// and keeps its one player's.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RecordedCaps {
    pub player1: (i32, i32),
    pub player2: (i32, i32),
}

impl RecordedCaps {
    /// One player's, for every position.
    pub(crate) fn one(plays: i32, plies: i32) -> Self {
        Self { player1: (plays, plies), player2: (plays, plies) }
    }

    fn of(&self, position: &PositionAnalysis) -> (i32, i32) {
        if position.player == Some(2) { self.player2 } else { self.player1 }
    }
}

/// Writes analysed positions and their top-ranked moves.
///
/// Shared by opening rack jobs (one position per rack) and by games jobs with
/// capture on (one per turn). Every row lands or the statement fails: a
/// submission's duplicates are refused before it gets here (two analyses of
/// one rack, two positions for one turn of a game), and a task has one slot
/// and one accepted result, so no other claim can have written these rows.
/// The unique indexes on `position_analysis_records` are what would turn a
/// breach of either into a failed submission rather than lost rows.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_position_analyses(
    conn: &mut PgConnection,
    job_id: Uuid,
    task_id: Uuid,
    claim_id: Uuid,
    positions: &[PositionAnalysis],
    caps: RecordedCaps,
) -> AppResult<()> {
    if positions.is_empty() {
        return Ok(());
    }

    // Everything below is written in multi-row statements rather than a
    // statement per position, and that is the difference between a submission
    // costing a handful of round trips and costing one per rack. An
    // opening-rack task carries `racks_per_batch` positions -- 500 by default
    // and up to 10,000 -- so row at a time meant thousands of round trips
    // inside the submit transaction, holding the task's row lock for all of
    // them. The batch sizes keep each statement well under Postgres's
    // 65,535-parameter ceiling.
    let mut record_ids: Vec<i64> = Vec::with_capacity(positions.len());
    for chunk in positions.chunks(RECORD_ROWS_PER_STATEMENT) {
        let mut builder = sqlx::QueryBuilder::new(
            "INSERT INTO position_analysis_records
                 (task_claim_id, task_id, job_id, rack, position, game_index,
                  turn_number, previous_move, previous_move_score, played_move,
                  played_move_score, num_moves, analysis) ",
        );
        builder.push_values(chunk.iter(), |mut b, position| {
            b.push_bind(claim_id)
                .push_bind(task_id)
                .push_bind(job_id)
                .push_bind(position.rack.clone())
                .push_bind(position.position.clone())
                .push_bind(position.game_index)
                .push_bind(position.turn_number)
                .push_bind(position.previous_move.clone())
                .push_bind(position.previous_move_score)
                .push_bind(position.played_move.clone())
                .push_bind(position.played_move_score)
                .push_bind(position.num_moves)
                .push_bind(position.analysis.as_str());
        });

        // A multi-row insert returns its rows in the order they were given,
        // so the ids line up with the positions.
        builder.push(" RETURNING id");
        let ids: Vec<i64> = builder.build_query_scalar().fetch_all(&mut *conn).await?;
        record_ids.extend(ids);
    }

    // Every move to write, across every position, with the record it belongs
    // to, its rank within that record, and how many of its plies to keep.
    let mut pending: Vec<(i64, i16, &MoveEntry, i32)> = Vec::new();
    for (&record_id, position) in record_ids.iter().zip(positions) {
        // The mover's num_plays_recorded, at least 1 by constraint; clamped
        // anyway rather than trusting the cast, and to i16 because that is
        // what `rank` is stored as.
        let (top_moves, top_plies) = caps.of(position);
        let kept = top_moves.clamp(0, i16::MAX as i32) as usize;
        for (rank, entry) in position.moves.iter().take(kept).enumerate() {
            pending.push((record_id, (rank + 1) as i16, entry, top_plies));
        }
    }

    let mut move_ids: Vec<i64> = Vec::with_capacity(pending.len());
    for chunk in pending.chunks(MOVE_ROWS_PER_STATEMENT) {
        let mut builder = sqlx::QueryBuilder::new(
            "INSERT INTO position_analysis_moves
                 (record_id, rank, move, score, equity, iterations, win_percentage,
                  blended_utility, mean_spread, fidelity_plies) ",
        );
        builder.push_values(chunk.iter(), |mut b, (record_id, rank, entry, _)| {
            b.push_bind(*record_id)
                .push_bind(*rank)
                .push_bind(entry.play.clone())
                .push_bind(entry.score)
                .push_bind(entry.equity)
                .push_bind(entry.iterations)
                // NULL for a static player, which simulates nothing.
                .push_bind(entry.win_percentage)
                .push_bind(entry.blended_utility)
                // NULL unless a solver chose the move.
                .push_bind(entry.mean_spread)
                .push_bind(entry.fidelity_plies);
        });
        // Returned in insertion order, so the ids line up with `pending` and
        // the per-ply rows can be attached without looking each move up.
        builder.push(" RETURNING id");
        let ids: Vec<i64> = builder.build_query_scalar().fetch_all(&mut *conn).await?;
        move_ids.extend(ids);
    }

    // Only a simming player produces per-ply statistics; for a static player
    // this is empty and nothing is written. A simmed opening-rack batch is
    // racks x moves x plies rows, which is why they go out in batches too.
    //
    // Kept to the plies the config records, the way moves are kept to the
    // plays it records: `num_plies_recorded` is what told the worker how many
    // to report, and nothing bounded what it sent -- a 64 MB body could hold
    // tens of thousands of ply rows per move.
    let plies: Vec<(i64, &PlyStats)> = move_ids
        .iter()
        .zip(pending.iter())
        .flat_map(|(move_id, (_, _, entry, top_plies))| {
            entry
                .plies
                .iter()
                .filter(move |ply| i32::from(ply.ply) < *top_plies)
                .map(move |ply| (*move_id, ply))
        })
        .collect();
    for chunk in plies.chunks(PLY_ROWS_PER_STATEMENT) {
        let mut builder = sqlx::QueryBuilder::new(
            "INSERT INTO position_analysis_plies
                 (move_id, ply, bingo_percentage, average_score) ",
        );
        builder.push_values(chunk.iter(), |mut b, (move_id, ply)| {
            b.push_bind(*move_id)
                .push_bind(ply.ply)
                .push_bind(ply.bingo_percentage)
                .push_bind(ply.average_score);
        });
        // No `ON CONFLICT`: every move is new, and a move's plies are refused
        // unless numbered in strictly ascending order (`check_plies`).
        builder.build().execute(&mut *conn).await?;
    }

    // What a simming player inferred of the opponent's leave, one row per
    // position that has it; the leaves are at most ten, kept as they came
    // (checked in `plausibility::check_inference`), likeliest first.
    let inferences: Vec<(i64, &InferenceSummary)> = positions
        .iter()
        .zip(&record_ids)
        .filter_map(|(position, &record_id)| Some((record_id, position.inference.as_ref()?)))
        .collect();
    for chunk in inferences.chunks(INFERENCE_ROWS_PER_STATEMENT) {
        let mut builder = sqlx::QueryBuilder::new(
            "INSERT INTO position_analysis_inference
                 (record_id, num_leaves, total_draws, average_equity, leaves) ",
        );
        builder.push_values(chunk.iter(), |mut b, (record_id, inference)| {
            b.push_bind(*record_id)
                .push_bind(inference.num_leaves)
                .push_bind(inference.total_draws)
                .push_bind(inference.average_equity)
                .push_bind(sqlx::types::Json(&inference.leaves));
        });
        builder.push(" ON CONFLICT (record_id) DO NOTHING");
        builder.build().execute(&mut *conn).await?;
    }
    Ok(())
}

/// Rows per multi-row insert, keeping each statement well under Postgres's
/// 65,535-parameter ceiling (13, 10, 4 and 5 binds per row respectively).
const RECORD_ROWS_PER_STATEMENT: usize = 2_000;
const MOVE_ROWS_PER_STATEMENT: usize = 4_000;
const PLY_ROWS_PER_STATEMENT: usize = 8_000;
const INFERENCE_ROWS_PER_STATEMENT: usize = 4_000;

pub(crate) async fn insert_game_results(
    conn: &mut PgConnection,
    template: &dispatch::JobTemplate,
    task_id: Uuid,
    claim_id: Uuid,
    record: &GameResultsRecord,
) -> AppResult<()> {
    let job_id = template.job_id;
    let all = &record.all_games;
    let divergent = record.divergent_games.as_ref();
    let pentanomial = record.pentanomial.as_ref();
    let bucket = |i: usize| pentanomial.map(|p| p[i] as i32);
    // `submitted_at` is the time of this insert, taken under the task's row
    // lock, rather than the column's `now()` default (when the transaction
    // began). It ordered the per-task "first accepted result" reads while a
    // task could have more than one; now it is the results feed's order
    // (`game_results_feed_idx`), close to the claim's completion time, which
    // a contributor's feed pages by (`routes::public`).
    sqlx::query(
        "INSERT INTO game_results
             (task_claim_id, task_id, job_id, games, wins, losses, ties,
              p1_score_mean, p1_score_sd, p2_score_mean, p2_score_sd,
              pent_0, pent_1, pent_2, pent_3, pent_4,
              divergent_games, divergent_wins, divergent_losses, divergent_ties,
              divergent_p1_score_mean, divergent_p2_score_mean, submitted_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,
                 $21,$22,clock_timestamp())",
    )
    .bind(claim_id)
    .bind(task_id)
    .bind(job_id)
    .bind(all.games)
    .bind(all.wins)
    .bind(all.losses)
    .bind(all.ties)
    .bind(all.p1_score_mean)
    .bind(all.p1_score_sd)
    .bind(all.p2_score_mean)
    .bind(all.p2_score_sd)
    .bind(bucket(0))
    .bind(bucket(1))
    .bind(bucket(2))
    .bind(bucket(3))
    .bind(bucket(4))
    .bind(divergent.map(|d| d.games))
    .bind(divergent.map(|d| d.wins))
    .bind(divergent.map(|d| d.losses))
    .bind(divergent.map(|d| d.ties))
    .bind(divergent.map(|d| d.p1_score_mean))
    .bind(divergent.map(|d| d.p2_score_mean))
    .execute(&mut *conn)
    .await?;

    // A job without capture submits no positions, and that is every games job
    // by default.
    if record.positions.is_empty() {
        return Ok(());
    }
    // How many ranked moves and plies to keep: each position's mover's
    // num_plays_recorded and num_plies_recorded, which are what MAGPIE
    // reported for that seat. From the job's template: they are settings of an
    // immutable player config.
    let caps = match &template.kind {
        dispatch::JobKind::Games { player1, player2, .. }
        | dispatch::JobKind::GamePairs { player1, player2, .. } => RecordedCaps {
            player1: (player1.num_plays_recorded, player1.num_plies_recorded),
            player2: (player2.num_plays_recorded, player2.num_plies_recorded),
        },
        _ => return Err(template.mismatch("games")),
    };

    insert_position_analyses(
        conn,
        job_id,
        task_id,
        claim_id,
        &record.positions,
        caps,
    )
    .await
}

/// One file a task needs, as the assignment states it.
///
/// `role` and `name` are what the client resolves through its own data path
/// search; `path` and `tarball_date` exist for the message it prints when the
/// file is missing or wrong. An opening book (role `book`) comes from a
/// MAGPIE-DATA release rather than a tarball, and has no `tarball_date`.
///
/// `bytes` and `sources` are for a client whose own copy is not this one: it
/// fetches the file from a source, expecting `bytes` of it, and keeps it only
/// if it hashes to `sha256`. A job pins bytes, and a tarball is only where a
/// worker usually has them from -- a tarball rebuilt under the same name
/// (MAGPIE-DATA `data-20260925`, 2026-11-02) left every job pinning the files
/// it replaced with nothing a new contributor could install. A MAGPIE from
/// before 0.2.0 ignores both and declines as it always did.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ExpectedFile {
    pub role: String,
    pub name: String,
    pub path: String,
    pub sha256: String,
    pub tarball_date: Option<String>,
    /// The file's size, which bounds what a client will read from a source.
    pub bytes: i64,
    /// Where the file can be fetched, best first; a source that starts with
    /// `/` is a path on this server. Empty when the server holds no copy (a
    /// win% model imported before they were stored, until its tarball is
    /// imported again): the client then has only its own data to go on.
    /// A list, so that another place -- MAGPIE-DATA at the commit the file was
    /// imported from -- can be added without changing the shape; a client
    /// skips a source it does not know how to use.
    pub sources: Vec<String>,
}

/// The path a worker fetches a pinned input file from: [`ExpectedFile::sources`]
/// names it and `routes::worker` serves it.
pub fn input_source(sha256: &str) -> String {
    format!("/api/worker/input?sha256={sha256}")
}

/// Every file the job's tasks will actually load, deduplicated.
///
/// This is a query, not an inference engine: the job pins its letter
/// distribution and board, and its players pin their own lexicon, leaves and
/// win% model and data tables, and an opening book if they open with one. Two players on the
/// same lexicon contribute one `kwg` entry, not two; a static player
/// contributes no `winpct` entry at all, because MAGPIE never opens one for
/// it.
pub async fn expected_data(
    conn: &mut PgConnection,
    job: &crate::models::job::Job,
) -> AppResult<Vec<ExpectedFile>> {
    // One query, not three, and run once per job per process: the answer is
    // fixed at job creation, so it is part of the job's template
    // (`dispatch::JobTemplate`) rather than read on every claim. The union
    // also removes the match on `job_type` that used to choose between them:
    // a job type simply has no row in the config tables it does not use, so
    // the branches contribute nothing rather than needing to be skipped.
    let rows = sqlx::query(
        "WITH players AS (
             SELECT unnest(ARRAY[player1_config_id, player2_config_id]) AS id
             FROM job_game_config WHERE job_id = $1
             UNION
             SELECT unnest(ARRAY[player1_config_id, player2_config_id])
             FROM job_game_pair_config WHERE job_id = $1
             UNION
             SELECT player_config_id FROM job_opening_rack_config WHERE job_id = $1
         ),
         ids AS (
             SELECT j.letterdist_id AS id FROM jobs j WHERE j.id = $1
             UNION SELECT j.layout_id FROM jobs j WHERE j.id = $1
             -- A leave job's player pins only its lexicon here: MAGPIE never
             -- opens its klv (every generation's leaves are a server-built
             -- artifact) or a winpct (the bot plays statically), so pinning
             -- them would turn away workers that lack files no task reads.
             UNION SELECT pc.kwg_id FROM job_leave_config c
                 JOIN player_configs pc ON pc.id = c.player_config_id WHERE c.job_id = $1
             UNION SELECT pc.kwg_id FROM player_configs pc JOIN players p ON p.id = pc.id
             UNION SELECT pc.klv_id FROM player_configs pc JOIN players p ON p.id = pc.id
             -- NULL for a static player, which never opens a win% model; it
             -- joins to nothing and so contributes no entry.
             UNION SELECT pc.winpct_id FROM player_configs pc JOIN players p ON p.id = pc.id
             -- The data tables, likewise.
             UNION SELECT unnest(ARRAY[pc.pat_id, pc.inftemp_id, pc.pegadjust_id])
                 FROM player_configs pc JOIN players p ON p.id = pc.id
         )
         SELECT d.role, d.name, d.path, d.sha256, d.tarball_date, d.bytes,
                (d.content IS NOT NULL OR d.object_key IS NOT NULL) AS served
         FROM input_data d JOIN ids ON ids.id = d.id
         ORDER BY d.role, d.name",
    )
    .bind(job.id)
    .fetch_all(&mut *conn)
    .await?;

    // A player's book is pinned on its config, not in `input_data`: the
    // server never holds the bytes (a book is 1.3 GB), so a worker without
    // them has only `download_data.sh --book` to go on, and `sources` is
    // empty. (A PlayChooser player's book is its worker's to have or not, and
    // is not here.) Only a games or game-pairs player has one (`routes::admin`
    // refuses it elsewhere). Two players with the same book state it once.
    let books = sqlx::query_scalar::<_, sqlx::types::Json<crate::opening_book::OpeningBookPin>>(
        "SELECT DISTINCT pc.opening_book
         FROM player_configs pc
         JOIN (SELECT unnest(ARRAY[player1_config_id, player2_config_id]) AS id
               FROM job_game_config WHERE job_id = $1
               UNION
               SELECT unnest(ARRAY[player1_config_id, player2_config_id])
               FROM job_game_pair_config WHERE job_id = $1) p ON p.id = pc.id
         WHERE pc.opening_book IS NOT NULL",
    )
    .bind(job.id)
    .fetch_all(&mut *conn)
    .await?;
    let mut books: Vec<_> = books.into_iter().map(|json| json.0).collect();
    books.sort_by(|a, b| (&a.name, &a.sha256).cmp(&(&b.name, &b.sha256)));
    let books = books.into_iter().map(|book| ExpectedFile {
        role: crate::opening_book::ROLE.into(),
        path: book.path(),
        name: book.name,
        sha256: book.sha256,
        tarball_date: None,
        bytes: book.bytes,
        sources: Vec::new(),
    });

    Ok(rows
        .into_iter()
        .map(|row| {
            let sha256: String = row.get("sha256");
            let sources = if row.get::<bool, _>("served") {
                vec![input_source(&sha256)]
            } else {
                Vec::new()
            };
            ExpectedFile {
                role: row.get("role"),
                name: row.get("name"),
                path: row.get("path"),
                tarball_date: Some(row.get("tarball_date")),
                bytes: row.get("bytes"),
                sources,
                sha256,
            }
        })
        .chain(books)
        .collect())
}

#[cfg(test)]
mod holds_tests {
    use super::*;

    #[test]
    fn only_one_claims_hold_is_taken_at_a_time() {
        let holds = DispatchHolds::default();
        let job = Uuid::new_v4();
        let grace = std::time::Duration::from_secs(1);
        let seeding = holds.hold(job, HoldKind::DispatchOnly, grace);
        let first = holds.try_hold_claims(job, grace).expect("a seeding does not hold claims");
        assert!(holds.try_hold_claims(job, grace).is_none());
        assert!(holds.try_hold_claims(Uuid::new_v4(), grace).is_some(), "per job");
        drop(first);
        assert!(holds.try_hold_claims(job, grace).is_some());
        drop(seeding);
        // Counted, so an action that waited on the job's row can tell a purge
        // came and went meanwhile.
        assert_eq!(holds.claims_holds_taken(job), 2);
    }
}
