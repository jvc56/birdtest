use crate::clientip::ClientIp;
use crate::error::{AppError, AppResult};
use crate::jobs::racks::LetterDistribution;
use crate::jobstats;
use crate::models::job::{job_name, Job, JobType};
use crate::state::AppState;
use crate::extract::{ApiPath as Path, ApiQuery as Query};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use futures::stream::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::IpAddr;
use std::time::Duration;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/jobs", get(list_jobs))
        .route("/jobs/:id", get(job_detail))
        .route("/jobs/:id/config", get(job_config))
        .route("/jobs/:id/results", get(job_results))
        .route("/jobs/:id/rack-samples", get(rack_samples))
        .route("/jobs/:id/board", get(job_board))
        .route("/jobs/:id/positions", get(job_positions))
        .route("/jobs/:id/positions/random", get(random_position))
        .route("/jobs/:id/games/random", get(random_game))
        .route("/jobs/:id/games/:task_id/:game_index", get(saved_game))
        .route("/jobs/:id/stream", get(job_stream))
        .route("/player-configs", get(list_player_configs))
        .route("/player-configs/:id", get(player_config))
        .route("/users", get(list_users))
        .route("/workers", get(list_workers))
        .route("/workers/movegens", get(site_contributions))
        .route("/workers/user/:id/movegens", get(user_contributions))
        .route("/workers/anon/:anon_id/movegens", get(anon_contributions))
}

#[derive(Deserialize)]
pub struct PageQuery {
    #[serde(default)]
    pub page: i64,
    pub per_page: Option<i64>,
}

/// The job list's query: a page, and optionally only jobs of one status --
/// the home page's "active jobs" filtered the newest page in the browser,
/// and lost every active job older than it.
#[derive(Deserialize)]
struct JobListQuery {
    #[serde(default)]
    page: i64,
    per_page: Option<i64>,
    status: Option<crate::models::job::JobStatus>,
}

#[derive(Serialize)]
struct JobListItem {
    id: Uuid,
    /// What the admin called it, and its name: the title and, for a games
    /// or pairs job, its players ([`job_name`]).
    title: String,
    name: String,
    job_type: JobType,
    status: String,
    allocation: i32,
    created_at: chrono::DateTime<chrono::Utc>,
    tasks_total: i64,
    tasks_completed: i64,
    /// For on-demand games and pairs jobs the meaningful denominator is `max_games` /
    /// `max_pairs`, not a task count that grows as work is handed out; for an
    /// opening-rack job it is racks settled of `total_racks`, and for leave
    /// generation generations closed of the count.
    units_completed: Option<i64>,
    max_units: Option<i64>,
    /// Workers are declining this job and none is completing it.
    ///
    /// A job pinned to data nobody has does not announce itself: the workers
    /// go on contributing elsewhere and this one simply gets nothing done. The
    /// symptom is an absence, so it has to be stated rather than noticed.
    /// There is deliberately no alert -- that needs a notification channel
    /// birdtest does not have -- so this is shown where an admin already looks.
    stalled: bool,
}

async fn list_jobs(
    State(state): State<AppState>,
    Query(query): Query<JobListQuery>,
) -> AppResult<Json<super::Page<JobListItem>>> {
    let (limit, offset) = super::paginate(query.page, query.per_page);

    let rows = sqlx::query(
        "SELECT j.id, j.title, p1.name AS player1_name, p2.name AS player2_name, j.job_type, j.status::text AS status, j.allocation,
                j.created_at,
                -- Running totals, like games_completed below. Counted, these
                -- were two scans of a job's whole task history for every job on
                -- the page -- see PLAN.md on what these reads cost.
                j.tasks_total, j.tasks_completed,
                -- The running total the submit path maintains, one result per
                -- task, rather than the aggregate over every result row this
                -- used to compute: it grew with the job's whole history, for
                -- every job on the page, on every page view -- see PLAN.md on
                -- what these reads cost. The dashboard's own counts still come
                -- from the rows.
                j.games_completed AS game_rows,
                gc.max_games, pc.max_pairs,
                -- Tasks are made on demand, so for opening racks and leave
                -- generation a task count is no denominator: it is only what
                -- has been handed out so far. Their own units instead: racks
                -- settled of the rack space, generations closed of the count.
                -- Settled, as the job's page says, not analysed: a job seeking
                -- a consensus has every rack analysed long before it is done,
                -- and read finished here while it re-analysed them.
                j.racks_settled, rc.total_racks,
                cardinality(lc.target_rack_counts) AS generation_count,
                (SELECT COUNT(*) FROM leave_generation_artifacts a
                  WHERE a.job_id = j.id AND a.generation >= 1) AS generations_closed,
                -- Stalled: at least one decline and no submission in the last
                -- 24 hours, with nothing currently claimed. Long enough not to
                -- flap overnight, short enough that an admin sees it the next
                -- morning. Everything it reads is already recorded.
                (j.status = 'active'
                 AND EXISTS (SELECT 1 FROM worker_data_gaps g
                              WHERE g.job_id = j.id
                                AND g.reported_at > now() - interval '24 hours')
                 AND (j.last_completed_at IS NULL
                      OR j.last_completed_at < now() - interval '24 hours')
                 AND NOT EXISTS (SELECT 1 FROM task_claims c
                                 WHERE c.job_id = j.id AND c.state = 'claimed')
                ) AS stalled
         FROM jobs j
         LEFT JOIN job_game_config gc ON gc.job_id = j.id
         LEFT JOIN job_game_pair_config pc ON pc.job_id = j.id
         LEFT JOIN job_opening_rack_config rc ON rc.job_id = j.id
         LEFT JOIN job_leave_config lc ON lc.job_id = j.id
         LEFT JOIN player_configs p1 ON p1.id = COALESCE(gc.player1_config_id, pc.player1_config_id)
         LEFT JOIN player_configs p2 ON p2.id = COALESCE(gc.player2_config_id, pc.player2_config_id)
         WHERE $3::job_status IS NULL OR j.status = $3
         -- Active jobs first, then inactive, then completed; newest first in each.
         ORDER BY CASE j.status WHEN 'active' THEN 0 WHEN 'inactive' THEN 1 ELSE 2 END,
                  j.created_at DESC, j.id DESC
         LIMIT $1 OFFSET $2",
    )
    .bind(limit)
    .bind(offset)
    .bind(query.status)
    .fetch_all(&state.read_pool)
    .await?;

    let total = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM jobs WHERE $1::job_status IS NULL OR status = $1",
    )
    .bind(query.status)
    .fetch_one(&state.read_pool)
    .await?;

    let items = rows
        .into_iter()
        .map(|row| {
            let job_type: JobType = row.get("job_type");
            // Games played; two per pair.
            let game_rows: i64 = row.get("game_rows");
            let max_games: Option<i32> = row.get("max_games");
            let max_pairs: Option<i32> = row.get("max_pairs");
            let (units_completed, max_units) = match job_type {
                JobType::Games => (Some(game_rows), max_games.map(i64::from)),
                JobType::GamePairs => (Some(game_rows / 2), max_pairs.map(i64::from)),
                JobType::OpeningRack => {
                    (Some(row.get::<i64, _>("racks_settled")), row.get::<Option<i64>, _>("total_racks"))
                }
                JobType::LeaveGeneration => (
                    Some(row.get::<i64, _>("generations_closed")),
                    row.get::<Option<i32>, _>("generation_count").map(i64::from),
                ),
            };
            let title: String = row.get("title");
            let player1: Option<String> = row.get("player1_name");
            let player2: Option<String> = row.get("player2_name");
            JobListItem {
                id: row.get("id"),
                name: job_name(&title, player1.as_deref().zip(player2.as_deref())),
                title,
                job_type,
                status: row.get("status"),
                allocation: row.get("allocation"),
                created_at: row.get("created_at"),
                tasks_total: row.get("tasks_total"),
                tasks_completed: row.get("tasks_completed"),
                units_completed,
                max_units,
                stalled: row.get("stalled"),
            }
        })
        .collect();

    Ok(Json(super::Page { items, total, page: query.page.max(0), per_page: limit }))
}

async fn load_job(state: &AppState, id: Uuid) -> AppResult<Job> {
    sqlx::query_as::<_, Job>("SELECT * FROM jobs WHERE id = $1")
        .bind(id)
        .fetch_optional(&state.read_pool)
        .await?
        .ok_or_else(|| AppError::not_found("no such job"))
}

