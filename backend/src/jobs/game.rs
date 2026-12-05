use super::dispatch::JobTemplate;
use super::handler::*;
use super::JobData;
use crate::error::{AppError, AppResult};
use crate::models::job::GameConfig;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

pub struct GameHandler;

/// Counts a worker reports must be internally consistent before they are
/// stored; the DB has the same constraint, but a 400 is a better answer than a
/// constraint violation.
/// Validates captured positions against the batch that produced them and
/// converts them for storage.
///
/// `games_in_batch` bounds `game_index`: a submission is otherwise unbounded
/// input written straight into the largest table in the schema, and the batch
/// size is the only thing that legitimately constrains it.
pub(super) fn validate_positions(
    positions: Vec<CapturedPosition>,
    games_in_batch: i32,
) -> AppResult<Vec<PositionAnalysis>> {
    // A game cannot plausibly run this long; the bound exists so a malformed
    // turn number cannot masquerade as a valid one.
    const MAX_TURNS_PER_GAME: i16 = 400;

    let mut out = Vec::with_capacity(positions.len());
    // One position a turn of a game: a second was stored as neither (the row
    // kept the first's position, the moves matched back to the last's).
    let mut seen = std::collections::HashSet::with_capacity(positions.len());
    for position in positions {
        if !seen.insert((position.game_index, position.turn_number)) {
            return Err(AppError::bad_request(format!(
                "two captured positions for turn {} of game {}",
                position.turn_number, position.game_index
            )));
        }
        if position.game_index < 0 || position.game_index as i32 >= games_in_batch {
            return Err(AppError::bad_request(format!(
                "captured position names game {} but the batch has {games_in_batch}",
                position.game_index
            )));
        }
        if position.player != 1 && position.player != 2 {
            return Err(AppError::bad_request(format!(
                "captured position names player {}; a position is player 1's or player 2's",
                position.player
            )));
        }
        if position.turn_number < 0 || position.turn_number > MAX_TURNS_PER_GAME {
            return Err(AppError::bad_request(format!(
                "captured position has an implausible turn number {}",
                position.turn_number
            )));
        }
        if position.moves.is_empty() {
            return Err(AppError::bad_request(
                "a captured position must carry at least one ranked move",
            ));
        }
        super::plausibility::check_rack(&position.rack, "captured position")?;
        super::plausibility::check_position_text(
            &position.position,
            position.previous_move.as_deref(),
            position.previous_move_score,
            "captured position",
        )?;
        super::plausibility::check_played_move(
            &position.played_move,
            position.played_move_score,
            "captured position",
        )?;
        super::plausibility::check_moves(
            &position.moves,
            Some(position.num_moves),
            "captured position",
        )?;
        let analysis = Analysis::parse(&position.analysis).ok_or_else(|| {
            AppError::bad_request(format!(
                "captured position has an unknown analysis {:?}",
                position.analysis
            ))
        })?;
        super::plausibility::check_analysis(analysis, &position.moves, "captured position")?;
        if let Some(inference) = &position.inference {
            super::plausibility::check_inference(
                inference,
                analysis,
                position.turn_number,
                position.previous_move.is_some(),
                "captured position",
            )?;
        }
        out.push(PositionAnalysis {
            analysis,
            rack: position.rack,
            position: Some(position.position),
            game_index: Some(position.game_index),
            turn_number: Some(position.turn_number),
            player: Some(position.player),
            previous_move: position.previous_move,
            previous_move_score: position.previous_move_score,
            played_move: Some(position.played_move),
            played_move_score: Some(position.played_move_score),
            num_moves: position.num_moves,
            moves: position.moves,
            inference: position.inference,
        });
    }
    Ok(out)
}

pub(super) fn validate_aggregate(aggregate: &GameAggregate, field: &str) -> AppResult<()> {
    if !aggregate.is_consistent() {
        return Err(AppError::bad_request(format!(
            "{field}: wins + losses + ties must equal games, and all must be non-negative"
        )));
    }
    Ok(())
}

impl JobHandler for GameHandler {
    type Request = GameRequest;
    type Response = GameResultsResponse;
    type Record = GameResultsRecord;



    async fn load_request(
        conn: &mut PgConnection,
        template: &JobTemplate,
        task_id: Uuid,
    ) -> AppResult<Self::Request> {
        super::load_game_request(conn, template, task_id).await
    }

    fn process_response(response: Self::Response) -> AppResult<Self::Record> {
        validate_aggregate(&response.all_games, "all_games")?;
        super::plausibility::check_game_aggregate(&response.all_games, "all_games")?;
        if response.all_games.games == 0 {
            return Err(AppError::bad_request("a games result must contain at least one game"));
        }
        // A plain `games` job does not play pairs, so there is no divergent
        // subset to report; ignore it rather than storing something meaningless.
        let positions = validate_positions(response.positions, response.all_games.games)?;
        Ok(GameResultsRecord {
            all_games: response.all_games,
            pentanomial: None,
            divergent_games: None,
            positions,
        })
    }