/// A `JobStats`, as JSON; see `Config::stats_cache` for how fresh.
async fn job_detail(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> AppResult<axum::response::Response> {
    use axum::response::IntoResponse;
    let job = load_job(&state, id).await?;
    let payload =
        jobstats::payload(&state.read_pool, &job, state.cfg.stats_cache, state.cfg.contributors_cache).await?;
    Ok((
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        payload.to_string(),
    )
        .into_response())
}

/// Everything a job runs with, for anyone to read: the job's own settings,
/// its type's, and every setting of each player config, with files by name.
/// The job page showed a lexicon and a variant, and nothing said how deep
/// each player searched.
#[derive(Serialize)]
struct JobConfigView {
    job: JobSettings,
    /// Games and game-pairs jobs: the test and its stopping rules.
    #[serde(skip_serializing_if = "Option::is_none")]
    games: Option<GamesSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    opening_racks: Option<crate::models::job::OpeningRackConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    leave_generation: Option<LeaveSettings>,
    /// Each player config, in role order ("player 1", "player 2"; "player"
    /// for an opening-rack job).
    players: Vec<PlayerSettings>,
}

#[derive(Serialize)]
struct JobSettings {
    id: Uuid,
    /// As [`JobListItem`]'s.
    title: String,
    name: String,
    job_type: JobType,
    variant: String,
    letter_distribution: String,
    layout: String,
    bingo_bonus: i32,
    sim_cutoff: f64,
    min_magpie_version: String,
    /// The longest one of the job's tasks may run, in seconds.
    max_task_seconds: i32,
}

#[derive(Serialize)]
struct GamesSettings {
    /// "game" or "pair": the unit every count here is in.
    unit: &'static str,
    per_batch: i32,
    /// Off, the job plays `max_units` and stops, and the test's settings
    /// below are stored defaults it never reads.
    test_enabled: bool,
    min_units: i32,
    max_units: i32,
    confidence_pct: f64,
    capture_positions: bool,
    /// Game pairs: of the captured positions, only each pair's first
    /// divergence is kept. Always `false` for a games job.
    capture_first_divergence: bool,
    /// `igp` or `pgp`: how MAGPIE spends its threads on a task.
    threading_mode: String,
    /// Until the bag holds this many tiles or fewer, both players play the
    /// top static-equity play; 0 is never.
    autoplay_static_bag: i32,
}

/// The lexicon and wordmap setting are the player's, and shown with it.
#[derive(Serialize)]
struct LeaveSettings {
    num_iterations: i32,
    /// One occurrence target per generation, in order.
    target_rack_counts: Vec<i32>,
    racks_per_task: i32,
}

/// A player config's settings, without who made it or when.
#[derive(Serialize)]
struct PlayerSettings {
    /// Its part in a job ("player 1"); absent where the config stands alone.
    #[serde(skip_serializing_if = "no_role")]
    role: &'static str,
    id: Uuid,
    name: String,
    lexicon: String,
    leaves: String,
    win_pct: Option<String>,
    recorder_type: String,
    sort_strategy: String,
    num_plies: i32,
    num_plies_recorded: i32,
    num_plays: i32,
    num_plays_recorded: i32,
    max_iterations: Option<i32>,
    stopping_pct: Option<f64>,
    use_inference: Option<bool>,
    time_limit_secs: Option<i32>,
    movegens_per_move: Option<i64>,
    use_wordmap: bool,
    use_rit: bool,
    use_wit: bool,
    min_play_iterations: Option<i32>,
    threshold: Option<String>,
    sampling_rule: Option<String>,
    inference_margin: Option<f64>,
    utility_w_winpct: Option<f64>,
    utility_w_spread: Option<f64>,
    utility_spread_scale: Option<f64>,
    movegen_margin: f64,
    endgame_plies: i32,
    peg_max_bag: i32,
    peg_stage_top_k: Option<Vec<i32>>,
    peg_scenario_stride: Option<i32>,
    peg_opp_model: Option<String>,
    peg_nested: Option<bool>,
    peg_nested_cand_caps: Option<Vec<i32>>,
    peg_nested_max_depth: Option<i32>,
    peg_nested_strides: Option<Vec<i32>>,
    /// The rollout finish, LAMC and RLAMC: null for a player that is not a simmer.
    sim_finish: Option<bool>,
    lamc: Option<crate::rollout_search::Lamc>,
    rlamc: Option<crate::rollout_search::Rlamc>,
    /// The opening book the player opens each game with, or null.
    opening_book: Option<crate::opening_book::OpeningBookPin>,
    /// Set for a player whose every move PlayChooser picks.
    play_chooser: Option<crate::play_chooser::PlayChooser>,
    /// Null for a player that does not simulate, or made without it: off.
    inference_steer: Option<crate::play_chooser::InferenceSteer>,
    /// The data tables the player reads, by name, or null.
    pat: Option<String>,
    inference_temperatures: Option<String>,
    peg_adjust: Option<String>,
}

fn no_role(role: &&'static str) -> bool {
    role.is_empty()
}

impl PlayerSettings {
    fn new(role: &'static str, named: crate::models::job::NamedPlayerConfig) -> Self {
        let c = named.config;
        Self {
            role,
            id: c.id,
            name: c.name,
            lexicon: named.kwg_name,
            leaves: named.klv_name,
            win_pct: named.winpct_name,
            recorder_type: c.recorder_type,
            sort_strategy: c.sort_strategy,
            num_plies: c.num_plies,
            num_plies_recorded: c.num_plies_recorded,
            num_plays: c.num_plays,
            num_plays_recorded: c.num_plays_recorded,
            max_iterations: c.max_iterations,
            stopping_pct: c.stopping_pct,
            use_inference: c.use_inference,
            time_limit_secs: c.time_limit_secs,
            movegens_per_move: c.movegens_per_move,
            use_wordmap: c.use_wordmap,
            use_rit: c.use_rit,
            use_wit: c.use_wit,
            min_play_iterations: c.min_play_iterations,
            threshold: c.threshold,
            sampling_rule: c.sampling_rule,
            inference_margin: c.inference_margin,
            utility_w_winpct: c.utility_w_winpct,
            utility_w_spread: c.utility_w_spread,
            utility_spread_scale: c.utility_spread_scale,
            movegen_margin: c.movegen_margin,
            endgame_plies: c.endgame_plies,
            peg_max_bag: c.peg_max_bag,
            peg_stage_top_k: c.peg_stage_top_k,
            peg_scenario_stride: c.peg_scenario_stride,
            peg_opp_model: c.peg_opp_model,
            peg_nested: c.peg_nested,
            peg_nested_cand_caps: c.peg_nested_cand_caps,
            peg_nested_max_depth: c.peg_nested_max_depth,
            peg_nested_strides: c.peg_nested_strides,
            sim_finish: c.sim_finish,
            lamc: c.lamc.map(|json| json.0),
            rlamc: c.rlamc.map(|json| json.0),
            opening_book: c.opening_book.map(|json| json.0),
            play_chooser: c.play_chooser.map(|json| json.0),
            inference_steer: c.inference_steer.map(|json| json.0),
            pat: named.pat_name,
            inference_temperatures: named.inftemp_name,
            peg_adjust: named.pegadjust_name,
        }
    }
}

/// A player config as anyone may read it: every setting it plays with, and
/// its lineage, but not which admin made it.
#[derive(Serialize)]
struct PublicPlayerConfig {
    #[serde(flatten)]
    settings: PlayerSettings,
    cloned_from_id: Option<Uuid>,
    created_at: chrono::DateTime<chrono::Utc>,
}

impl From<crate::models::job::NamedPlayerConfig> for PublicPlayerConfig {
    fn from(named: crate::models::job::NamedPlayerConfig) -> Self {
        let (cloned_from_id, created_at) = (named.config.cloned_from_id, named.config.created_at);
        Self { settings: PlayerSettings::new("", named), cloned_from_id, created_at }
    }
}

/// Every player config, newest first. Public: the job pages already show the
/// players' settings, and a config is what a rating is about.
async fn list_player_configs(
    State(state): State<AppState>,
) -> AppResult<Json<Vec<PublicPlayerConfig>>> {
    use crate::models::job::NamedPlayerConfig;
    let configs = sqlx::query_as::<_, NamedPlayerConfig>(&format!(
        "{} ORDER BY pc.created_at DESC, pc.id",
        NamedPlayerConfig::SELECT
    ))
    .fetch_all(&state.read_pool)
    .await?;
    Ok(Json(configs.into_iter().map(Into::into).collect()))
}

async fn player_config(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> AppResult<Json<PublicPlayerConfig>> {
    use crate::models::job::NamedPlayerConfig;
    let config = sqlx::query_as::<_, NamedPlayerConfig>(&format!(
        "{} WHERE pc.id = $1",
        NamedPlayerConfig::SELECT
    ))
    .bind(id)
    .fetch_optional(&state.read_pool)
    .await?
    .ok_or_else(|| AppError::not_found("no such player"))?;
    Ok(Json(config.into()))
}

async fn job_config(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> AppResult<Json<JobConfigView>> {
    use crate::models::job::{GameConfig, GamePairConfig, LeaveConfig, NamedPlayerConfig, OpeningRackConfig};
    let job = load_job(&state, id).await?;
    let pool = &state.read_pool;
    let file = |id: Uuid| async move {
        sqlx::query_scalar::<_, String>("SELECT name FROM input_data WHERE id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
    };
    let player = |id: Uuid| async move {
        sqlx::query_as::<_, NamedPlayerConfig>(&format!("{} WHERE pc.id = $1", NamedPlayerConfig::SELECT))
            .bind(id)
            .fetch_one(pool)
            .await
    };

    let (mut games, mut opening_racks, mut leave_generation, mut players) = (None, None, None, Vec::new());
    match job.job_type {
        JobType::Games => {
            let c: GameConfig = sqlx::query_as("SELECT * FROM job_game_config WHERE job_id = $1")
                .bind(id)
                .fetch_one(pool)
                .await?;
            players.push(PlayerSettings::new("player 1", player(c.player1_config_id).await?));
            players.push(PlayerSettings::new("player 2", player(c.player2_config_id).await?));
            games = Some(GamesSettings {
                unit: "game",
                per_batch: c.games_per_batch,
                test_enabled: c.test_enabled,
                min_units: c.min_games,
                max_units: c.max_games,
                confidence_pct: c.confidence_pct,
                capture_positions: c.capture_positions,
                capture_first_divergence: false,
                threading_mode: c.threading_mode,
                autoplay_static_bag: c.autoplay_static_bag,
            });
        }
        JobType::GamePairs => {
            let c: GamePairConfig = sqlx::query_as("SELECT * FROM job_game_pair_config WHERE job_id = $1")
                .bind(id)
                .fetch_one(pool)
                .await?;
            players.push(PlayerSettings::new("player 1", player(c.player1_config_id).await?));
            players.push(PlayerSettings::new("player 2", player(c.player2_config_id).await?));
            games = Some(GamesSettings {
                unit: "pair",
                per_batch: c.pairs_per_batch,
                test_enabled: c.test_enabled,
                min_units: c.min_pairs,
                max_units: c.max_pairs,
                confidence_pct: c.confidence_pct,
                capture_positions: c.capture_positions,
                capture_first_divergence: c.capture_first_divergence,
                threading_mode: c.threading_mode,
                autoplay_static_bag: c.autoplay_static_bag,
            });
        }
        JobType::OpeningRack => {
            let c: OpeningRackConfig = sqlx::query_as("SELECT * FROM job_opening_rack_config WHERE job_id = $1")
                .bind(id)
                .fetch_one(pool)
                .await?;
            players.push(PlayerSettings::new("player", player(c.player_config_id).await?));
            opening_racks = Some(c);
        }
        JobType::LeaveGeneration => {
            let c: LeaveConfig = sqlx::query_as("SELECT * FROM job_leave_config WHERE job_id = $1")
                .bind(id)
                .fetch_one(pool)
                .await?;
            players.push(PlayerSettings::new("player", player(c.player_config_id).await?));
            leave_generation = Some(LeaveSettings {
                num_iterations: c.num_iterations,
                target_rack_counts: c.target_rack_counts,
                racks_per_task: c.racks_per_task,
            });
        }
    }

    // A games or pairs job's two players, by which it is named.
    let pair = matches!(job.job_type, JobType::Games | JobType::GamePairs)
        .then(|| (players[0].name.as_str(), players[1].name.as_str()));
    let name = job_name(&job.title, pair);
    Ok(Json(JobConfigView {
        job: JobSettings {
            id: job.id,
            title: job.title.clone(),
            name,
            job_type: job.job_type,
            variant: job.variant.clone(),
            letter_distribution: file(job.letterdist_id).await?,
            layout: file(job.layout_id).await?,
            bingo_bonus: job.bingo_bonus,
            sim_cutoff: job.sim_cutoff,
            min_magpie_version: job.min_magpie_version().to_string(),
            max_task_seconds: job.max_task_seconds,
        },
        games,
        opening_racks,
        leave_generation,
        players,
    }))
}

#[derive(Deserialize)]
struct ResultsQuery {
    per_page: Option<i64>,
    /// Where the previous page left off. Absent for the first page. This route
    /// pages by cursor rather than by offset — see [`super::CursorPage`].
    cursor: Option<String>,
    /// Filter to one contributor: a username, or an anonymous worker's public
    /// pseudonym (`anon_id`) -- never its UUID, which is its credential.
    worker: Option<String>,
    /// Opening-rack jobs only: look up one rack's full ranked move list.
    rack: Option<String>,
}

async fn job_results(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<ResultsQuery>,
) -> AppResult<Json<super::CursorPage<serde_json::Value>>> {
    let job = load_job(&state, id).await?;
    let (limit, _) = super::paginate(0, query.per_page);
    let cursor = query.cursor.as_deref().and_then(super::decode_cursor);

    if let (JobType::OpeningRack, Some(rack)) = (job.job_type, query.rack.as_ref()) {
        return Ok(Json(rack_lookup(&state, id, rack).await?));
    }
    // An archived job's analyses are in its archive, which is read a rack at
    // a time; the feed of them, newest first, is gone with the rows. No page
    // reads it: the download is the whole corpus.
    if job.job_type == JobType::OpeningRack && crate::archive::served(&state.read_pool, id).await?.is_some() {
        return Err(AppError::new(
            StatusCode::GONE,
            "archived",
            "this job is archived: its results are searched by rack (?rack=), and downloaded whole \
             from its admin page",
        ));
    }

    // `?worker=` names a contributor; the rows are filtered on who that *is*.
    // A name that belongs to nobody is an empty page, decided here in two
    // indexed probes rather than by reading the job to find out.
    let worker = match query.worker.as_deref() {
        Some(name) => match resolve_worker(&state, name).await? {
            Some(worker) => Some(worker),
            None => {
                return Ok(Json(super::CursorPage {
                    items: Vec::new(),
                    total: -1,
                    per_page: limit,
                    next_cursor: None,
                }))
            }
        },
        None => None,
    };
    let (worker_user, worker_anon) = match &worker {
        Some(w) => (w.user_id, w.anon_uuid),
        None => (None, None),
    };
    let worker_predicate = worker_predicate(worker.as_ref());

    // A named contributor's page is read through their own claims in this
    // job, newest completion first: one backward range of
    // `task_claims_user_idx` / `_anon_idx`, which are keyed by identity, job
    // and completion time, joined to each claim's records until the page is
    // full. It costs a page whoever the contributor is. Read the other way --
    // the job's records newest first, keeping that contributor's -- the cost
    // was the distance from the head of the feed to their fiftieth record: a
    // contributor who never worked the job walked all of it (5.8 s cold over
    // two million records) to return nothing, and one whose work was all early
    // in a long job walked everything since, on a public route. A claim's
    // records share its completion time (an opening-rack batch's
    // `submitted_at` is the same transaction's `now()`; a games result's is
    // taken moments later, in the same transaction), so this is the feed's
    // own order; the cursor is the claim's time, so paging is exact either
    // way. One range per identity the name is (`filtered_claims`).
    let claims = worker.as_ref().map(filtered_claims);

    // Every branch below reads its rows through the job id the record tables
    // now carry, rather than by joining `tasks` to find out which rows belong
    // to the job — which put the filter on the far side of a join from the
    // sort, so the whole job had to be gathered before the first page existed.
    //
    // The cursor is the other half: it is the last row of the previous page, so
    // the scan starts there instead of counting past it.
    let mut next_cursor = None;
    let items: Vec<serde_json::Value> = match job.job_type {
        JobType::OpeningRack => {
            // `id` is the tiebreaker rather than `rack`: `submitted_at` defaults
            // to now(), which is transaction time, so every record of one batch
            // shares it exactly and it is not a key on its own.
            let (after_time, after_id) = opening_rack_cursor(cursor.as_deref());
            // The page is chosen first -- from the records alone, or from the
            // contributor's claims and their records -- and only its rows are
            // joined to their claim, best move and account. Joined first, a
            // contributor with many records here had every one of them joined
            // to its moves before the sort picked fifty. The LIMIT keeps the
            // subquery from being flattened into the joins.
            let page = match &claims {
                None => "SELECT r.id, r.task_id, r.rack, r.num_moves, r.submitted_at,
                                r.task_claim_id, r.submitted_at AS at
                         FROM position_analysis_records r
                         WHERE r.job_id = $1
                           AND ($4::timestamptz IS NULL
                                OR (r.submitted_at, r.id) < ($4, $5))
                         ORDER BY r.submitted_at DESC, r.id DESC
                         LIMIT $6"
                    .to_string(),
                Some(ranges) => {
                    merged_pages(ranges.iter().map(|c| opening_rack_page(c)), "at DESC, id DESC")
                }
            };
            let sql = format!(
                "WITH page AS ({page})
                 SELECT p.id, p.task_id, p.rack, m.move AS best_move, m.score AS best_score,
                        m.equity AS best_equity, p.num_moves, p.submitted_at, p.at,
                        u.username, left(encode(sha256(convert_to(c.claimed_by_anon_uuid::text, 'UTF8')), 'hex'), 16) AS anon_id
                 FROM page p
                 JOIN task_claims c ON c.id = p.task_claim_id
                 LEFT JOIN position_analysis_moves m
                     ON m.record_id = p.id AND m.rank = 1
                 LEFT JOIN users u ON u.id = c.claimed_by_user_id
                 WHERE TRUE {worker_predicate}
                 ORDER BY p.at DESC, p.id DESC",
            );
            let rows = sqlx::query(&sql)
            // Planned for the values it is run with, not cached: see
            // `worker_predicate`.
            .persistent(worker.is_none())
            .bind(id)
            .bind(worker_user)
            .bind(worker_anon)
            .bind(after_time)
            .bind(after_id)
            .bind(limit)
            .fetch_all(&state.read_pool)
            .await?;

            if rows.len() as i64 == limit {
                if let Some(last) = rows.last() {
                    next_cursor = Some(super::encode_cursor(&[
                        last.get::<chrono::DateTime<chrono::Utc>, _>("at")
                            .timestamp_micros()
                            .to_string(),
                        last.get::<i64, _>("id").to_string(),
                    ]));
                }
            }

            rows.into_iter()
                .map(|r| {
                    serde_json::json!({
                        "task_id": r.get::<Uuid, _>("task_id"),
                        "rack": r.get::<String, _>("rack"),
                        "best_move": r.get::<Option<String>, _>("best_move"),
                        "best_score": r.get::<Option<i32>, _>("best_score"),
                        "best_equity": r.get::<Option<f64>, _>("best_equity"),
                        "num_moves": r.get::<i32, _>("num_moves"),
                        "submitted_at": r.get::<chrono::DateTime<chrono::Utc>, _>("submitted_at"),
                        "username": r.get::<Option<String>, _>("username"),
                        "anon_id": r.get::<Option<String>, _>("anon_id"),
                    })
                })
                .collect()
        }
        JobType::Games | JobType::GamePairs => {
            // `game_results` has no serial, so its primary key is the
            // tiebreaker. `tasks` is still joined -- the listing shows the
            // task's seed -- but as a primary-key lookup per returned row
            // rather than as the thing that decides which rows belong to the
            // job.
            let (after_time, after_claim) = game_result_cursor(cursor.as_deref());
            let page = match &claims {
                None => "SELECT r.task_claim_id, r.submitted_at AS at
                         FROM game_results r
                         WHERE r.job_id = $1
                           AND ($4::timestamptz IS NULL
                                OR (r.submitted_at, r.task_claim_id) < ($4, $5))
                         ORDER BY r.submitted_at DESC, r.task_claim_id DESC
                         LIMIT $6"
                    .to_string(),
                Some(ranges) => merged_pages(
                    ranges.iter().map(|c| game_page(c)),
                    "at DESC, task_claim_id DESC",
                ),
            };
            let sql = format!(
                "WITH page AS ({page})
                 SELECT r.task_claim_id, r.task_id, r.games, r.wins, r.losses, r.ties,
                        r.p1_score_mean, r.p1_score_sd, r.p2_score_mean, r.p2_score_sd,
                        r.divergent_games, r.divergent_wins, r.divergent_losses,
                        r.divergent_ties, r.submitted_at, p.at,
                        t.seed, u.username, left(encode(sha256(convert_to(c.claimed_by_anon_uuid::text, 'UTF8')), 'hex'), 16) AS anon_id
                 FROM page p
                 JOIN game_results r ON r.task_claim_id = p.task_claim_id
                 JOIN tasks t ON t.id = r.task_id
                 JOIN task_claims c ON c.id = r.task_claim_id
                 LEFT JOIN users u ON u.id = c.claimed_by_user_id
                 WHERE TRUE {worker_predicate}
                 ORDER BY p.at DESC, p.task_claim_id DESC",
            );
            let rows = sqlx::query(&sql)
            .persistent(worker.is_none())
            .bind(id)
            .bind(worker_user)
            .bind(worker_anon)
            .bind(after_time)
            .bind(after_claim)
            .bind(limit)
            .fetch_all(&state.read_pool)
            .await?;

            if rows.len() as i64 == limit {
                if let Some(last) = rows.last() {
                    next_cursor = Some(super::encode_cursor(&[
                        last.get::<chrono::DateTime<chrono::Utc>, _>("at")
                            .timestamp_micros()
                            .to_string(),
                        last.get::<Uuid, _>("task_claim_id").to_string(),
                    ]));
                }
            }

            rows.into_iter()
                .map(|r| {
                    serde_json::json!({
                        "task_id": r.get::<Uuid, _>("task_id"),
                        "seed": r.get::<Option<i64>, _>("seed"),
                        "games": r.get::<i32, _>("games"),
                        "wins": r.get::<i32, _>("wins"),
                        "losses": r.get::<i32, _>("losses"),
                        "ties": r.get::<i32, _>("ties"),
                        "p1_score_mean": r.get::<f64, _>("p1_score_mean"),
                        "p1_score_sd": r.get::<f64, _>("p1_score_sd"),
                        "p2_score_mean": r.get::<f64, _>("p2_score_mean"),
                        "p2_score_sd": r.get::<f64, _>("p2_score_sd"),
                        "divergent_games": r.get::<Option<i32>, _>("divergent_games"),
                        "divergent_wins": r.get::<Option<i32>, _>("divergent_wins"),
                        "divergent_losses": r.get::<Option<i32>, _>("divergent_losses"),
                        "divergent_ties": r.get::<Option<i32>, _>("divergent_ties"),
                        "submitted_at": r.get::<chrono::DateTime<chrono::Utc>, _>("submitted_at"),
                        "username": r.get::<Option<String>, _>("username"),
                        "anon_id": r.get::<Option<String>, _>("anon_id"),
                    })
                })
                .collect()
        }
        JobType::LeaveGeneration => {
            // Newest generation first, and within a generation by rack: the
            // primary key's order, `(job_id, generation, rack)`, so each read is
            // a seek into it and a page costs a page. The feed once ran
            // furthest-from-target first (`occurrence_count`, then `rack`). No
            // index held that order -- one statement for it sorted every
            // progress row the job has, 4.0 s a page at one full-size
            // generation, on a public route -- and an index that did hold it
            // cost 160 MB a generation (see `leave_rack_progress_pick_idx`).
            // By rack, a contributor can also find one. It is read a generation
            // at a time because the two directions differ.
            let (after_generation, after_rack) = leave_cursor(cursor.as_deref());
            let mut generation = match after_generation {
                Some(generation) => Some(generation),
                // One probe of the primary key's far end.
                None => sqlx::query_scalar::<_, Option<i32>>(
                    "SELECT MAX(generation) FROM leave_rack_progress WHERE job_id = $1",
                )
                .bind(id)
                .fetch_one(&state.read_pool)
                .await?,
            };
            // Where in the first generation read to resume; later ones are
            // read from their start. `''` sorts before every rack, which keeps
            // the comparison a bare index condition.
            let mut after = after_rack.unwrap_or_default();

            let mut rows = Vec::new();
            while let Some(current) = generation.filter(|g| *g >= 1) {
                let remaining = limit - rows.len() as i64;
                if remaining <= 0 {
                    break;
                }
                let page = sqlx::query(
                    "SELECT rack, generation, occurrence_count,
                            equity_sum / NULLIF(occurrence_count, 0) AS mean_equity,
                            updated_at
                     FROM leave_rack_progress
                     WHERE job_id = $1 AND generation = $2 AND rack > $3
                     ORDER BY rack ASC
                     LIMIT $4",
                )
                .bind(id)
                .bind(current)
                .bind(std::mem::take(&mut after))
                .bind(remaining)
                .fetch_all(&state.read_pool)
                .await?;
                let short = (page.len() as i64) < remaining;
                rows.extend(page);
                if !short {
                    break;
                }
                // The next generation down that has rows, by one probe of the
                // primary key -- not `current - 1`: the cursor is the client's,
                // and a made-up generation of two billion stepped down one
                // empty read at a time, holding a display-pool connection for
                // as long as the client cared to wait.
                generation = sqlx::query_scalar::<_, Option<i32>>(
                    "SELECT MAX(generation) FROM leave_rack_progress
                     WHERE job_id = $1 AND generation < $2",
                )
                .bind(id)
                .bind(current)
                .fetch_one(&state.read_pool)
                .await?;
            }

            if rows.len() as i64 == limit {
                if let Some(last) = rows.last() {
                    next_cursor = Some(super::encode_cursor(&[
                        last.get::<i32, _>("generation").to_string(),
                        last.get::<String, _>("rack"),
                    ]));
                }
            }

            rows.into_iter()
                .map(|r| {
                    serde_json::json!({
                        "rack": r.get::<String, _>("rack"),
                        "generation": r.get::<i32, _>("generation"),
                        "occurrence_count": r.get::<i64, _>("occurrence_count"),
                        "mean_equity": r.get::<Option<f64>, _>("mean_equity"),
                        "updated_at": r.get::<chrono::DateTime<chrono::Utc>, _>("updated_at"),
                    })
                })
                .collect()
        }
    };

    Ok(Json(super::CursorPage { items, total: -1, per_page: limit, next_cursor }))
}

/// Who `?worker=` names: an account, an anonymous worker, or -- a username may
/// happen to be sixteen hex characters -- one of each.
struct WorkerFilter {
    user_id: Option<Uuid>,
    anon_uuid: Option<Uuid>,
}

/// Resolves `?worker=` to the identities it names, or `None` when it names
/// nobody.
///
/// The filter used to be applied to every row of the job instead: `u.username
/// = $2 OR left(encode(sha256(...claimed_by_anon_uuid...)), 16) = $2`, a hash
/// per record on the far side of two joins, which no index can serve. A page
/// for a contributor with few results -- or for a name nobody has -- therefore
/// read the *whole job* looking for fifty rows that were not there: 2.4 seconds
/// at a million records, measured, on a public, unauthenticated, unmetered
/// route, each request holding a pool connection for all of it. Resolved first,
/// the filter is an equality on an indexed column of `task_claims`, and a name
/// that matches nothing never reads the job at all.
///
/// A pseudonym is matched among contributors only (`tasks_completed > 0`, the
/// partial index `/api/workers` reads): an identity with results in any job has
/// completed something, and that set is bounded by work actually done rather
/// than by how many UUIDs were ever minted. The hash cannot be indexed as it
/// is defined -- `convert_to` is not immutable.
async fn resolve_worker(state: &AppState, name: &str) -> AppResult<Option<WorkerFilter>> {
    // Deleted accounts included: the contribution table still lists their
    // results, under the tombstone name, and that name filters like any other.
    // Through the case-insensitive unique index, the only one on the name:
    // names are unique whatever their case, so this is still one account.
    let user_id = sqlx::query_scalar::<_, Uuid>("SELECT id FROM users WHERE lower(username) = lower($1)")
    .bind(name)
    .fetch_optional(&state.read_pool)
    .await?;

    let anon_uuid = resolve_pseudonym(state, name).await?;

    Ok((user_id.is_some() || anon_uuid.is_some()).then_some(WorkerFilter { user_id, anon_uuid }))
}

/// The contributing anonymous worker whose pseudonym `name` is, if any: see
/// [`resolve_worker`] for why among contributors only. Anything that is not
/// sixteen lowercase hex characters names nobody, without a query.
async fn resolve_pseudonym(state: &AppState, name: &str) -> AppResult<Option<Uuid>> {
    let looks_like_a_pseudonym =
        name.len() == 16 && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !looks_like_a_pseudonym {
        return Ok(None);
    }
    Ok(sqlx::query_scalar::<_, Uuid>(
        "SELECT uuid FROM anonymous_workers
         WHERE tasks_completed > 0
           AND left(encode(sha256(convert_to(uuid::text, 'UTF8')), 'hex'), 16) = $1
         LIMIT 1",
    )
    .bind(name)
    .fetch_optional(&state.read_pool)
    .await?)
}

/// A named contributor's completed claims in the job (`$1`), from the cursor's
/// time (`$4`) back, as `(id, completed_at)`: one range per identity the name
/// is -- an account, an anonymous pseudonym, or (rarely) both. Each is one
/// backward range of that identity's index, `(identity, job_id,
/// completed_at)`: only a completed claim has a `completed_at`, so the rest
/// sit at the NULL end, outside it.
///
/// Past the cursor's time is the range's own bound, `completed_at <= $4`; the
/// pages built on it break the tie at exactly `$4` as `NOT (completed_at = $4
/// AND id >= $5)`, which is `(completed_at, id) < ($4, $5)` inside the range.
/// Not written as that row comparison: Postgres estimates one from its first
/// column, so it applied the time bound's selectivity twice, expected fewer
/// rows than the page, and dropped the ordered scan that stops at the page --
/// reading the contributor's whole range, or every position record in the
/// fleet (0.5-2 s), for an old cursor anyone can send.
///
/// There is deliberately no `state = 'completed'`. It says nothing more, and
/// it lets the planner prove the fleet-wide `task_claims_completed_idx` usable,
/// which it then chose for a heavy contributor on a large job -- judging their
/// share of the job from their share of all claims -- and walked every
/// completion in the fleet: 6.2 s to return an empty page.
fn filtered_claims(worker: &WorkerFilter) -> Vec<String> {
    let range = |column: &str, param: &str| {
        format!(
            "SELECT c.id, c.completed_at FROM task_claims c
             WHERE c.{column} = {param}::uuid AND c.job_id = $1
               AND c.completed_at IS NOT NULL
               AND ($4::timestamptz IS NULL OR c.completed_at <= $4)"
        )
    };
    let mut ranges = Vec::new();
    if worker.user_id.is_some() {
        ranges.push(range("claimed_by_user_id", "$2"));
    }
    if worker.anon_uuid.is_some() {
        ranges.push(range("claimed_by_anon_uuid", "$3"));
    }
    ranges
}

/// One identity's opening-rack page over its claim range (`filtered_claims`).
fn opening_rack_page(claims: &str) -> String {
    format!(
        "SELECT r.id, r.task_id, r.rack, r.num_moves, r.submitted_at,
                r.task_claim_id, cl.completed_at AS at
         FROM ({claims}) cl
         JOIN position_analysis_records r ON r.task_claim_id = cl.id
         WHERE $4::timestamptz IS NULL
               OR NOT (cl.completed_at = $4 AND r.id >= $5)
         ORDER BY cl.completed_at DESC, r.id DESC
         LIMIT $6"
    )
}

/// One identity's games page over its claim range (`filtered_claims`).
fn game_page(claims: &str) -> String {
    format!(
        "SELECT r.task_claim_id, cl.completed_at AS at
         FROM ({claims}) cl
         JOIN game_results r ON r.task_claim_id = cl.id
         WHERE $4::timestamptz IS NULL
               OR NOT (cl.completed_at = $4 AND cl.id >= $5)
         ORDER BY cl.completed_at DESC, cl.id DESC
         LIMIT $6"
    )
}

/// One identity's page, or two merged. Each page is complete on its own --
/// its range, its records, its order and its LIMIT -- so the merge is of at
/// most two pages. Merged any earlier, as one `UNION ALL` of the two claim
/// ranges under a single sort, Postgres did not merge the ranges in order: it
/// read and sorted every claim of both identities in the job (1.3-2.5 s),
/// for a name anyone can arrange to be both by registering a heavy anonymous
/// worker's public pseudonym.
fn merged_pages(pages: impl Iterator<Item = String>, order: &str) -> String {
    let pages: Vec<String> = pages.map(|page| format!("({page})")).collect();
    match pages.as_slice() {
        [one] => one.clone(),
        many => format!(
            "SELECT * FROM ({}) merged ORDER BY {order} LIMIT $6",
            many.join(" UNION ALL ")
        ),
    }
}

/// The feed queries' worker clause, over `$2` (an account) and `$3` (an
/// anonymous worker). Every variant mentions both, typed, so the statement
/// prepares whichever are NULL.
///
/// A filtered feed is sent unprepared (`persistent(false)`), so it is planned
/// for the values it is run with: the claim range's bound, `completed_at <= $4`,
/// is an index condition only once `$4 IS NULL` has been decided, which a
/// cached generic plan cannot do.
fn worker_predicate(worker: Option<&WorkerFilter>) -> &'static str {
    match worker {
        None => "AND $2::uuid IS NULL AND $3::uuid IS NULL",
        Some(WorkerFilter { user_id: Some(_), anon_uuid: None }) => {
            "AND c.claimed_by_user_id = $2::uuid AND $3::uuid IS NULL"
        }
        Some(WorkerFilter { user_id: None, anon_uuid: Some(_) }) => {
            "AND $2::uuid IS NULL AND c.claimed_by_anon_uuid = $3::uuid"
        }
        Some(_) => "AND (c.claimed_by_user_id = $2::uuid OR c.claimed_by_anon_uuid = $3::uuid)",
    }
}

/// The three cursor shapes this route uses. Each returns `None`s for a missing
/// or unparseable cursor, which the queries read as "start at the beginning" —
/// a cursor is opaque, so a caller cannot be expected to repair one.
fn opening_rack_cursor(
    cursor: Option<&[String]>,
) -> (Option<chrono::DateTime<chrono::Utc>>, Option<i64>) {
    match cursor {
        Some([time, id]) => (micros_to_time(time), id.parse().ok()),
        _ => (None, None),
    }
}

fn game_result_cursor(
    cursor: Option<&[String]>,
) -> (Option<chrono::DateTime<chrono::Utc>>, Option<Uuid>) {
    match cursor {
        Some([time, claim]) => (micros_to_time(time), claim.parse().ok()),
        _ => (None, None),
    }
}

fn leave_cursor(cursor: Option<&[String]>) -> (Option<i32>, Option<String>) {
    match cursor {
        Some([generation, rack]) => (generation.parse().ok(), Some(rack.clone())),
        _ => (None, None),
    }
}

/// Only a time this feed can have produced: none before 1970. chrono holds
/// times far before 4713 BC, where `timestamptz` starts, and Postgres refused
/// such a cursor at the bind (22008, "timestamp out of range"): a `500` on a
/// public route, for a cursor that should have read as no cursor.
fn micros_to_time(raw: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::from_timestamp_micros(raw.parse().ok()?).filter(|t| t.timestamp() >= 0)
}

/// A move's first two plies of simulation statistics, as a JSON array column
/// `plies` of `{ply, bingo_percentage, average_score}` in ply order, for a
/// query over `position_analysis_moves m`: what a move list shows beside each
/// move (P1-S, P1-BP, P2-S, P2-BP). Empty for a move nothing simulated, and
/// fewer for a job that recorded fewer. A probe of `(move_id, ply)` per move.
pub(crate) const FIRST_PLIES: &str = "COALESCE((
        SELECT jsonb_agg(jsonb_build_object('ply', p.ply,
                                            'bingo_percentage', p.bingo_percentage,
                                            'average_score', p.average_score)
                         ORDER BY p.ply)
        FROM position_analysis_plies p WHERE p.move_id = m.id AND p.ply < 2
    ), '[]'::jsonb) AS plies";

/// The ranked move lists for one rack, one per analysis, from
/// `position_analysis_moves`, each move with its win percentage and its first
/// two plies' statistics when the rack was simulated. An archived job's come
/// from its archive's search file instead (`archive::lookup`), whose lines
/// were built by [`live_rack_lookup`] and [`lookup_item`].
async fn rack_lookup(
    state: &AppState,
    job_id: Uuid,
    rack: &str,
) -> AppResult<super::CursorPage<serde_json::Value>> {
    // As the job's rack index spelt it when it handed the rack out, which is
    // how the record stores it.
    let canonical = crate::jobs::racks::RackIndex::spelling(rack);
    let items = match crate::archive::served(&state.read_pool, job_id).await? {
        Some(archive) => crate::archive::lookup(state, job_id, &archive, &canonical).await?,
        None => live_rack_lookup(&state.read_pool, job_id, &canonical).await?,
    };

    // A rack's lists come back in one page, so there is nothing to page to.
    let total = items.len() as i64;
    Ok(super::CursorPage { items, total, per_page: total.max(1), next_cursor: None })
}

/// One rack's lookup from the job's records: what [`rack_lookup`] answers for
/// a job that is not archived, and what an archive's verification compares
/// its search file with.
pub(crate) async fn live_rack_lookup(
    pool: &sqlx::PgPool,
    job_id: Uuid,
    canonical: &str,
) -> AppResult<Vec<serde_json::Value>> {
    // One probe of `(job_id, rack) WHERE game_index IS NULL` rather than a walk
    // of the job's tasks. `game_index IS NULL` is what keeps an incidentally
    // captured in-game position with the same rack out of an opening-rack
    // lookup.
    //
    // Ordered by record first: a rack an opening-rack job analysed more than
    // once, to reach a consensus, has one record per analysis, and ordering by
    // rank alone interleaved the lists --
    // two rank-1 rows, then two rank-2 rows -- as if one analysis had ranked
    // every move twice.
    // `analysis` numbers the rack's analyses from 1, so a page can tell them
    // apart and read their consensus.
    //
    // Each analysis's list is cut short when there are many: a consensus job
    // keeps up to 100 analyses of a rack, each of up to 32,767 moves, and
    // this route is public -- 3.3 million rows, each with its plies, built
    // and sent for one request. Together they are held to what one analysis
    // could always fill ([`RACK_LOOKUP_MOVES`]): a rack analysed once is
    // listed whole as it always was, and of many, each analysis's best moves,
    // which are what the page reads their consensus from. A probe of the
    // same index counts them first.
    let analyses: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM position_analysis_records r
         WHERE r.job_id = $1 AND r.rack = $2 AND r.game_index IS NULL",
    )
    .bind(job_id)
    .bind(canonical)
    .fetch_one(pool)
    .await?;
    let per_analysis = RACK_LOOKUP_MOVES / analyses.max(1);
    let rows = sqlx::query(&format!(
        "SELECT dense_rank() OVER (ORDER BY r.id)::int AS analysis,
                m.rank, m.move, m.score, m.equity, m.iterations, m.win_percentage, {FIRST_PLIES}
         FROM position_analysis_records r
         JOIN position_analysis_moves m ON m.record_id = r.id AND m.rank <= $3
         WHERE r.job_id = $1 AND r.rack = $2 AND r.game_index IS NULL
         ORDER BY r.id ASC, m.rank ASC"
    ))
    .bind(job_id)
    .bind(canonical)
    .bind(per_analysis)
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(lookup_item).collect())
}

/// One move of a rack lookup, from a row with the columns
/// [`live_rack_lookup`] selects. The archive's build reads the same columns
/// (`archive::write_search`) and makes its lines with this, so an archived
/// lookup is the live one by construction.
pub(crate) fn lookup_item(r: &sqlx::postgres::PgRow) -> serde_json::Value {
    serde_json::json!({
        "analysis": r.get::<i32, _>("analysis"),
        "rank": r.get::<i16, _>("rank"),
        "move": r.get::<String, _>("move"),
        "score": r.get::<i32, _>("score"),
        "equity": r.get::<f64, _>("equity"),
        "iterations": r.get::<Option<i64>, _>("iterations"),
        "win_percentage": r.get::<Option<f64>, _>("win_percentage"),
        "plies": r.get::<serde_json::Value, _>("plies"),
    })
}

/// The most moves a rack lookup lists across all of a rack's analyses: as
/// many as one analysis can record (`num_plays_recorded` is at most
/// `i16::MAX`), shared out evenly between them.
pub(crate) const RACK_LOOKUP_MOVES: i64 = i16::MAX as i64;

#[derive(Deserialize)]
struct RackSamplesQuery {
    /// How many racks, at most [`MAX_RACK_SAMPLES`]; 10 unless given.
    n: Option<i64>,
}