    async fn insert_record(
        conn: &mut PgConnection,
        template: &JobTemplate,
        task_id: Uuid,
        claim_id: Uuid,
        record: &Self::Record,
    ) -> AppResult<()> {
        super::insert_game_results(conn, template, task_id, claim_id, record).await
    }
}

/// On-demand task creation for a `games` job.
///
/// Consecutive tasks' seeds are spaced `games_per_batch` apart, one task per
/// seed. MAGPIE does not play seeds S..S+N-1 for a batch starting at S: it
/// seeds a xoshiro stream with S and draws each game's seed from it, so a task's
/// games are fixed by S alone, and two tasks' games are distinct streams
/// whatever the spacing; the spacing only keeps the task seeds unique and
/// ordered. Two workers racing here both compute the same next seed; the
/// `(job_id, seed)` unique index makes one of them lose, and the loser retries.
///
/// The players come from the job's template rather than a read per claim: the
/// one read here is the seed cursor.
pub async fn next_request(
    conn: &mut PgConnection,
    job_id: Uuid,
    config: &GameConfig,
    job_data: &JobData,
    player1: &PlayerSpec,
    player2: &PlayerSpec,
) -> AppResult<Option<(i64, GameRequest)>> {
    let next_seed = sqlx::query_scalar::<_, Option<i64>>(
        "SELECT MAX(seed) FROM tasks WHERE job_id = $1",
    )
    .bind(job_id)
    .fetch_one(&mut *conn)
    .await?
    .map(|max| max + config.games_per_batch as i64)
    .unwrap_or(1);

    if past_the_cap(next_seed, config.max_games) {
        return Ok(None);
    }

    Ok(Some((
        next_seed,
        GameRequest {
            variant: job_data.variant.clone(),
            letter_distribution: job_data.letterdist_name.clone(),
            board_layout: job_data.layout_name.clone(),
            seed: next_seed as u64,
            num_games: config.games_per_batch,
            capture_positions: config.capture_positions,
            capture_first_divergence: false,
            bingo_bonus: job_data.bingo_bonus,
            sim_cutoff: job_data.sim_cutoff,
            threading_mode: config.threading_mode.clone(),
            autoplay_static_bag: config.autoplay_static_bag,
            player1: player1.clone(),
            player2: player2.clone(),
        },
    )))
}

/// Whether a batch starting at `next_seed` would begin past the job's hard cap.
///
/// Seeds start at 1 and tile the space a batch at a time, so `next_seed - 1`
/// units have already been handed out. Once that reaches the cap, every unit
/// the stopping rule can count is out: the job finishes as those results land,
/// and a task generated beyond it was work the fleet did for nothing -- as many
/// batches as there were workers asking before the debounced finish check next
/// ran. A task whose claim lapses is still re-dispatched, since its units are
/// ones the cap counts.
pub(super) fn past_the_cap(next_seed: i64, max_units: i32) -> bool {
    // `next_seed - 1` units are out; the cap is reached once that meets it.
    next_seed > i64::from(max_units)
}

pub(super) async fn load_game_request_row(
    conn: &mut PgConnection,
    task_id: Uuid,
) -> AppResult<sqlx::postgres::PgRow> {
    Ok(sqlx::query(
        "SELECT variant, letter_distribution, board_layout, seed, num_games,
                player1_config_id, player2_config_id, capture_positions,
                capture_first_divergence
         FROM game_requests WHERE task_id = $1",
    )
    .bind(task_id)
    .fetch_one(conn)
    .await?)
}

pub(super) fn seed_from_row(row: &sqlx::postgres::PgRow) -> u64 {
    row.get::<i64, _>("seed") as u64
}

#[cfg(test)]
mod tests {
    use super::past_the_cap;

    /// Two captured positions for one turn of one game are refused: stored,
    /// the row kept the first's position and the moves the last's.
    #[test]
    fn one_captured_position_a_turn() {
        let position = |turn: i16| -> crate::jobs::handler::CapturedPosition {
            serde_json::from_value(serde_json::json!({
                "game_index": 0, "turn_number": turn, "player": 1, "played_move": "8D PLAYED", "played_move_score": 10, "rack": "AEINRST",
                "position": "15/15/15/15/15/15/15/15/15/15/15/15/15/15/15 AEINRST/ 0/0 0",
                "num_moves": 1, "analysis": "static",
                "moves": [{ "move": "8D RETAINS", "score": 70, "equity": 70.0 }]
            }))
            .unwrap()
        };
        assert!(super::validate_positions(vec![position(0), position(1)], 1).is_ok());
        let err = super::validate_positions(vec![position(0), position(0)], 1).unwrap_err();
        assert!(err.message.contains("two captured positions"), "{}", err.message);
    }

    #[test]
    fn dispatch_stops_once_every_unit_up_to_the_cap_is_out() {
        // A batch of 2 against a cap of 5: seeds 1, 3 and 5 cover six units,
        // and a fourth task would start past the cap.
        assert!(!past_the_cap(1, 5));
        assert!(!past_the_cap(5, 5));
        assert!(past_the_cap(7, 5));
        // Exactly on the cap.
        assert!(past_the_cap(3, 2));
        assert!(!past_the_cap(2, 2));
    }
}