#[derive(Serialize)]
struct RackSamples {
    racks: Vec<String>,
}

/// The most racks one sample returns.
const MAX_RACK_SAMPLES: i64 = 50;

/// Probes per rack asked for, on a job too large to read whole: two probes
/// can land on one rack, and the extra ones make up for it.
const PROBES_PER_SAMPLE: i64 = 4;

/// The most analyses a job may have and still be read whole for a sample.
const RACK_SAMPLE_SMALL_JOB: i64 = 1000;

/// A few racks an opening-rack job has analysed, drawn at random, for its page
/// to offer under the rack lookup. Public, like the lookup.
///
/// The page took the first distinct racks of the newest results, which are
/// the tail of one batch: racks a fixed stride apart in the scattered
/// enumeration, and so alphabetically close. Not `ORDER BY random()` either,
/// which reads the whole job -- millions of records. A job of at most
/// [`RACK_SAMPLE_SMALL_JOB`] analyses is read whole, through
/// `position_analysis_records_job_rack_idx (job_id, rack)`, and sampled
/// exactly. A larger one is probed: a rack drawn uniformly from the job's
/// own rack space ([`RackIndex::rack_at`](crate::jobs::racks::RackIndex)),
/// then the first analysed rack at or after it in the same index, wrapping to
/// the first -- one index descent a probe, whatever the job's size, and no
/// index of its own (a `(job_id, id)` one, to probe ids instead, would cost an
/// entry per record on the largest table there is). A rack follows a run of
/// racks not yet analysed as often as the run is long, which the scattered
/// order keeps short. Duplicates are dropped, so fewer than `n` can come back.
async fn rack_samples(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<RackSamplesQuery>,
) -> AppResult<Json<RackSamples>> {
    use rand::seq::SliceRandom;
    use rand::Rng;
    let job = load_job(&state, id).await?;
    if job.job_type != JobType::OpeningRack {
        return Err(AppError::bad_request("only an opening-rack job's racks are sampled"));
    }
    let n = query.n.unwrap_or(10).clamp(1, MAX_RACK_SAMPLES) as usize;
    let pool = &state.read_pool;
    // An archived job's from its archive's blocks: its records are gone.
    if let Some(archive) = crate::archive::served(pool, id).await? {
        return Ok(Json(RackSamples { racks: crate::archive::sample(&state, id, &archive, n).await? }));
    }

    // In the index's order, so the read is a range of it however few of the
    // table's records are this job's: unordered, the planner may scan the
    // table for a job it guesses is common.
    let mut racks: Vec<String> = sqlx::query_scalar(
        "SELECT r.rack FROM position_analysis_records r
         WHERE r.job_id = $1 AND r.game_index IS NULL
         ORDER BY r.rack
         LIMIT $2",
    )
    .bind(id)
    .bind(RACK_SAMPLE_SMALL_JOB + 1)
    .fetch_all(pool)
    .await?;
    if racks.len() as i64 > RACK_SAMPLE_SMALL_JOB {
        let size: i32 =
            sqlx::query_scalar("SELECT rack_size FROM job_opening_rack_config WHERE job_id = $1")
                .bind(id)
                .fetch_one(pool)
                .await?;
        let letters = job_letters(&state, &job).await?;
        let index = crate::jobs::racks::RackIndex::new(&letters, size as usize)?;
        let probes: Vec<String> = {
            let mut rng = rand::thread_rng();
            (0..n as i64 * PROBES_PER_SAMPLE)
                .filter_map(|_| index.rack_at(rng.gen_range(0..index.total().max(1))))
                .collect()
        };
        racks = sqlx::query_scalar(
            "SELECT COALESCE(hit.rack, (
                        SELECT r.rack FROM position_analysis_records r
                        WHERE r.job_id = $1 AND r.game_index IS NULL
                        ORDER BY r.rack LIMIT 1))
             FROM unnest($2::text[]) WITH ORDINALITY AS p(probe, n)
             LEFT JOIN LATERAL (
                 SELECT r.rack FROM position_analysis_records r
                 WHERE r.job_id = $1 AND r.game_index IS NULL AND r.rack >= p.probe
                 ORDER BY r.rack LIMIT 1
             ) hit ON true
             ORDER BY p.n",
        )
        .bind(id)
        .bind(&probes)
        .fetch_all(pool)
        .await?;
    } else {
        // A rack analysed more than once, for a consensus, is one rack; the
        // read is in rack order, so its analyses are side by side.
        racks.dedup();
        racks.shuffle(&mut rand::thread_rng());
    }
    let mut seen = std::collections::HashSet::new();
    racks.retain(|rack| seen.insert(rack.clone()));
    racks.truncate(n);
    Ok(Json(RackSamples { racks }))
}

#[derive(Deserialize)]
struct PositionsQuery {
    per_page: Option<i64>,
    cursor: Option<String>,
    /// Only positions where the player to move held this rack, however it is
    /// typed ([`LetterDistribution::canonical_rack`]).
    rack: Option<String>,
}

/// The most positions one page returns: each carries its whole ranked list.
const MAX_POSITIONS_PER_PAGE: i64 = 20;

/// A saved position's own columns, as every positions route reads them.
const POSITION_COLUMNS: &str = "r.id, r.task_id, r.rack, r.position, r.game_index, r.turn_number,
                                r.previous_move, r.previous_move_score, r.played_move,
                                r.played_move_score, r.num_moves, r.analysis,
                                r.submitted_at";

/// A games or game-pairs job, or the `400` that says only those save positions.
async fn capturing_job(state: &AppState, id: Uuid) -> AppResult<Job> {
    let job = load_job(state, id).await?;
    if !crate::exports::may_capture_positions(job.job_type) {
        return Err(AppError::bad_request(
            "only games and game-pairs jobs save the positions they play",
        ));
    }
    Ok(job)
}

/// The letter distribution a job pins, parsed.
async fn job_letters(state: &AppState, job: &Job) -> AppResult<LetterDistribution> {
    let (name, content): (String, Vec<u8>) =
        sqlx::query_as("SELECT name, content FROM input_data WHERE id = $1")
            .bind(job.letterdist_id)
            .fetch_one(&state.read_pool)
            .await?;
    LetterDistribution::parse(&content, &name)
}

/// Rows of [`POSITION_COLUMNS`] as the API shows a saved position, each with
/// its ranked moves, which come in one read of `(record_id, rank)` -- each
/// with its first two plies' statistics ([`FIRST_PLIES`]) -- and what was
/// inferred of the opponent's leave first, when anything was (`null`
/// otherwise), in one primary-key read of `position_analysis_inference`.
///
/// `most_moves` bounds the ranked moves of each, and the move played is
/// there whatever its rank; `None` is every move the job kept.
async fn saved_positions(
    state: &AppState,
    rows: Vec<sqlx::postgres::PgRow>,
    most_moves: Option<i16>,
) -> AppResult<Vec<serde_json::Value>> {
    let ids: Vec<i64> = rows.iter().map(|r| r.get("id")).collect();
    let mut moves: HashMap<i64, Vec<serde_json::Value>> = HashMap::new();
    for m in sqlx::query(&format!(
        "SELECT m.record_id, m.rank, m.move, m.score, m.equity, m.iterations, m.win_percentage,
                m.mean_spread, m.fidelity_plies, {FIRST_PLIES}
         FROM position_analysis_moves m
         JOIN position_analysis_records r ON r.id = m.record_id
         WHERE m.record_id = ANY($1)
           AND ($2::smallint IS NULL OR m.rank <= $2 OR m.move = r.played_move)
         ORDER BY m.record_id, m.rank"
    ))
    .bind(&ids)
    .bind(most_moves)
    .fetch_all(&state.read_pool)
    .await?
    {
        moves.entry(m.get("record_id")).or_default().push(serde_json::json!({
            "rank": m.get::<i16, _>("rank"),
            "move": m.get::<String, _>("move"),
            "score": m.get::<i32, _>("score"),
            "equity": m.get::<f64, _>("equity"),
            "iterations": m.get::<Option<i64>, _>("iterations"),
            "win_percentage": m.get::<Option<f64>, _>("win_percentage"),
            "mean_spread": m.get::<Option<f64>, _>("mean_spread"),
            "fidelity_plies": m.get::<Option<i16>, _>("fidelity_plies"),
            "plies": m.get::<serde_json::Value, _>("plies"),
        }));
    }
    let mut inferences: HashMap<i64, serde_json::Value> = HashMap::new();
    for i in sqlx::query(
        "SELECT record_id, num_leaves, total_draws, average_equity, leaves
         FROM position_analysis_inference WHERE record_id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(&state.read_pool)
    .await?
    {
        inferences.insert(
            i.get("record_id"),
            serde_json::json!({
                "num_leaves": i.get::<i64, _>("num_leaves"),
                "total_draws": i.get::<i64, _>("total_draws"),
                "average_equity": i.get::<f64, _>("average_equity"),
                "leaves": i.get::<serde_json::Value, _>("leaves"),
            }),
        );
    }

    Ok(rows
        .into_iter()
        .map(|r| {
            let record: i64 = r.get("id");
            serde_json::json!({
                "task_id": r.get::<Uuid, _>("task_id"),
                "game_index": r.get::<Option<i16>, _>("game_index"),
                "turn_number": r.get::<Option<i16>, _>("turn_number"),
                "rack": r.get::<String, _>("rack"),
                "position": r.get::<Option<String>, _>("position"),
                "previous_move": r.get::<Option<String>, _>("previous_move"),
                "previous_move_score": r.get::<Option<i32>, _>("previous_move_score"),
                "played_move": r.get::<Option<String>, _>("played_move"),
                "played_move_score": r.get::<Option<i32>, _>("played_move_score"),
                "num_moves": r.get::<i32, _>("num_moves"),
                "analysis": r.get::<String, _>("analysis"),
                "submitted_at": r.get::<chrono::DateTime<chrono::Utc>, _>("submitted_at"),
                "moves": moves.remove(&record).unwrap_or_default(),
                "inference": inferences.remove(&record).unwrap_or(serde_json::Value::Null),
            })
        })
        .collect())
}

/// Saved positions as the API shows them, and for a game-pairs job each with
/// its `partner`: the same turn of the pair's other game, or `null` when that
/// game has no position at that turn (it had ended, or its result is not in).
///
/// A pair's two games share their tiles and differ in who moves first, so up
/// to the turn they first diverge they are one game, played by each player
/// from the other seat: the partner is the other player's answer to the same
/// position. That is what a job keeping first divergences
/// (`capture_first_divergence`) keeps, and the page shows the two side by
/// side. One read through `position_analysis_records_in_game_idx (task_id,
/// game_index, turn_number)`.
async fn saved_positions_with_partners(
    state: &AppState,
    job: &Job,
    rows: Vec<sqlx::postgres::PgRow>,
) -> AppResult<Vec<serde_json::Value>> {
    if job.job_type != JobType::GamePairs {
        return saved_positions(state, rows, None).await;
    }
    let mut tasks = Vec::with_capacity(rows.len());
    let mut games = Vec::with_capacity(rows.len());
    let mut turns = Vec::with_capacity(rows.len());
    for row in &rows {
        if let (Some(game), Some(turn)) =
            (row.get::<Option<i16>, _>("game_index"), row.get::<Option<i16>, _>("turn_number"))
        {
            tasks.push(row.get::<Uuid, _>("task_id"));
            games.push(game ^ 1);
            turns.push(turn);
        }
    }
    let partner_rows = sqlx::query(&format!(
        "SELECT {POSITION_COLUMNS} FROM position_analysis_records r
         JOIN unnest($1::uuid[], $2::smallint[], $3::smallint[]) AS k(task_id, game_index, turn_number)
           ON r.task_id = k.task_id AND r.game_index = k.game_index
          AND r.turn_number = k.turn_number"
    ))
    .bind(&tasks)
    .bind(&games)
    .bind(&turns)
    .fetch_all(&state.read_pool)
    .await?;
    let key = |item: &serde_json::Value| {
        (
            item["task_id"].as_str().unwrap_or_default().to_string(),
            item["game_index"].as_i64().unwrap_or(-1),
            item["turn_number"].as_i64().unwrap_or(-1),
        )
    };
    let mut partners: HashMap<(String, i64, i64), serde_json::Value> =
        saved_positions(state, partner_rows, None)
            .await?
            .into_iter()
            .map(|partner| (key(&partner), partner))
            .collect();
    let mut items = saved_positions(state, rows, None).await?;
    for item in &mut items {
        let (task, game, turn) = key(item);
        let partner = partners.remove(&(task, game ^ 1, turn)).unwrap_or(serde_json::Value::Null);
        item["partner"] = partner;
    }
    Ok(items)
}

/// The positions a games or game-pairs job captured (`capture_positions`)
/// where the player to move held one rack, newest first, each with its ranked
/// moves. Public, like everything else a job shows: an account only makes API
/// keys. A rack nothing was
/// captured with -- or that no tile of the job's distribution spells -- is an
/// empty page.
///
/// A rack is required: the page once listed every position newest first, ten
/// at a time, and now shows one at a time on a board -- a random one
/// (`/positions/random`) or one of a rack's -- so the feed had no reader left.
async fn job_positions(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<PositionsQuery>,
) -> AppResult<Json<super::CursorPage<serde_json::Value>>> {
    let job = capturing_job(&state, id).await?;
    let limit = query.per_page.unwrap_or(MAX_POSITIONS_PER_PAGE).clamp(1, MAX_POSITIONS_PER_PAGE);
    let Some(typed) = query.rack.as_deref().map(str::trim).filter(|rack| !rack.is_empty()) else {
        return Err(AppError::bad_request(
            "name the rack to search for (?rack=); /positions/random is any position",
        ));
    };
    // Spelt as MAGPIE spelt the rack it stored, which only the job's own
    // distribution can say: its machine-letter order, its multi-letter tiles.
    let Some(rack) = job_letters(&state, &job).await?.canonical_rack(typed) else {
        let empty = super::CursorPage { items: Vec::new(), total: -1, per_page: limit, next_cursor: None };
        return Ok(Json(empty));
    };
    let after = match query.cursor.as_deref().and_then(super::decode_cursor).as_deref() {
        Some([id]) => id.parse::<i64>().ok(),
        _ => None,
    };

    // A seek into `position_analysis_records_game_rack_idx`, newest (highest
    // id) first. One row past the page says whether there is a next: the page
    // shows positions one at a time, and a cursor on every full page offered
    // "Next" after a rack's only position, to a page saying it had none.
    //
    // A game-pairs job shows each position beside its partner, and a pair's
    // two games hold the same rack at the same turn until they diverge -- at a
    // first divergence, always. So the second game's position is left out
    // where the first game's matches the rack too: it is already on the page,
    // as that one's partner.
    let mut rows = sqlx::query(&format!(
        "SELECT {POSITION_COLUMNS} FROM position_analysis_records r
         WHERE r.job_id = $1 AND r.rack = $2 AND r.game_index IS NOT NULL
           AND ($3::bigint IS NULL OR r.id < $3)
           AND NOT ($5 AND r.game_index % 2 = 1 AND EXISTS (
               SELECT 1 FROM position_analysis_records p
               WHERE p.task_id = r.task_id AND p.game_index = r.game_index - 1
                 AND p.turn_number = r.turn_number AND p.rack = r.rack))
         ORDER BY r.id DESC
         LIMIT $4"
    ))
    .bind(id)
    .bind(&rack)
    .bind(after)
    .bind(limit + 1)
    .bind(job.job_type == JobType::GamePairs)
    .fetch_all(&state.read_pool)
    .await?;

    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    let next_cursor = more
        .then(|| rows.last())
        .flatten()
        .map(|last| super::encode_cursor(&[last.get::<i64, _>("id").to_string()]));
    let items = saved_positions_with_partners(&state, &job, rows).await?;
    Ok(Json(super::CursorPage { items, total: -1, per_page: limit, next_cursor }))
}

/// Tasks a random position or game is looked for in before the newest
/// position is taken instead: a task still being played has none yet.
const RANDOM_POSITION_TRIES: usize = 8;

/// The first row `in_task` finds in a random task of the job, or the job's
/// newest position ([`POSITION_COLUMNS`]) when a few tasks have none; `None`
/// for a job that has captured nothing. `in_task` reads from `task`, the task
/// drawn, with `$3` a random number from 0 up to 1. See [`random_position`]
/// for why it is drawn so.
async fn in_random_task(
    pool: &sqlx::PgPool,
    job_id: Uuid,
    in_task: &str,
) -> AppResult<Option<sqlx::postgres::PgRow>> {
    use rand::Rng;
    let (low, high): (Option<i64>, Option<i64>) =
        sqlx::query_as("SELECT min(seed), max(seed) FROM tasks WHERE job_id = $1")
            .bind(job_id)
            .fetch_one(pool)
            .await?;
    if let (Some(low), Some(high)) = (low, high) {
        for _ in 0..RANDOM_POSITION_TRIES {
            let (seed, at) = {
                let mut rng = rand::thread_rng();
                (rng.gen_range(low..=high), rng.gen::<f64>())
            };
            let row = sqlx::query(&format!(
                "WITH task AS (
                     SELECT id FROM tasks WHERE job_id = $1 AND seed >= $2 ORDER BY seed LIMIT 1
                 )
                 {in_task}"
            ))
            .bind(job_id)
            .bind(seed)
            .bind(at)
            .fetch_optional(pool)
            .await?;
            if row.is_some() {
                return Ok(row);
            }
        }
    }
    // The head of `position_analysis_records_feed_idx`.
    Ok(sqlx::query(&format!(
        "SELECT {POSITION_COLUMNS} FROM position_analysis_records r
         WHERE r.job_id = $1 AND r.game_index IS NOT NULL
         ORDER BY r.submitted_at DESC, r.id DESC
         LIMIT 1"
    ))
    .bind(job_id)
    .fetch_optional(pool)
    .await?)
}

/// One position a games or game-pairs job captured, drawn at random, with its
/// ranked moves; `null` when the job has captured none. Signed-in users only,
/// as the search is.
///
/// Not `ORDER BY random()`, which reads every position of the job to return
/// one -- millions, for a job that captures. Two index probes instead: a
/// random seed in the job's range, and the first task at or after it through
/// `tasks_seed_unique_idx (job_id, seed)`; then a random turn of that task's
/// games through `position_analysis_records_in_game_idx (task_id, game_index,
/// turn_number)`, which holds a batch's few hundred at most. A task's seeds
/// step evenly through the job's range, so the draw is close to uniform over
/// tasks. A task without positions -- one being played, or claimed and not
/// yet returned -- is passed over for another draw, and after a few the
/// newest position of the job is taken, so a job with any position always
/// shows one.
async fn random_position(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Option<serde_json::Value>>> {
    let job = capturing_job(&state, id).await?;
    let row = in_random_task(
        &state.read_pool,
        id,
        &format!(
            "SELECT {POSITION_COLUMNS} FROM position_analysis_records r
             WHERE r.task_id = (SELECT id FROM task) AND r.game_index IS NOT NULL
             ORDER BY r.game_index, r.turn_number
             OFFSET floor($3 * (
                 SELECT count(*) FROM position_analysis_records r
                 WHERE r.task_id = (SELECT id FROM task) AND r.game_index IS NOT NULL
             ))::bigint
             LIMIT 1"
        ),
    )
    .await?;
    Ok(Json(saved_positions_with_partners(&state, &job, row.into_iter().collect()).await?.pop()))
}

/// The most ranked moves each turn of a whole game carries, the move played
/// beside them. A page steps through the game a turn at a time; at a hundred
/// moves a turn, which a job may record, one game was a megabyte.
const GAME_MOVES_PER_TURN: i16 = 15;

/// A saved game: every position kept of it, in turn order.
#[derive(Serialize)]
struct SavedGame {
    game_index: i16,
    /// In turn order, each as `/positions` shows one but without a `partner`.
    /// The first is not turn 0 when that move came from an opening book, from
    /// which MAGPIE records no position.
    positions: Vec<serde_json::Value>,
}

/// What a page steps through: a game, or for a game-pairs job both of a
/// pair's, the lower `game_index` first. Two lists, not one of partners: the
/// games differ in length once they diverge, and pairing them turn by turn
/// drops the end of the longer.
#[derive(Serialize)]
struct SavedGames {
    task_id: Uuid,
    games: Vec<SavedGame>,
}

/// The saved game `game_index` of a task, with its pair's other game when the
/// job plays pairs. One read through `position_analysis_records_in_game_idx
/// (task_id, game_index, turn_number)`, and one each of the moves and the
/// inferences. Empty when nothing was saved of either.
async fn load_saved_games(
    state: &AppState,
    job: &Job,
    task_id: Uuid,
    game_index: i16,
) -> AppResult<SavedGames> {
    let indexes = if job.job_type == JobType::GamePairs {
        vec![game_index & !1, game_index | 1]
    } else {
        vec![game_index]
    };
    let rows = sqlx::query(&format!(
        "SELECT {POSITION_COLUMNS} FROM position_analysis_records r
         WHERE r.task_id = $1 AND r.game_index = ANY($2) AND r.game_index IS NOT NULL
           AND r.job_id = $3
         ORDER BY r.game_index, r.turn_number"
    ))
    .bind(task_id)
    .bind(&indexes)
    .bind(job.id)
    .fetch_all(&state.read_pool)
    .await?;
    let mut games: Vec<SavedGame> = Vec::new();
    let played: Vec<i16> = rows.iter().map(|r| r.get("game_index")).collect();
    let positions = saved_positions(state, rows, Some(GAME_MOVES_PER_TURN)).await?;
    for (game_index, position) in played.into_iter().zip(positions) {
        match games.last_mut() {
            Some(game) if game.game_index == game_index => game.positions.push(position),
            _ => games.push(SavedGame { game_index, positions: vec![position] }),
        }
    }
    Ok(SavedGames { task_id, games })
}

/// Every position a job saved of one game, or of one pair's two, for the page
/// to step through without asking again. Public, as the positions are.
async fn saved_game(
    State(state): State<AppState>,
    Path((id, task_id, game_index)): Path<(Uuid, Uuid, i16)>,
) -> AppResult<Json<SavedGames>> {
    let job = capturing_job(&state, id).await?;
    let games = load_saved_games(&state, &job, task_id, game_index).await?;
    if games.games.is_empty() {
        return Err(AppError::not_found("this job saved no positions of that game"));
    }
    Ok(Json(games))
}

/// A game, or a pair, drawn at random from those a job saved positions of, as
/// [`saved_game`] returns it; `null` when it has saved none. A random task as
/// [`random_position`] draws one, then one of its games: their indexes run
/// from 0, and every game has a position, so two probes of the same index.
async fn random_game(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Option<SavedGames>>> {
    let job = capturing_job(&state, id).await?;
    let row = in_random_task(
        &state.read_pool,
        id,
        "SELECT r.task_id, r.game_index FROM position_analysis_records r
         WHERE r.task_id = (SELECT id FROM task)
           AND r.game_index >= floor($3 * (1 + (
               SELECT max(r.game_index) FROM position_analysis_records r
               WHERE r.task_id = (SELECT id FROM task)
           )))::int
         ORDER BY r.game_index
         LIMIT 1",
    )
    .await?;
    let Some(row) = row else { return Ok(Json(None)) };
    let (task_id, game_index) = (row.get("task_id"), row.get("game_index"));
    Ok(Json(Some(load_saved_games(&state, &job, task_id, game_index).await?)))
}

/// What a saved position is drawn on: the job's board and what its tiles
/// score, parsed from the bytes the job pins -- which until now reached the
/// site only as the files' names.
#[derive(Serialize)]
struct BoardView {
    #[serde(flatten)]
    layout: crate::board::BoardLayout,
    /// Every letter in machine-letter order, the blank's row (`?`) first.
    letters: Vec<crate::jobs::racks::Letter>,
}

/// A job's board layout and letter scores. Public, like the settings that
/// name them: there is nothing in a board to keep from anyone.
async fn job_board(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> AppResult<Json<BoardView>> {
    let job = load_job(&state, id).await?;
    let layout: Vec<u8> = sqlx::query_scalar("SELECT content FROM input_data WHERE id = $1")
        .bind(job.layout_id)
        .fetch_one(&state.read_pool)
        .await?;
    // Job creation refuses a layout MAGPIE would, so this is a job made before
    // that check, or a row changed under it.
    let layout = crate::board::BoardLayout::parse(&layout)
        .map_err(|problem| AppError::internal(format!("job {id}'s board layout {problem}")))?;
    let letters = job_letters(&state, &job).await?.letters().to_vec();
    Ok(Json(BoardView { layout, letters }))
}

/// How many live job streams are open at once, across every job.
const MAX_LIVE_STREAMS: usize = 2000;
static LIVE_STREAMS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(MAX_LIVE_STREAMS);

/// How many of them one client address may hold. The global cap alone let one
/// host hold every place, idle, and every other page got a 503 for as long as
/// it stayed connected. Generous for one household or office behind one
/// address; nowhere near the global cap.
const MAX_LIVE_STREAMS_PER_ADDRESS: usize = 32;

/// Open streams per client address; an address leaves the map with its last.
#[derive(Debug, Default)]
struct StreamsByAddress(std::sync::Mutex<HashMap<IpAddr, usize>>);

static STREAMS_BY_ADDRESS: std::sync::LazyLock<StreamsByAddress> =
    std::sync::LazyLock::new(StreamsByAddress::default);

/// One address's place among its streams, given back on drop.
#[derive(Debug)]
struct AddressStream<'a> {
    table: &'a StreamsByAddress,
    address: IpAddr,
}

impl StreamsByAddress {
    fn take(&self, address: IpAddr, cap: usize) -> Option<AddressStream<'_>> {
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let count = open.entry(address).or_insert(0);
        if *count >= cap {
            return None;
        }
        *count += 1;
        Some(AddressStream { table: self, address })
    }
}

impl Drop for AddressStream<'_> {
    fn drop(&mut self) {
        let mut open = self.table.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = open.get_mut(&self.address) {
            *count -= 1;
            if *count == 0 {
                open.remove(&self.address);
            }
        }
    }
}

/// A place among the live streams -- this address's share first, then the
/// global cap -- or the 503 that says there is none. Both are held for the
/// life of the stream.
fn stream_permit<'a>(
    streams: &'a tokio::sync::Semaphore,
    by_address: &'a StreamsByAddress,
    address: IpAddr,
    per_address: usize,
) -> AppResult<(AddressStream<'a>, tokio::sync::SemaphorePermit<'a>)> {
    let unavailable = |message: &str| AppError {
        retry_after: Some(30),
        ..AppError::new(axum::http::StatusCode::SERVICE_UNAVAILABLE, "unavailable", message)
    };
    let mine = by_address
        .take(address, per_address)
        .ok_or_else(|| unavailable("too many live pages are open from this address"))?;
    let global = streams
        .try_acquire()
        .map_err(|_| unavailable("too many live pages are open; this one will try again shortly"))?;
    Ok((mine, global))
}

/// SSE events as results land -- coalesced, at most one per
/// `JOB_STATS_CACHE_SECONDS` -- each carrying the payload `GET /api/jobs/:id`
/// would return.
async fn job_stream(
    State(state): State<AppState>,
    ClientIp(address): ClientIp,
    Path(id): Path<Uuid>,
) -> AppResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    // A stream is a connection, a task and a receiver for as long as the page
    // is open, on a public route: unbounded, one host could hold enough of
    // them to run the task out of memory. Past the cap a 503, which the page
    // answers by trying again later (`frontend/src/lib/sse.ts`).
    let permit = stream_permit(
        &LIVE_STREAMS,
        &STREAMS_BY_ADDRESS,
        address,
        MAX_LIVE_STREAMS_PER_ADDRESS,
    )?;
    let job = load_job(&state, id).await?;
    // Subscribed before the first payload is read: a push published between
    // the two was lost, and on a quiet job nothing followed it.
    let receiver = state.sse.subscribe(id);
    let initial =
        jobstats::payload(&state.read_pool, &job, state.cfg.stats_cache, state.cfg.contributors_cache).await?;

    let updates = tokio_stream::wrappers::BroadcastStream::new(receiver)
        .filter_map(|msg| async move { msg.ok() });

    // Ended when the process is told to stop. The stream has no end of its
    // own, and graceful shutdown waits for every open response: see
    // `state::Shutdown`. The page subscribes again by itself
    // (`frontend/src/lib/sse.ts`).
    let shutdown = state.shutdown.clone();
    let stream = futures::stream::once(async move { initial })
        .chain(updates)
        .map(move |payload| {
            // Held for the life of the stream.
            let _ = &permit;
            Ok(Event::default().event("stats").data(payload.as_ref()))
        })
        .take_until(async move { shutdown.triggered().await });

    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

/// Newline-delimited JSON of every record for the job, streamed straight from a
/// cursor so an offline analysis download never buffers the whole job in memory.
///
/// **Admin-only, and capped.** It was public, unpaginated and unmetered, which
/// made one HTTP request enough to start a scan of tens of millions of rows —
/// and the resource it consumes is not CPU but a pool connection, held for as
/// long as the caller keeps reading, out of twenty. Bulk reads are an admin
/// operation now; the public gets `GET /api/jobs/:id/results`, which is
/// paginated. For a completed job this defers to its final export, which is the
/// same corpus read once rather than once per caller.
#[derive(Deserialize)]
pub(super) struct StreamQuery {
    /// Games and game-pairs jobs only: stream the positions the job captured
    /// while playing, each with its ranked moves, instead of its result rows.
    #[serde(default)]
    positions: bool,
}

pub(super) async fn job_results_stream(
    State(state): State<AppState>,
    _admin: crate::auth::AdminUser,
    Path(id): Path<Uuid>,
    Query(query): Query<StreamQuery>,
) -> AppResult<axum::response::Response> {
    let job = load_job(&state, id).await?;
    if query.positions && !crate::exports::may_capture_positions(job.job_type) {
        return Err(AppError::bad_request(
            "?positions=true is for games and game-pairs jobs, which can capture positions \
             while playing; an opening-rack job's stream already is its positions",
        ));
    }

    // An archived job's are its archive's copy of its final export, which
    // never expires; its rows are, or are about to be, gone.
    if let Some(archive) = crate::archive::served(&state.pool, id).await? {
        let url = state
            .artifacts
            .presigned_get(&archive.results_key, crate::exports::DOWNLOAD_URL_TTL)
            .await?;
        return Ok((StatusCode::SEE_OTHER, [(axum::http::header::LOCATION, url)]).into_response());
    }

    // A completed job's results are immutable, so an export of them is a stable
    // artifact: read it instead of re-scanning. The redirect is what puts the
    // cheap path in front of a caller without them having to know about it.
    // Only a final export: a snapshot taken while the job ran is short of the
    // corpus, and was once served as it.
    if job.status == crate::models::job::JobStatus::Completed {
        if let Some(ready) = crate::exports::newest_ready(&state.pool, id).await? {
            // The positions' own artifact when that is what was asked for. An
            // export with none -- the job captured nothing -- falls through to
            // the scan below, which streams the same nothing.
            let key = if query.positions {
                ready.positions_artifact_key
            } else {
                Some(ready.artifact_key)
            };
            if let Some(key) = key {
                let url = state
                    .artifacts
                    .presigned_get(&key, crate::exports::DOWNLOAD_URL_TTL)
                    .await?;
                return Ok((StatusCode::SEE_OTHER, [(axum::http::header::LOCATION, url)])
                    .into_response());
            }
        }
    }

    // Held for the life of the stream, and released when the response body is
    // dropped — which covers a caller that disconnects half way as well as one
    // that reads to the end.
    let permit = state
        .result_streams
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError {
            message: format!(
                "{} result streams are already running, the most at once; try again when one ends",
                crate::state::MAX_CONCURRENT_RESULT_STREAMS
            ),
            ..AppError::rate_limited(30)
        })?;

    // The main pool, not the display one: this cursor is held for as long as
    // the caller keeps reading, which the display pool's statement timeout
    // exists to forbid. The permit above is what bounds it instead.
    //
    // A stream is complete exactly when it ends without an error (PLAN.md,
    // "Exports"), so everything that can fail before the first row is done
    // before the response head goes out, where a failure is still a status:
    // settled here, a completed leave job's unmerged results failed to merge
    // and the stream went on without them; connected inside the body, a busy
    // pool answered `200` and an empty download (the audit's pass 20).
    //
    // A completed leave job may still hold accepted results that no merge
    // has folded into the rows about to be read (`exports::settle`); an
    // active one is a moving target either way, and is left to its sweep.
    if job.status == crate::models::job::JobStatus::Completed {
        crate::exports::settle(&state.pool, &job).await?;
    }
    // Closed rather than returned when the stream ends: a pool connection
    // dropped mid-result is drained first, so a caller that hung up after
    // a line left the whole corpus building on a connection the permit no
    // longer counted (thirty-first audit). Closing it ends the query.
    let mut conn = state.pool.acquire().await?;
    conn.close_on_drop();
    let stream = async_stream::stream! {
        let _permit = permit;
        let mut conn = conn;
        // The export's own queries, so the stream of an active job and the
        // export of a completed one are the same corpus -- an opening-rack
        // record with its ranked moves nested in it, not the record alone.
        let query = if query.positions {
            crate::exports::positions_query()
        } else {
            crate::exports::export_query(job.job_type)
        };
        let mut rows = sqlx::query(query).bind(id).fetch(&mut *conn);
        while let Some(row) = rows.next().await {
            match row {
                Ok(row) => {
                    // Already a line of JSON text: the export's queries
                    // serialize in Postgres, so nothing is parsed here.
                    let mut line: String = row.get("row");
                    line.push('\n');
                    yield Ok::<_, std::io::Error>(line);
                }
                Err(err) => {
                    // An error, not an end: the body is cut off without its
                    // closing chunk, which a client reports as a failed
                    // transfer. Ended quietly, the rows so far read as the
                    // whole corpus (the audit's pass 20).
                    tracing::error!(error = %err, "result stream failed mid-flight");
                    yield Err(std::io::Error::other("the results query failed part-way"));
                    break;
                }
            }
        }
    };

    Ok((
        [(axum::http::header::CONTENT_TYPE, "application/x-ndjson")],
        axum::body::Body::from_stream(stream),
    )
        .into_response())
}

#[derive(Serialize)]
struct UserListItem {
    id: Uuid,
    username: String,
    is_admin: bool,
    created_at: chrono::DateTime<chrono::Utc>,
    tasks_completed: i64,
}

async fn list_users(
    State(state): State<AppState>,
    Query(query): Query<PageQuery>,
) -> AppResult<Json<super::Page<UserListItem>>> {
    let (limit, offset) = super::paginate(query.page, query.per_page);

    // Email addresses are deliberately absent — this endpoint is public.
    // `users.tasks_completed` is a running total rather than a count over
    // `task_claims`. The page orders by it, so counting meant computing every
    // user's whole claim history before the LIMIT could apply; the partial
    // index on (tasks_completed DESC, created_at ASC) now serves both.
    // Counted first, so a page past the end is answered without its query,
    // as `/api/workers` is: `?page=` is anyone's, and a huge one read every
    // account to return nothing.
    let total = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users WHERE deleted_at IS NULL")
        .fetch_one(&state.read_pool)
        .await?;
    let rows = if offset >= total {
        Vec::new()
    } else {
        sqlx::query(
            "SELECT u.id, u.username, u.is_admin, u.created_at, u.tasks_completed
             FROM users u
             WHERE u.deleted_at IS NULL
             ORDER BY u.tasks_completed DESC, u.created_at ASC, u.id ASC
             LIMIT $1 OFFSET $2",
        )
        .bind(limit)
        .bind(offset)
        .fetch_all(&state.read_pool)
        .await?
    };

    Ok(Json(super::Page {
        items: rows
            .into_iter()
            .map(|r| UserListItem {
                id: r.get("id"),
                username: r.get("username"),
                is_admin: r.get("is_admin"),
                created_at: r.get("created_at"),
                tasks_completed: r.get("tasks_completed"),
            })
            .collect(),
        total,
        page: query.page.max(0),
        per_page: limit,
    }))
}

#[derive(Serialize)]
pub(super) struct WorkerListItem {
    user_id: Option<Uuid>,
    /// An anonymous worker's public name; see `auth::public_anon_id`.
    anon_id: Option<String>,
    /// The anonymous worker's UUID, which is its credential: admin listing only.
    #[serde(skip_serializing_if = "Option::is_none")]
    anon_uuid: Option<Uuid>,
    username: Option<String>,
    /// Every claim this contributor completed, held from claim to submission:
    /// MAGPIE reports no CPU time, so this is the compute it is credited with.
    compute_seconds: f64,
    /// Every move generation MAGPIE reported doing for this contributor's
    /// completed claims: the measure of work done, whatever the machine.
    movegens: i64,
    tasks_completed: i64,
    last_seen_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// What the contributor list is ranked by. Each has a partial index per kind
/// of identity (`users_worker_*_idx`, `anonymous_workers_*_idx`), which is what
/// keeps every order a merge of two index scans.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum WorkerSort {
    /// The default: the work a contributor's machine actually did, as MAGPIE
    /// counts it. Tasks undercount a machine that plays slow, deep games, and
    /// compute time -- a claim's time held -- overcounts a slow machine.
    #[default]
    Movegens,
    Compute,
    Tasks,
}

impl WorkerSort {
    /// The counter column, on either table. From this closed set only, since
    /// it is spliced into the statement.
    fn column(self) -> &'static str {
        match self {
            WorkerSort::Movegens => "movegens",
            WorkerSort::Compute => "compute_ms",
            WorkerSort::Tasks => "tasks_completed",
        }
    }
}

#[derive(Deserialize)]
pub(super) struct WorkerPageQuery {
    #[serde(default)]
    page: i64,
    per_page: Option<i64>,
    #[serde(default)]
    sort: WorkerSort,
}

async fn list_workers(
    State(state): State<AppState>,
    Query(query): Query<WorkerPageQuery>,
) -> AppResult<Json<super::Page<WorkerListItem>>> {
    worker_page(&state, query, false).await
}

/// The same list with anonymous workers' real UUIDs, which banning one needs.
pub(super) async fn list_workers_admin(
    State(state): State<AppState>,
    _admin: crate::auth::AdminUser,
    Query(query): Query<WorkerPageQuery>,
) -> AppResult<Json<super::Page<WorkerListItem>>> {
    worker_page(&state, query, true).await
}

async fn worker_page(
    state: &AppState,
    query: WorkerPageQuery,
    with_credentials: bool,
) -> AppResult<Json<super::Page<WorkerListItem>>> {
    let (limit, offset) = super::paginate(query.page, query.per_page);
    let rank = query.sort.column();

    // Counted first, so a page past the end is answered without its query:
    // each arm reads `offset + limit` rows of its index before the merge, and
    // `?page=` is anyone's (a huge one read every contributor, 0.3 s at
    // 300,000 of them).
    let total = sqlx::query_scalar::<_, i64>(
        "SELECT (SELECT COUNT(*) FROM users WHERE tasks_completed > 0)
              + (SELECT COUNT(*) FROM anonymous_workers WHERE tasks_completed > 0)",
    )
    .fetch_one(&state.read_pool)
    .await?;

    // Both kinds of contributor in one ranking, each from its own running
    // total -- whichever `rank` is. Each arm is an ordered scan of its own
    // partial index for that counter (every one has the list's predicate,
    // `tasks_completed > 0`, so every order lists the same contributors), cut
    // off at the end of the requested page, and the two are merged. The arms must be
    // limited themselves: with the LIMIT only outside the UNION, Postgres
    // sorted every contributor of both kinds on each view (the constant NULL
    // column in each arm defeats a merge of the index orders). Within a count,
    // the outer order puts accounts (by id) before anonymous identities (by
    // UUID) -- a NULL sorts last -- which is what each arm's own order gives,
    // so the first `offset + limit` of each arm hold the page.
    //
    // `last_seen_at` here is the last *task finished*, which is what this list
    // has always shown; it is deliberately not `anonymous_workers.last_seen_at`,
    // which any request touches and answers a different question.
    //
    // The identity breaks ties. Contributions tie all the time -- every worker
    // with one task finished -- and ordered by the count alone, Postgres is free
    // to order a tie differently for each LIMIT, so paging through the list
    // showed some contributors twice and others never. A row has exactly one of
    // the two ids, so together they are a total order.
    //
    // The pseudonym is hashed after the page is chosen, for its rows only:
    // computed inside the anonymous arm, it was a SHA-256 of every contributing
    // anonymous identity on every view of a public, unmetered page.
    let rows = if offset >= total {
        Vec::new()
    } else {
        sqlx::query(&format!(
            "SELECT c.user_id, c.anon_uuid,
                    CASE WHEN c.anon_uuid IS NOT NULL
                         THEN left(encode(sha256(convert_to(c.anon_uuid::text, 'UTF8')), 'hex'), 16)
                    END AS anon_id,
                    c.username, c.compute_ms, c.movegens,
                    c.tasks_completed, c.last_seen_at
             FROM (
                 SELECT * FROM (
                     (SELECT u.id AS user_id, NULL::uuid AS anon_uuid, u.username,
                             u.compute_ms, u.movegens, u.tasks_completed,
                             u.last_completed_at AS last_seen_at
                      FROM users u WHERE u.tasks_completed > 0
                      ORDER BY u.{rank} DESC, u.id
                      LIMIT $3)
                     UNION ALL
                     (SELECT NULL::uuid, w.uuid, NULL::text,
                             w.compute_ms, w.movegens, w.tasks_completed,
                             w.last_completed_at
                      FROM anonymous_workers w WHERE w.tasks_completed > 0
                      ORDER BY w.{rank} DESC, w.uuid
                      LIMIT $3)
                 ) contributors
                 ORDER BY {rank} DESC, user_id, anon_uuid
                 LIMIT $1 OFFSET $2
             ) c
             ORDER BY c.{rank} DESC, c.user_id, c.anon_uuid"
        ))
        .bind(limit)
        .bind(offset)
        .bind(offset.saturating_add(limit))
        .fetch_all(&state.read_pool)
        .await?
    };

    Ok(Json(super::Page {
        items: rows
            .into_iter()
            .map(|r| WorkerListItem {
                user_id: r.get("user_id"),
                anon_id: r.get("anon_id"),
                anon_uuid: if with_credentials { r.get("anon_uuid") } else { None },
                username: r.get("username"),
                compute_seconds: r.get::<i64, _>("compute_ms") as f64 / 1000.0,
                movegens: r.get("movegens"),
                tasks_completed: r.get("tasks_completed"),
                last_seen_at: r.get("last_seen_at"),
            })
            .collect(),
        total,
        page: query.page.max(0),
        per_page: limit,
    }))
}

/// One job type's share of the work: the move generations reported for it,
/// the compute time its claims were credited with (claim to submission, in
/// seconds, as the contributor list shows it) and its completed tasks.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Contribution {
    pub movegens: i64,
    pub compute_seconds: f64,
    pub tasks: i64,
}

/// The work by the type of job it was done for: the whole site's
/// (`/api/workers/movegens`), or one contributor's
/// (`/api/workers/user/:id/movegens`, `/api/workers/anon/:anon_id/movegens`).
/// Every type is always present, at 0 when nothing was done for it, so a page
/// lists the four whatever the data; the totals are the four's sum.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct ContributionsByType {
    pub opening_rack: Contribution,
    pub games: Contribution,
    pub game_pairs: Contribution,
    pub leave_generation: Contribution,
}

/// A row of either query: the job type, then movegens, compute
/// milliseconds and completed tasks.
type ContributionRow = (JobType, i64, i64, i64);

impl ContributionsByType {
    fn from_rows(rows: impl IntoIterator<Item = ContributionRow>) -> Self {
        let mut by_type = ContributionsByType::default();
        for (job_type, movegens, compute_ms, tasks) in rows {
            let share = match job_type {
                JobType::OpeningRack => &mut by_type.opening_rack,
                JobType::Games => &mut by_type.games,
                JobType::GamePairs => &mut by_type.game_pairs,
                JobType::LeaveGeneration => &mut by_type.leave_generation,
            };
            share.movegens += movegens;
            share.compute_seconds += compute_ms as f64 / 1000.0;
            share.tasks += tasks;
        }
        by_type
    }
}

/// The site's work by job type, from the jobs' own running totals
/// (`jobs.movegens`, `compute_ms`, `tasks_completed`): one row per job,
/// whatever the claims number, in one scan of a small table. They are credited
/// in the transaction that credits each claim's contributor, and a purge or
/// delete takes them away with what it gives the contributors back, so these
/// sum to the contributor list's columns -- which summing the claims would
/// too, at a read of every claim the site ever completed per view of a page
/// that refreshes itself.
async fn site_contributions(State(state): State<AppState>) -> AppResult<Json<ContributionsByType>> {
    let rows = sqlx::query_as::<_, ContributionRow>(
        "SELECT job_type, COALESCE(SUM(movegens), 0)::bigint, COALESCE(SUM(compute_ms), 0)::bigint,
                COALESCE(SUM(tasks_completed), 0)::bigint
         FROM jobs GROUP BY job_type",
    )
    .fetch_all(&state.read_pool)
    .await?;
    Ok(Json(ContributionsByType::from_rows(rows)))
}

/// One identity's work by job type, the identity in `$1`: its claims summed
/// per job, through its own index (`task_claims_user_idx` / `_anon_idx`, which
/// are ordered by job within the identity and carry each claim's `movegens`
/// and `claimed_at` beside its `completed_at`, so the walk reads no heap page
/// it can skip), then the jobs -- one row each -- grouped by type. Public for
/// the plan test, which holds it to that index.
///
/// No `state = 'completed'`: only a completed claim has a `completed_at` and
/// movegens (the submit path writes both as it completes it), so a FILTER on
/// `completed_at` counts and times exactly the completed ones, and naming the
/// state invites the fleet-wide `task_claims_completed_idx` (see
/// `filtered_claims`). The compute expression is the submit path's
/// (`CLAIM_COMPUTE_MS`), which is NULL rather than 0 for an open claim, hence
/// the FILTER rather than a plain sum. A purged or deleted job's claims are
/// gone with it, so what it gave back to the contributor's total is out of
/// this too.
pub fn contributor_contributions_query(anonymous: bool) -> String {
    let identity = if anonymous { "claimed_by_anon_uuid" } else { "claimed_by_user_id" };
    format!(
        "SELECT j.job_type, SUM(t.movegens)::bigint, COALESCE(SUM(t.compute_ms), 0)::bigint,
                SUM(t.tasks)::bigint
         FROM (SELECT c.job_id, SUM(c.movegens) AS movegens,
                      SUM({compute}) FILTER (WHERE c.completed_at IS NOT NULL) AS compute_ms,
                      COUNT(*) FILTER (WHERE c.completed_at IS NOT NULL) AS tasks
               FROM task_claims c
               WHERE c.{identity} = $1 GROUP BY c.job_id) t
         JOIN jobs j ON j.id = t.job_id
         GROUP BY j.job_type",
        compute = super::worker::CLAIM_COMPUTE_MS,
    )
}

async fn contributor_contributions(
    state: &AppState,
    identity: Uuid,
    anonymous: bool,
) -> AppResult<Json<ContributionsByType>> {
    let rows = sqlx::query_as::<_, ContributionRow>(&contributor_contributions_query(anonymous))
        .bind(identity)
        .fetch_all(&state.read_pool)
        .await?;
    Ok(Json(ContributionsByType::from_rows(rows)))
}

/// A contributing account's breakdown, by the `user_id` the contributor list
/// gives it -- a deleted one's too, which the list shows under its tombstone.
/// Anyone else is `404`: the list's rows are what this answers for.
async fn user_contributions(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ContributionsByType>> {
    let contributes: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1 AND tasks_completed > 0)")
            .bind(id)
            .fetch_one(&state.read_pool)
            .await?;
    if !contributes {
        return Err(AppError::not_found("no such contributor"));
    }
    contributor_contributions(&state, id, false).await
}

/// A contributing anonymous worker's breakdown, by the pseudonym the
/// contributor list shows (`anon_id`): never by its UUID, which is its
/// credential and which no public route takes or gives.
async fn anon_contributions(
    State(state): State<AppState>,
    Path(anon_id): Path<String>,
) -> AppResult<Json<ContributionsByType>> {
    let Some(uuid) = resolve_pseudonym(&state, &anon_id).await? else {
        return Err(AppError::not_found("no such contributor"));
    };
    contributor_contributions(&state, uuid, true).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    /// A-PUBLIC-3c: a contributor's claim range names nothing a partial index
    /// on completed claims could be proven from -- given `state = 'completed'`,
    /// the planner walked the fleet's completions for a heavy contributor
    /// (6.2 s) -- and a name that is two identities is two pages, merged,
    /// never one sort over both identities' claims.
    #[test]
    fn a_contributors_page_is_read_through_their_own_index() {
        let both = WorkerFilter { user_id: Some(Uuid::nil()), anon_uuid: Some(Uuid::nil()) };
        let ranges = filtered_claims(&both);
        assert_eq!(ranges.len(), 2);
        for range in &ranges {
            assert!(!range.contains("state"), "{range}");
            assert!(range.contains("c.job_id = $1") && range.contains("completed_at IS NOT NULL"));
        }
        let one = WorkerFilter { user_id: Some(Uuid::nil()), anon_uuid: None };
        assert_eq!(filtered_claims(&one).len(), 1);

        // The tie at the cursor's time is broken by a negation, not a row
        // comparison the planner would estimate from its time column again.
        for page in ranges.iter().flat_map(|c| [opening_rack_page(c), game_page(c)]) {
            assert!(!page.contains(") < ($4"), "{page}");
            assert!(page.contains("NOT (cl.completed_at = $4 AND"), "{page}");
        }
        let merged = merged_pages(ranges.into_iter(), "at DESC, id DESC");
        assert_eq!(merged.matches("LIMIT $6").count(), 1, "the merge's own; each page brings one");
        assert!(merged.contains(") UNION ALL ("), "{merged}");
        assert_eq!(merged_pages(std::iter::once("SELECT 1".to_string()), "x"), "(SELECT 1)");
    }

    /// A-PUBLIC-7a: every job type has its own figures, present at 0 when
    /// nothing was done for it, and rows of one type add up.
    #[test]
    fn contributions_are_summed_into_their_own_type() {
        let zero = serde_json::json!({ "movegens": 0, "compute_seconds": 0.0, "tasks": 0 });
        assert_eq!(
            serde_json::to_value(ContributionsByType::from_rows([])).unwrap(),
            serde_json::json!({ "opening_rack": zero, "games": zero, "game_pairs": zero, "leave_generation": zero })
        );
        let rows = [
            (JobType::GamePairs, 5, 1500, 1),
            (JobType::LeaveGeneration, 7, 2000, 2),
            (JobType::GamePairs, 11, 250, 3),
            (JobType::OpeningRack, 13, 0, 4),
            (JobType::Games, 17, 1000, 5),
        ];
        let share = |movegens, compute_seconds, tasks| Contribution { movegens, compute_seconds, tasks };
        assert_eq!(
            ContributionsByType::from_rows(rows),
            ContributionsByType {
                opening_rack: share(13, 0.0, 4),
                games: share(17, 1.0, 5),
                game_pairs: share(16, 1.75, 4),
                leave_generation: share(7, 2.0, 2),
            }
        );
    }

    /// A-PUBLIC-6b: past the cap a stream is a 503 with `Retry-After`, and a
    /// place comes back when a stream ends.
    #[test]
    fn a_stream_past_the_cap_is_told_to_come_back() {
        let streams = tokio::sync::Semaphore::new(1);
        let by_address = StreamsByAddress::default();
        let held = stream_permit(&streams, &by_address, ip("192.0.2.1"), 8)
            .expect("the first stream has a place");
        let refused = stream_permit(&streams, &by_address, ip("192.0.2.2"), 8)
            .expect_err("the second has none");
        assert_eq!(refused.status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(refused.retry_after, Some(30));
        drop(held);
        assert!(
            stream_permit(&streams, &by_address, ip("192.0.2.2"), 8).is_ok(),
            "an ended stream gives its place back"
        );
    }

    /// A-PUBLIC-6c: one address cannot take every place. Past its share it is
    /// refused while another address still gets one, a refusal holds nothing,
    /// and an address with no streams left is forgotten.
    #[test]
    fn one_address_cannot_hold_every_stream() {
        let streams = tokio::sync::Semaphore::new(10);
        let by_address = StreamsByAddress::default();
        let greedy = ip("198.51.100.7");
        let held: Vec<_> = (0..3)
            .map(|_| stream_permit(&streams, &by_address, greedy, 3).expect("within its share"))
            .collect();
        let refused = stream_permit(&streams, &by_address, greedy, 3).expect_err("past its share");
        assert_eq!(refused.status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(streams.available_permits(), 7, "the refusal took no global place");
        assert!(stream_permit(&streams, &by_address, ip("203.0.113.9"), 3).is_ok());

        // A global refusal gives the address's place back as well.
        let tight = tokio::sync::Semaphore::new(0);
        assert!(stream_permit(&tight, &by_address, ip("203.0.113.10"), 3).is_err());
        drop(held);
        assert!(by_address.0.lock().unwrap().is_empty(), "{:?}", by_address.0.lock().unwrap());
    }
}
