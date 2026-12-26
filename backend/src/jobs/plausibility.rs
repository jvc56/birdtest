//! Domain plausibility checks on worker submissions.
//!
//! Every rule here rejects something **impossible** rather than something
//! unusual: a standard deviation below zero, a play scoring negative points, a
//! rack with more tiles than a rack has, a batch reporting more games than the
//! task dispatched. That is the whole design constraint, and it is what makes
//! these safe to enforce at submission time — an honest worker cannot trip
//! them, so there is no false-positive rate to trade against.
//!
//! This is deliberately **not** the population-comparison anomaly detection
//! (a per-worker chi-square residual) that fishtest uses, where a flagged
//! worker is one an admin reviews rather than a result rejected. birdtest has
//! no ground truth to compare a worker against. Workers are handed *different*
//! seeds, so no two workers ever play the same games, and the only
//! cross-worker statistic available is the win rate — which is exactly what
//! the match test is measuring. A test on it cannot separate "this worker is
//! broken" from "these seeds favoured player 2", so as a check on submissions
//! it would reject honest contributors at its own alpha rate while missing an
//! attacker biasing results by a percent. See PLAN.md, "Worker Integrity".
//!
//! What is caught here instead is the failure that actually happens in
//! practice: a **broken client**. Those do not produce subtly shifted
//! distributions, they produce garbage — NaN out of an uninitialised buffer, a
//! count that cannot correspond to any game, a truncated batch reported as
//! complete.

use super::handler::{
    Analysis, GameAggregate, InferenceSummary, MoveEntry, PlayerSpec, PlyStats, PositionAnalysis,
    RackOccurrence,
};
use super::leave_gen::RACK_SIZE;
use crate::error::{AppError, AppResult};

/// Generous absolute bounds on a per-batch mean score. A word game cannot
/// average a negative score or a four-figure one; these are set far outside
/// any real result rather than at the edge of one, because the job here is to
/// catch garbage, not to police unusual play.
const MIN_SCORE_MEAN: f64 = -100.0;
const MAX_SCORE_MEAN: f64 = 3000.0;

/// Far above any play on any board MAGPIE ships. The theoretical maximum on
/// the 15x15 board is a little over 1,700 points, but the 21x21 one
/// (`standard21`) has quadruple-word corners with two triple-word squares
/// between them on each edge -- an edge-long word is worth 144 times its
/// tiles -- so a cap near 2,000 is not safe there, and a false positive would
/// refuse the same seeded task on every retry. (Job creation now refuses any
/// board but 15x15, which is all the fleet's MAGPIE builds play; the bound
/// stays wide for a build that plays the other.) A play cannot score negative
/// points, and a pass or exchange scores exactly zero.
const MAX_MOVE_SCORE: i32 = 100_000;

/// The longest play MAGPIE could write (a 21-tile word with multi-letter
/// tiles, its coordinate, an exchange's tiles) is well under this; a play
/// string past it is not a play (a 100 KB `previous_move` was stored, the
/// audit's pass 21).
const MAX_PLAY_CHARS: usize = 256;
/// A position in CGP: a 21x21 board row by row, the racks, the scores, the
/// options -- under a kilobyte.
const MAX_POSITION_CHARS: usize = 4096;
/// The letters inside one bracketed tile: `[CH]`, `[L·L]`. A 500 KB
/// "tile" counted as one and was stored (pass 21).
const MAX_TILE_CHARS: usize = 8;

/// Equity is a score-scale quantity, so it lives in the same order of
/// magnitude as a score plus a leave adjustment.
const MAX_ABS_EQUITY: f64 = 200_000.0;

/// A leave-generation rack's mean is the mean equity of the best play made from
/// that full rack — score plus leave — so a 21x21 board raises it too. It keeps
/// the bound move equities had before they were widened for that board: the
/// shipped lexicons stop at 15 letters, which caps a play at ×36 (a quadruple
/// and two triples), low thousands at most, and a rack's mean is at most its
/// best play; only a 21-letter edge word reaches ×144.
const MAX_ABS_RACK_MEAN: f64 = 5_000.0;

fn finite(value: f64, field: &str) -> AppResult<()> {
    if !value.is_finite() {
        return Err(AppError::bad_request(format!(
            "{field} is not a finite number ({value}) — the client sent uninitialised or \
             corrupted data"
        )));
    }
    Ok(())
}

/// Score moments on a game aggregate.
///
/// The standard-deviation rule is the sharpest one: a negative standard
/// deviation is not an unlikely sample, it is arithmetically impossible, so
/// seeing one means the number did not come from a variance calculation at all.
pub fn check_game_aggregate(aggregate: &GameAggregate, field: &str) -> AppResult<()> {
    for (value, name) in [
        (aggregate.p1_score_mean, "p1_score_mean"),
        (aggregate.p1_score_sd, "p1_score_sd"),
        (aggregate.p2_score_mean, "p2_score_mean"),
        (aggregate.p2_score_sd, "p2_score_sd"),
    ] {
        finite(value, &format!("{field}.{name}"))?;
    }

    if aggregate.p1_score_sd < 0.0 || aggregate.p2_score_sd < 0.0 {
        return Err(AppError::bad_request(format!(
            "{field}: a standard deviation cannot be negative"
        )));
    }

    for (mean, name) in
        [(aggregate.p1_score_mean, "p1_score_mean"), (aggregate.p2_score_mean, "p2_score_mean")]
    {
        if !(MIN_SCORE_MEAN..=MAX_SCORE_MEAN).contains(&mean) {
            return Err(AppError::bad_request(format!(
                "{field}.{name} is {mean}, outside anything a word game can produce"
            )));
        }
    }
    Ok(())
}

/// How many tiles a rack spelled the way MAGPIE spells one holds, or `None`
/// if the spelling is malformed.
///
/// A tile is one character, except that a letter whose name is more than one
/// character is written in brackets (`ld_ml_to_hl`): Catalan's `[L·L]`,
/// `[NY]` and `[QU]` are one tile each. Counted as characters, a full Catalan
/// rack holding one was ten or eleven "tiles", and every captured position of
/// a Catalan games job was refused.
pub fn rack_tiles(rack: &str) -> Option<usize> {
    let mut tiles = 0;
    let mut chars = rack.chars();
    while let Some(c) = chars.next() {
        match c {
            '[' => {
                let mut letter_chars = 0;
                loop {
                    match chars.next()? {
                        ']' => break,
                        '[' => return None,
                        _ => letter_chars += 1,
                    }
                }
                if letter_chars == 0 || letter_chars > MAX_TILE_CHARS {
                    return None;
                }
            }
            ']' => return None,
            _ => {}
        }
        tiles += 1;
    }
    Some(tiles)
}

/// A rack as the worker spelled it. Blanks are conventionally `?`, so this
/// counts tiles rather than validating the alphabet — the letter
/// distribution is what decides which letters exist, and that check belongs
/// with the distribution, not here.
pub fn check_rack(rack: &str, context: &str) -> AppResult<()> {
    let tiles = rack_tiles(rack).ok_or_else(|| {
        AppError::bad_request(format!(
            "{context}: rack {rack:?} has a malformed bracketed tile (unclosed, stray, nested, empty or over {MAX_TILE_CHARS} characters)"
        ))
    })?;
    if tiles == 0 {
        return Err(AppError::bad_request(format!("{context}: empty rack")));
    }
    if tiles > RACK_SIZE {
        return Err(AppError::bad_request(format!(
            "{context}: rack {rack:?} has {tiles} tiles, more than a rack holds"
        )));
    }
    Ok(())
}

/// The most inferred leaves a position keeps (MAGPIE's
/// `AUTOPLAY_CAPTURED_INFERENCE_LEAVES`).
pub const MAX_INFERRED_LEAVES: usize = 10;
/// How far over 1 an inference's listed shares may sum. MAGPIE writes each to
/// six decimals, so up to 5e-7 too high, and ten of them 5e-6: a list of every
/// leave found often does sum to just over 1. This is twice that.
const SHARE_ROUNDING: f64 = 1e-5;

/// What a position says was inferred of the opponent's leave: only for a
/// simulated position with a previous move to infer from (MAGPIE infers for a
/// simulation, from the opponent's last move); at most ten leaves, likeliest
/// first, none drawn more often than all of them together, each a leave --
/// at most a rack less the tile played -- and no more of them listed than
/// were found; figures that are figures.
///
/// The likeliest is the most drawn, unless the inference weighed racks by
/// temperature: MAGPIE then orders the leaves by each one's part of the total
/// likelihood and says it (`share`, on every leave), and the draws, still raw
/// counts, come in any order.
pub fn check_inference(
    inference: &InferenceSummary,
    analysis: Analysis,
    turn_number: i16,
    has_previous_move: bool,
    context: &str,
) -> AppResult<()> {
    let refuse = |why: String| Err(AppError::bad_request(format!("{context}: {why}")));
    if analysis != Analysis::Sim {
        return refuse(format!("an inference comes with a simulation, not a {} analysis", analysis.as_str()));
    }
    if turn_number == 0 || !has_previous_move {
        return refuse("an inference needs the opponent's previous move to infer from".into());
    }
    if inference.leaves.len() > MAX_INFERRED_LEAVES {
        return refuse(format!(
            "an inference lists at most {MAX_INFERRED_LEAVES} leaves, not {}",
            inference.leaves.len()
        ));
    }
    if inference.num_leaves < inference.leaves.len() as i64 || inference.total_draws < 0 {
        return refuse(format!(
            "an inference that found {} leaves in {} draws cannot list {}",
            inference.num_leaves,
            inference.total_draws,
            inference.leaves.len()
        ));
    }
    if !inference.average_equity.is_finite() || inference.average_equity.abs() > MAX_ABS_EQUITY {
        return refuse(format!("an inferred average equity of {} is not one", inference.average_equity));
    }
    let mut previous = i64::MAX;
    let by_share = inference.leaves.first().is_some_and(|leave| leave.share.is_some());
    let (mut previous_share, mut total_share) = (1.0, 0.0);
    for leave in &inference.leaves {
        let tiles = rack_tiles(&leave.leave);
        if tiles.is_none_or(|tiles| tiles >= RACK_SIZE) {
            return refuse(format!("{:?} is not a leave", leave.leave));
        }
        if leave.draws < 1
            || leave.draws > inference.total_draws
            || (!by_share && leave.draws > previous)
        {
            return refuse(format!(
                "inferred leave {:?} drawn {} times, out of order or out of {} draws",
                leave.leave, leave.draws, inference.total_draws
            ));
        }
        if leave.share.is_some() != by_share {
            return refuse(format!(
                "inferred leave {:?} {} share of the likelihood, unlike the first",
                leave.leave,
                if by_share { "states no" } else { "states a" }
            ));
        }
        if let Some(share) = leave.share {
            if !(0.0..=1.0).contains(&share) {
                return refuse(format!("inferred leave {:?} has a share of {share}, not from 0 to 1", leave.leave));
            }
            total_share += share;
            if share > previous_share || total_share > 1.0 + SHARE_ROUNDING {
                return refuse(format!(
                    "inferred leave {:?} has a share of {share}, out of order or more than is left",
                    leave.leave
                ));
            }
            previous_share = share;
        }
        if !leave.equity.is_finite() || leave.equity.abs() > MAX_ABS_EQUITY {
            return refuse(format!("inferred leave {:?} has an equity of {}", leave.leave, leave.equity));
        }
        previous = leave.draws;
    }
    Ok(())
}

/// A play as written: bounded in length.
pub fn check_play_text(play: &str, context: &str) -> AppResult<()> {
    if play.chars().count() > MAX_PLAY_CHARS {
        return Err(AppError::bad_request(format!(
            "{context}: a play of more than {MAX_PLAY_CHARS} characters is not a play"
        )));
    }
    Ok(())
}

/// A captured position's own fields: its CGP bounded in length, the play that
/// led to it bounded too, and that play's score a score.
pub fn check_position_text(
    position: &str,
    previous_move: Option<&str>,
    previous_move_score: Option<i32>,
    context: &str,
) -> AppResult<()> {
    if position.chars().count() > MAX_POSITION_CHARS {
        return Err(AppError::bad_request(format!(
            "{context}: a position of more than {MAX_POSITION_CHARS} characters is not a position"
        )));
    }
    if let Some(play) = previous_move {
        check_play_text(play, context)?;
    }
    if let Some(score) = previous_move_score {
        if !(0..=MAX_MOVE_SCORE).contains(&score) {
            return Err(AppError::bad_request(format!(
                "{context}: the previous play scores {score}, which no play can score"
            )));
        }
    }
    Ok(())
}

/// The move played from a captured position, bounded as any play is, and a
/// score a play can score. Not required to be among the position's ranked
/// moves: a simmer can pick a play ranked lower by equity, and only the top
/// `num_plays_recorded` are kept.
pub fn check_played_move(play: &str, score: i32, context: &str) -> AppResult<()> {
    if play.trim().is_empty() {
        return Err(AppError::bad_request(format!("{context}: no play made from it is stated")));
    }
    check_play_text(play, context)?;
    if !(0..=MAX_MOVE_SCORE).contains(&score) {
        return Err(AppError::bad_request(format!(
            "{context}: the play made from it scores {score}, which no play can score"
        )));
    }
    Ok(())
}

/// A result's JSON text holds no NUL character. Postgres refuses one in a
/// string, and the insert failed as a `500` -- which MAGPIE retries until it
/// gives up, leaving the claim open (the audit's pass 21). JSON can carry one
/// only escaped, as `\u0000` after an odd run of backslashes.
pub fn refuse_nul(json: &str) -> AppResult<()> {
    let bytes = json.as_bytes();
    let mut from = 0;
    while let Some(at) = json[from..].find("u0000").map(|i| from + i) {
        let backslashes = bytes[..at].iter().rev().take_while(|b| **b == b'\\').count();
        if backslashes % 2 == 1 {
            return Err(AppError::bad_request(
                "a string in the result holds a NUL character, which cannot be stored",
            ));
        }
        from = at + 5;
    }
    Ok(())
}

/// One ranked move.
///
/// `num_moves` is what the worker says it ranked *before* truncating to the
/// job's reporting cap, so it can legitimately be far larger than the list
/// sent — but never smaller than it, which would mean the worker reported
/// more moves than it claims to have generated.
pub fn check_moves(moves: &[MoveEntry], num_moves: Option<i32>, context: &str) -> AppResult<()> {
    if let Some(num_moves) = num_moves {
        // Negative first: cast to usize it is enormous, and passed.
        if num_moves < 0 || (num_moves as usize) < moves.len() {
            return Err(AppError::bad_request(format!(
                "{context}: reported {} moves but claims only {num_moves} were generated",
                moves.len()
            )));
        }
    }

    for entry in moves {
        check_play_text(&entry.play, context)?;
        if entry.score < 0 || entry.score > MAX_MOVE_SCORE {
            return Err(AppError::bad_request(format!(
                "{context}: play {:?} scores {}, which no play can score",
                entry.play, entry.score
            )));
        }
        finite(entry.equity, &format!("{context}: equity of {:?}", entry.play))?;
        if entry.equity.abs() > MAX_ABS_EQUITY {
            return Err(AppError::bad_request(format!(
                "{context}: play {:?} has an implausible equity {}",
                entry.play, entry.equity
            )));
        }
        if entry.iterations.is_some_and(|n| n < 0) {
            return Err(AppError::bad_request(format!(
                "{context}: play {:?} was simulated a negative number of times",
                entry.play
            )));
        }
        // Both are probabilities MAGPIE reports on a 0-100 and 0-1 scale
        // respectively; the shared rule is that a probability is bounded.
        if let Some(win_percentage) = entry.win_percentage {
            finite(win_percentage, &format!("{context}: win_percentage"))?;
            if !(0.0..=100.0).contains(&win_percentage) {
                return Err(AppError::bad_request(format!(
                    "{context}: win percentage {win_percentage} is not a percentage"
                )));
            }
        }
        if let Some(blended) = entry.blended_utility {
            finite(blended, &format!("{context}: blended_utility"))?;
            if !(0.0..=1.0).contains(&blended) {
                return Err(AppError::bad_request(format!(
                    "{context}: blended utility {blended} is outside [0, 1]"
                )));
            }
        }
        check_plies(&entry.plies, &format!("{context}: play {:?}", entry.play))?;
    }
    Ok(())
}

/// The deepest an endgame solve ranks its move at (MAGPIE's
/// `MAX_VARIANT_LENGTH`, which bounds `endgame_plies`).
const MAX_ENDGAME_FIDELITY_PLIES: i16 = 25;

/// The deepest a pre-endgame solve ranks a move at: `PEG_EXHAUSTIVE_PLIES`,
/// the depth of MAGPIE's exhaustive mode -- a schedule of one stage keeping
/// `i32::MAX` plays, which job creation accepts. Any other schedule ranks its
/// stage `s` (from 1) at `s + 1` plies, so at most `MAGPIE_MAX_PEG_STAGES + 1`.
const MAX_PEG_FIDELITY_PLIES: i16 = 40;

/// The deepest a pre-endgame solve with this schedule ranks a move at
/// (`peg.c`'s `stage_fidelity`): `MAX_PEG_FIDELITY_PLIES` for the exhaustive
/// one-stage `[i32::MAX]`, else one more than the number of stages. A
/// schedule the player does not state is given the widest, so the rule can
/// only refuse what no schedule produces.
fn deepest_peg_fidelity(stage_top_k: Option<&[i32]>) -> i32 {
    match stage_top_k {
        Some([i32::MAX]) | None => i32::from(MAX_PEG_FIDELITY_PLIES),
        Some(stages) => stages.len() as i32 + 1,
    }
}

/// What a position's moves carry, against how it was analysed.
///
/// A static or simulated analysis carries no solver statistics; a pre-endgame
/// solve's moves each carry a win percentage, a projected spread and the depth
/// they were ranked at; an endgame solve reports the one move its solve chose,
/// with its spread and depth and no win percentage. Only a simulation's moves
/// carry iterations or per-ply statistics: MAGPIE writes 0 iterations and no
/// plies for a move it did not simulate, static or solved. Anything else is
/// not what MAGPIE writes, and stored, it would read as an analysis that never
/// ran.
pub fn check_analysis(analysis: Analysis, moves: &[MoveEntry], context: &str) -> AppResult<()> {
    let solved = matches!(analysis, Analysis::Peg | Analysis::Endgame);
    if analysis == Analysis::Endgame && moves.len() != 1 {
        return Err(AppError::bad_request(format!(
            "{context}: an endgame analysis reports the one move its solve chose, not {}",
            moves.len()
        )));
    }
    for entry in moves {
        if analysis != Analysis::Sim
            && (entry.iterations.is_some_and(|n| n > 0) || !entry.plies.is_empty())
        {
            return Err(AppError::bad_request(format!(
                "{context}: a {} analysis of {:?} carries a simulation's iterations or plies",
                analysis.as_str(),
                entry.play
            )));
        }
        let has_solver_stats = entry.mean_spread.is_some() || entry.fidelity_plies.is_some();
        if !solved && has_solver_stats {
            return Err(AppError::bad_request(format!(
                "{context}: a {} analysis of {:?} carries a solver's spread or depth",
                analysis.as_str(),
                entry.play
            )));
        }
        if solved {
            // A pre-endgame may leave the spread out: PlayChooser ranks the
            // plays its last stage did not reach on who wins alone, which
            // projects none. (Whose may, `check_analyses_against_players` says.)
            let needs = |field: &str| {
                AppError::bad_request(format!(
                    "{context}: a {} analysis of {:?} needs its {field}",
                    analysis.as_str(),
                    entry.play
                ))
            };
            let fidelity = entry.fidelity_plies.ok_or_else(|| needs("fidelity_plies"))?;
            if let Some(spread) = entry.mean_spread {
                finite(spread, &format!("{context}: mean_spread of {:?}", entry.play))?;
                if spread.abs() > MAX_ABS_EQUITY {
                    return Err(AppError::bad_request(format!(
                        "{context}: play {:?} has an implausible spread {spread}",
                        entry.play
                    )));
                }
            } else if analysis != Analysis::Peg {
                return Err(needs("mean_spread"));
            }
            let deepest = match analysis {
                Analysis::Peg => MAX_PEG_FIDELITY_PLIES,
                _ => MAX_ENDGAME_FIDELITY_PLIES,
            };
            if !(0..=deepest).contains(&fidelity) {
                return Err(AppError::bad_request(format!(
                    "{context}: play {:?} was ranked at an implausible depth {fidelity}",
                    entry.play
                )));
            }
        }
        match analysis {
            Analysis::Peg if entry.win_percentage.is_none() => {
                return Err(AppError::bad_request(format!(
                    "{context}: a pre-endgame analysis of {:?} needs its win_percentage",
                    entry.play
                )));
            }
            Analysis::Endgame | Analysis::Static
                if entry.win_percentage.is_some() || entry.blended_utility.is_some() =>
            {
                return Err(AppError::bad_request(format!(
                    "{context}: a {} analysis of {:?} carries a simulation's statistics",
                    analysis.as_str(),
                    entry.play
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

/// A task's analyses against the players it was dispatched with: each one a
/// player of the task could have run.
///
/// MAGPIE decides each turn from the mover's own settings (its
/// `autoplay.c`): a solve when it has `endgame_plies` and the bag is empty
/// (an endgame) or within its `peg_max_bag` (a pre-endgame), else a
/// simulation when it has `num_plies`, else the static ranking; and an
/// inference only before a simulation, and only with `use_inference`. An
/// endgame solve searches no deeper than the `endgame_plies` it was given,
/// and a pre-endgame ranks no deeper than its `peg_stage_top_k` schedule
/// reaches (`deepest_peg_fidelity`). A PlayChooser player (`play_chooser`)
/// has none of these settings and chooses among all four itself, its depths
/// and schedule with them, so only what no MAGPIE could run is refused of one
/// (`check_analysis`).
/// A captured position names the player who moved from it, and is checked
/// against that player alone; an opening rack has one player. The rule is
/// what the mover could not have run is impossible, which is the bar every
/// rule here meets. The other way round is not: a simming player's turn can
/// be static (a simulation with nothing to rank), and a solving one's is
/// whatever its bag decides.
///
/// Iterations against `max_iterations` are deliberately not checked: an
/// empty-bag simulation's sample limit is its number of plays, not the
/// config's, so the bound would not hold.
pub fn check_analyses_against_players(
    positions: &[PositionAnalysis],
    players: &[&PlayerSpec],
    context: &str,
) -> AppResult<()> {
    let refuse = |position: &PositionAnalysis, why: &str| {
        let at = match (position.game_index, position.turn_number) {
            (Some(game), Some(turn)) => format!("game {game}, turn {turn}"),
            _ => format!("rack {:?}", position.rack),
        };
        Err(AppError::bad_request(format!("{context} ({at}): {why}")))
    };
    for position in positions {
        // The player who moved: player 1 or 2 of the task, as the position
        // names it. A seat the task has no player for is a broken client.
        let movers: Vec<&PlayerSpec> = match position.player {
            Some(seat) => match usize::try_from(seat).ok().and_then(|s| s.checked_sub(1)) {
                Some(index) if index < players.len() => vec![players[index]],
                _ => return refuse(position, &format!("player {seat}, and the task has no such player")),
            },
            None => players.to_vec(),
        };
        if movers.iter().any(|p| p.play_chooser.is_some()) {
            continue;
        }
        let simulates = movers.iter().any(|p| p.num_plies > 0);
        // Sent as null for a static player; a simmer states it. Read as
        // "might" unless it says no.
        let infers = movers.iter().any(|p| p.num_plies > 0 && p.use_inference != Some(false));
        let deepest_endgame = movers.iter().map(|p| p.endgame_plies).filter(|&d| d > 0).max();
        let deepest_peg = movers
            .iter()
            .filter(|p| p.endgame_plies > 0 && p.peg_max_bag > 0)
            .map(|p| deepest_peg_fidelity(p.peg_stage_top_k.as_deref()))
            .max();
        match position.analysis {
            Analysis::Static => {}
            Analysis::Sim if !simulates => {
                return refuse(position, "a simulation, and no player of this task simulates");
            }
            Analysis::Sim => {}
            Analysis::Peg => {
                let Some(deepest) = deepest_peg else {
                    return refuse(position, "a pre-endgame solve, and no player of this task runs one");
                };
                if position.moves.iter().any(|m| m.mean_spread.is_none()) {
                    return refuse(position, "a pre-endgame play without its mean_spread");
                }
                if position.moves.iter().any(|m| m.fidelity_plies.is_some_and(|d| i32::from(d) > deepest)) {
                    return refuse(
                        position,
                        &format!(
                            "a pre-endgame ranked deeper than any player's schedule reaches \
                             ({deepest} plies)"
                        ),
                    );
                }
            }
            Analysis::Endgame => {
                let Some(deepest) = deepest_endgame else {
                    return refuse(position, "an endgame solve, and no player of this task solves one");
                };
                if position.moves.iter().any(|m| m.fidelity_plies.is_some_and(|d| i32::from(d) > deepest)) {
                    return refuse(
                        position,
                        &format!("an endgame solved deeper than any player's {deepest} plies"),
                    );
                }
            }
        }
        if position.inference.is_some() && !infers {
            return refuse(position, "an inference, and no player of this task infers");
        }
    }
    Ok(())
}

/// A simulated play's per-ply statistics. MAGPIE numbers the plies from 0 in
/// order, so a ply out of order or repeated is a broken client; a percentage
/// outside [0, 100] or a mean score no play can reach is not a statistic.
/// How many are *kept* is the player config's `num_plies_recorded`, applied
/// where they are stored.
fn check_plies(plies: &[PlyStats], context: &str) -> AppResult<()> {
    let mut previous: Option<i16> = None;
    for ply in plies {
        if ply.ply < 0 || previous.is_some_and(|p| ply.ply <= p) {
            return Err(AppError::bad_request(format!(
                "{context}: ply {} is out of order; plies are numbered from 0, ascending",
                ply.ply
            )));
        }
        previous = Some(ply.ply);
        finite(ply.bingo_percentage, &format!("{context}: bingo_percentage"))?;
        if !(0.0..=100.0).contains(&ply.bingo_percentage) {
            return Err(AppError::bad_request(format!(
                "{context}: bingo percentage {} at ply {} is not a percentage",
                ply.bingo_percentage, ply.ply
            )));
        }
        finite(ply.average_score, &format!("{context}: average_score"))?;
        if !(0.0..=f64::from(MAX_MOVE_SCORE)).contains(&ply.average_score) {
            return Err(AppError::bad_request(format!(
                "{context}: average score {} at ply {} is one no play can score",
                ply.average_score, ply.ply
            )));
        }
    }
    Ok(())
}

/// Rack occurrences from a leave-generation batch.
///
/// The duplicate rule is the one that matters. The server folds these into
/// `leave_rack_progress` with an upsert that *adds* occurrences, so a rack
/// listed twice in one submission is counted twice — a generation would then
/// reach its target on inflated coverage and close early. MAGPIE reports each
/// rack once, so a duplicate is a broken client, and it is silent damage
/// rather than a visible error, which is exactly why it is worth rejecting.
pub fn check_rack_occurrences(racks: &[RackOccurrence]) -> AppResult<()> {
    let mut seen = std::collections::HashSet::with_capacity(racks.len());
    for occurrence in racks {
        check_rack(&occurrence.rack, "leave result")?;
        // Leave generation observes full racks only. Anything shorter would
        // name no row of the generation's rack universe.
        let tiles = rack_tiles(&occurrence.rack).unwrap_or(0);
        if tiles != RACK_SIZE {
            return Err(AppError::bad_request(format!(
                "leave result: rack {:?} has {tiles} tiles; leave generation reports full \
                 racks of {RACK_SIZE}",
                occurrence.rack
            )));
        }
        if occurrence.count < 1 {
            return Err(AppError::bad_request(format!(
                "leave result: rack {:?} reports {} occurrences; a rack that did not occur \
                 should not be reported",
                occurrence.rack, occurrence.count
            )));
        }
        finite(occurrence.mean, &format!("leave result: mean equity of {:?}", occurrence.rack))?;
        if occurrence.mean.abs() > MAX_ABS_RACK_MEAN {
            return Err(AppError::bad_request(format!(
                "leave result: rack {:?} has an implausible mean equity {}",
                occurrence.rack, occurrence.mean
            )));
        }
        if !seen.insert(occurrence.rack.as_str()) {
            return Err(AppError::bad_request(format!(
                "leave result: rack {:?} appears more than once; occurrences are summed on \
                 receipt, so a duplicate would inflate the generation's coverage",
                occurrence.rack
            )));
        }
    }
    Ok(())
}

/// The most rack occurrences one game can report. MAGPIE's leave generation
/// records the rack of the player on turn, and on a turn where it forces a rare
/// rack, that rack as well: two a turn. At the 400-turn ceiling a captured
/// position's `turn_number` is held to (`game::MAX_TURNS_PER_GAME`), that is
/// 800, rounded up. A real game is some twenty-odd turns.
const MAX_RACK_OCCURRENCES_PER_GAME: i64 = 1000;

/// A leave batch cannot report more rack occurrences than its games drew
/// racks.
///
/// [`check_rack_occurrences`] bounds a count from below and nothing bounded it
/// from above, and this is the one job type where that is not only wrong data
/// but a wedge. Occurrences are **summed** -- into `bigint` columns, by a merge
/// that folds every staged result of the generation, a slice of the racks per
/// statement. A count out of an uninitialised buffer is as likely to be near
/// 2^63 as anywhere: staged, it made its slice's statement fail with `bigint out of range`, every time,
/// for every merge of the generation -- the periodic one, the one a claim asks
/// for, and the drain a transition will not close without. The generation could
/// never close and nothing short of deleting the staged row by hand fixed it.
/// A smaller lie was quieter and as permanent: a rack reported a million times
/// is at target for good, on coverage nobody played, and a fold cannot be
/// subtracted back out.
///
/// Like the batch-size rule it needs the task -- the games it was dispatched
/// with -- so it runs from `registry::decode_result`. The bound is on the total,
/// which bounds every count in it.
pub fn check_rack_occurrence_total(racks: &[RackOccurrence], num_games: i32) -> AppResult<()> {
    let ceiling = i64::from(num_games.max(0)).saturating_mul(MAX_RACK_OCCURRENCES_PER_GAME);
    let mut total: i64 = 0;
    for occurrence in racks {
        total = total.saturating_add(occurrence.count);
        if total > ceiling {
            return Err(AppError::bad_request(format!(
                "leave result: more than {ceiling} rack occurrences reported for a task of \
                 {num_games} games; a game cannot draw that many racks"
            )));
        }
    }
    Ok(())
}

/// The games a game task was dispatched to play, which is what
/// [`check_batch_size`] holds its result to: the job's batch size, which counts
/// pairs -- two games each -- when `game_pairs` is set, as on the request.
pub fn games_dispatched(batch_size: i32, game_pairs: bool) -> i32 {
    if game_pairs {
        batch_size.saturating_mul(2)
    } else {
        batch_size
    }
}

/// Checks a game batch against the size the task was dispatched with.
///
/// The size rule needs the job, which `process_response` does not have, so it
/// runs from `registry::decode_result` instead. It is the strongest check
/// available at submission time and the only one that catches a worker
/// reporting work it did not do: the batch size was fixed when the task was
/// dispatched, so a result of any other size is answering a question nobody
/// asked. `expected_games` is the job's batch size -- doubled for pairs, which
/// play two games each -- which every request of the job denormalizes and
/// which the job's template carries, so no request row is read for it.
pub fn check_batch_size(reported_games: i32, expected_games: i32) -> AppResult<()> {
    if reported_games != expected_games {
        return Err(AppError::bad_request(format!(
            "result reports {reported_games} games but this task dispatched {expected_games}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aggregate() -> GameAggregate {
        GameAggregate {
            games: 10,
            wins: 5,
            losses: 5,
            ties: 0,
            p1_score_mean: 420.0,
            p1_score_sd: 60.0,
            p2_score_mean: 415.0,
            p2_score_sd: 58.0,
        }
    }

    #[test]
    fn an_ordinary_aggregate_passes() {
        assert!(check_game_aggregate(&aggregate(), "all_games").is_ok());
    }

    #[test]
    fn nan_is_rejected() {
        let mut bad = aggregate();
        bad.p1_score_mean = f64::NAN;
        assert!(check_game_aggregate(&bad, "all_games").is_err());
    }

    #[test]
    fn infinity_is_rejected() {
        let mut bad = aggregate();
        bad.p2_score_sd = f64::INFINITY;
        assert!(check_game_aggregate(&bad, "all_games").is_err());
    }

    /// Arithmetically impossible, so it cannot have come from a variance
    /// calculation at all.
    #[test]
    fn a_negative_standard_deviation_is_rejected() {
        let mut bad = aggregate();
        bad.p1_score_sd = -1.0;
        assert!(check_game_aggregate(&bad, "all_games").is_err());
    }

    #[test]
    fn absurd_score_means_are_rejected_but_real_ones_are_not() {
        let mut bad = aggregate();
        bad.p1_score_mean = 50_000.0;
        assert!(check_game_aggregate(&bad, "all_games").is_err());

        // The bounds must not clip real play: a blowout and a grind both pass.
        for mean in [180.0, 700.0] {
            let mut ok = aggregate();
            ok.p1_score_mean = mean;
            assert!(check_game_aggregate(&ok, "all_games").is_ok(), "rejected mean {mean}");
        }
    }

    #[test]
    fn racks_are_bounded_by_what_a_rack_holds() {
        assert!(check_rack("AEINRST", "x").is_ok());
        assert!(check_rack("AE?", "x").is_ok(), "blanks are legal tiles");
        assert!(check_rack("", "x").is_err());
        assert!(check_rack("AEINRSTU", "x").is_err());
        // A multi-character letter is one tile, bracketed as MAGPIE writes it.
        assert!(check_rack("A[L·L]E[NY]I[QU]S", "x").is_ok(), "seven Catalan tiles");
        assert!(check_rack("A[L·L]E[NY]I[QU]ST", "x").is_err(), "eight Catalan tiles");
        assert_eq!(rack_tiles("[L·L][L·L]"), Some(2));
        assert_eq!(rack_tiles("A[NY"), None);
        assert_eq!(rack_tiles("A]"), None);
        assert_eq!(rack_tiles("[]"), None);
    }

    fn move_entry(score: i32, equity: f64) -> MoveEntry {
        MoveEntry {
            play: "8D WORD".into(),
            score,
            equity,
            iterations: None,
            win_percentage: None,
            blended_utility: None,
            mean_spread: None,
            fidelity_plies: None,
            plies: Vec::new(),
        }
    }

    fn solved(spread: f64, fidelity: i16, win: Option<f64>) -> MoveEntry {
        MoveEntry {
            mean_spread: Some(spread),
            fidelity_plies: Some(fidelity),
            win_percentage: win,
            ..move_entry(30, 31.5)
        }
    }

    /// What a position's moves carry has to match how it was analysed: a
    /// static or simulated position carries no solver statistics, a solved one
    /// all of them, and an endgame position the one move it chose.
    #[test]
    fn a_positions_moves_match_its_analysis() {
        use super::Analysis::*;
        assert!(check_analysis(Static, &[move_entry(30, 31.5)], "x").is_ok());
        assert!(check_analysis(Static, &[solved(12.0, 4, None)], "x").is_err());
        assert!(check_analysis(Sim, &[solved(12.0, 4, Some(55.0))], "x").is_err());

        assert!(check_analysis(Endgame, &[solved(12.0, 4, None)], "x").is_ok());
        assert!(check_analysis(Endgame, &[solved(12.0, 4, None), solved(8.0, 4, None)], "x")
            .is_err());
        assert!(check_analysis(Endgame, &[solved(12.0, 4, Some(100.0))], "x").is_err());
        assert!(check_analysis(Endgame, &[move_entry(30, 31.5)], "x").is_err());

        let peg = [solved(12.0, 3, Some(62.5)), solved(-4.0, 0, Some(40.0))];
        assert!(check_analysis(Peg, &peg, "x").is_ok());
        assert!(check_analysis(Peg, &[solved(12.0, 3, None)], "x").is_err());
        // Its spread may be unknown, which an endgame's never is; its depth not.
        let no_spread = MoveEntry { mean_spread: None, ..solved(0.0, 3, Some(62.5)) };
        assert!(check_analysis(Peg, &[no_spread], "x").is_ok());
        let no_spread = MoveEntry { mean_spread: None, ..solved(0.0, 3, None) };
        assert!(check_analysis(Endgame, &[no_spread], "x").is_err());
        let no_depth = MoveEntry { fidelity_plies: None, ..solved(1.0, 3, Some(62.5)) };
        assert!(check_analysis(Peg, &[no_depth], "x").is_err());
        assert!(check_analysis(Peg, &[solved(f64::NAN, 3, Some(50.0))], "x").is_err());
        assert!(check_analysis(Peg, &[solved(1e9, 3, Some(50.0))], "x").is_err());
        assert!(check_analysis(Peg, &[solved(1.0, 41, Some(50.0))], "x").is_err());
        assert!(check_analysis(Peg, &[solved(1.0, -1, Some(50.0))], "x").is_err());
        assert!(check_analysis(Endgame, &[solved(1.0, 26, None)], "x").is_err());
    }

    /// U-PLAUS-9: a pre-endgame is ranked no deeper than its schedule reaches.
    /// MAGPIE's exhaustive mode -- one stage keeping `i32::MAX` plays, which
    /// job creation accepts -- ranks every play at `PEG_EXHAUSTIVE_PLIES`
    /// (40), past the endgame's 25; any other schedule ranks stage `s` at
    /// `s + 1`. Bounded at 25 for both solvers, every captured position of an
    /// exhaustive player was refused and the job wedged.
    #[test]
    fn a_pre_endgame_is_ranked_no_deeper_than_its_schedule_reaches() {
        use super::Analysis::*;
        let peg = |depth| analysed(Peg, vec![solved(12.0, depth, Some(62.5))]);
        assert!(check_analysis(Peg, &peg(40).moves, "x").is_ok());
        assert!(check_analysis(Endgame, &[solved(12.0, 40, None)], "x").is_err());

        let with_schedule = |stage_top_k: Vec<i32>| {
            let mut spec = player(0, None, 6, 2);
            spec.peg_stage_top_k = Some(stage_top_k);
            spec
        };
        let check = |position: PositionAnalysis, players: &[&PlayerSpec]| {
            check_analyses_against_players(&[position], players, "x")
        };
        let exhaustive = with_schedule(vec![i32::MAX]);
        let five_stages = with_schedule(vec![32, 16, 8, 4, 2]);
        let one_large_stage = with_schedule(vec![i32::MAX - 1]);
        assert!(check(peg(40), &[&exhaustive]).is_ok());
        assert!(check(peg(6), &[&five_stages]).is_ok());
        assert!(check(peg(7), &[&five_stages]).is_err(), "five stages reach 6 plies");
        assert!(check(peg(40), &[&five_stages]).is_err());
        assert!(check(peg(3), &[&one_large_stage]).is_err(), "only i32::MAX is exhaustive");
        // Either seat will do.
        assert!(check(peg(40), &[&five_stages, &exhaustive]).is_ok());
    }

    /// U-PLAUS-7: only a simulation's moves carry iterations or per-ply
    /// statistics. MAGPIE writes `iterations: 0` and no plies for a move it
    /// did not simulate, static or solved.
    #[test]
    fn an_unsimulated_move_carries_no_iterations_or_plies() {
        use super::Analysis::*;
        let simulated = MoveEntry {
            iterations: Some(400),
            win_percentage: Some(55.0),
            blended_utility: Some(0.5),
            plies: vec![PlyStats { ply: 0, bingo_percentage: 10.0, average_score: 30.0 }],
            ..move_entry(30, 31.5)
        };
        assert!(check_analysis(Sim, std::slice::from_ref(&simulated), "x").is_ok());
        let unsimulated = MoveEntry { iterations: Some(0), ..move_entry(30, 31.5) };
        assert!(check_analysis(Static, std::slice::from_ref(&unsimulated), "x").is_ok());
        assert!(check_analysis(Static, &[MoveEntry { iterations: Some(1), ..unsimulated.clone() }], "x")
            .is_err());
        let plies_only = MoveEntry { plies: simulated.plies.clone(), ..unsimulated };
        assert!(check_analysis(Static, &[plies_only], "x").is_err());
        let solved_iterated = MoveEntry { iterations: Some(5), ..solved(12.0, 4, None) };
        assert!(check_analysis(Endgame, &[solved_iterated], "x").is_err());
        let peg_plies = MoveEntry { plies: simulated.plies, ..solved(12.0, 3, Some(62.5)) };
        assert!(check_analysis(Peg, &[peg_plies], "x").is_err());
    }

    /// A player as the contract fixtures dispatch one (`assignment-games.json`'s
    /// simming player 1), with its analysis settings set here.
    fn player(num_plies: i32, use_inference: Option<bool>, endgame_plies: i32, peg_max_bag: i32) -> PlayerSpec {
        let assignment: serde_json::Value =
            serde_json::from_str(include_str!("../../../contract-fixtures/assignment-games.json"))
                .unwrap();
        let mut spec: PlayerSpec =
            serde_json::from_value(assignment["task_request"]["player1"].clone()).unwrap();
        spec.num_plies = num_plies;
        spec.use_inference = use_inference;
        spec.endgame_plies = endgame_plies;
        spec.peg_max_bag = peg_max_bag;
        spec
    }

    fn analysed(analysis: Analysis, moves: Vec<MoveEntry>) -> PositionAnalysis {
        let mut position = PositionAnalysis::opening_rack("AEINRST".into(), moves, 40);
        position.analysis = analysis;
        position.game_index = Some(0);
        position.turn_number = Some(3);
        position
    }

    /// U-PLAUS-6: a position's analysis is one its task's players could have
    /// run -- a simulation or an inference only if a player simulates (and
    /// infers), a pre-endgame or endgame solve only if a player solves one,
    /// and an endgame no deeper than the deepest `endgame_plies` -- checked
    /// against the player a captured position names as its mover, and
    /// against any player when it names none. A static analysis passes from
    /// any player: a simmer's turn can be static.
    #[test]
    fn an_analysis_is_one_the_tasks_players_could_run() {
        use super::Analysis::*;
        let check = |position: PositionAnalysis, players: &[&PlayerSpec]| {
            check_analyses_against_players(&[position], players, "x")
        };
        let static_player = player(0, None, 0, 0);
        let simmer = player(4, Some(false), 0, 0);
        let inferrer = player(4, Some(true), 0, 0);
        let solver = player(0, None, 6, 0);
        let peg_solver = player(0, None, 6, 2);
        let sim = || analysed(Sim, vec![MoveEntry { win_percentage: Some(50.0), ..move_entry(30, 31.5) }]);
        let endgame = |depth| analysed(Endgame, vec![solved(12.0, depth, None)]);
        let peg = || analysed(Peg, vec![solved(12.0, 3, Some(62.5))]);

        // An opening rack from a static player cannot be a simulation.
        assert!(check(sim(), &[&static_player]).is_err());
        assert!(check(sim(), &[&simmer]).is_ok());
        assert!(check(analysed(Static, vec![move_entry(30, 31.5)]), &[&simmer]).is_ok());
        // Without a mover, either seat will do.
        assert!(check(sim(), &[&static_player, &simmer]).is_ok());
        // With one, only the mover's settings count: player 1 is static here.
        let moved_by = |seat| {
            let mut position = sim();
            position.player = Some(seat);
            position
        };
        assert!(check(moved_by(1), &[&static_player, &simmer]).is_err());
        assert!(check(moved_by(2), &[&static_player, &simmer]).is_ok());
        assert!(check(moved_by(3), &[&static_player, &simmer]).is_err(), "no third player");

        let mut inferred = sim();
        inferred.inference = Some(InferenceSummary {
            num_leaves: 3,
            total_draws: 30,
            average_equity: 12.0,
            leaves: Vec::new(),
        });
        assert!(check(inferred.clone(), &[&simmer, &static_player]).is_err());
        assert!(check(inferred, &[&simmer, &inferrer]).is_ok());

        assert!(check(endgame(4), &[&simmer, &static_player]).is_err());
        assert!(check(endgame(6), &[&simmer, &solver]).is_ok());
        assert!(check(endgame(7), &[&simmer, &solver]).is_err(), "deeper than it was asked");
        assert!(check(peg(), &[&simmer, &solver]).is_err(), "solves endgames, not pre-endgames");
        assert!(check(peg(), &[&static_player, &peg_solver]).is_ok());
        // `endgame_plies` 0 turns both solvers off, whatever `peg_max_bag` says.
        assert!(check(peg(), &[&player(0, None, 0, 2)]).is_err());
    }

    /// U-PLAUS-10: a PlayChooser player has 0 plies and no solver settings, and
    /// chooses a simulation, an inference or a solve itself, turn by turn. So
    /// any analysis MAGPIE can make is one it could have run -- and only as
    /// the mover: the other seat is held to its own settings.
    #[test]
    fn a_play_chooser_can_run_any_analysis() {
        use super::Analysis::*;
        let mut chooser = player(0, None, 0, 0);
        chooser.play_chooser = Some(crate::play_chooser::PlayChooser { book: None });
        let static_player = player(0, None, 0, 0);
        let mut inferred =
            analysed(Sim, vec![MoveEntry { win_percentage: Some(50.0), ..move_entry(30, 31.5) }]);
        inferred.inference = Some(inference(&[(20, None)]));
        for position in [
            inferred,
            analysed(Peg, vec![solved(12.0, 40, Some(62.5))]),
            analysed(Endgame, vec![solved(12.0, 25, None)]),
            analysed(Static, vec![move_entry(30, 31.5)]),
        ] {
            let by = |seat| PositionAnalysis { player: Some(seat), ..position.clone() };
            let players = [&chooser, &static_player];
            assert!(check_analyses_against_players(&[by(1)], &players, "x").is_ok(), "{position:?}");
            assert_eq!(
                check_analyses_against_players(&[by(2)], &players, "x").is_ok(),
                position.analysis == Static,
                "{position:?}"
            );
        }
        // A pre-endgame play PlayChooser ranked on who wins alone has no
        // spread; any other player's solve projects one for every play.
        let mut solver = player(0, None, 6, 2);
        solver.peg_stage_top_k = Some(vec![32, 16]);
        let ranked = analysed(Peg, vec![MoveEntry { mean_spread: None, ..solved(0.0, 2, Some(62.5)) }]);
        assert!(check_analyses_against_players(std::slice::from_ref(&ranked), &[&chooser], "x").is_ok());
        let why = check_analyses_against_players(&[ranked], &[&solver], "x").unwrap_err();
        assert!(format!("{why:?}").contains("without its mean_spread"), "{why:?}");
    }

    /// An inference of 100 draws whose leaves have these draws and shares.
    fn inference(leaves: &[(i64, Option<f64>)]) -> InferenceSummary {
        InferenceSummary {
            num_leaves: 40,
            total_draws: 100,
            average_equity: 12.0,
            leaves: leaves
                .iter()
                .map(|&(draws, share)| crate::jobs::handler::InferredLeave {
                    leave: "ERS".into(),
                    draws,
                    equity: 14.5,
                    share,
                })
                .collect(),
        }
    }

    /// U-PLAUS-11: leaves are listed likeliest first. Without shares that is
    /// by draws. With them -- an inference that weighed racks by temperature
    /// -- it is by share, and the draws may come in any order: held to the
    /// first rule, a quarter of such inferences would have refused their
    /// whole result.
    #[test]
    fn inferred_leaves_are_in_order_of_share_or_else_of_draws() {
        let check = |leaves: &[(i64, Option<f64>)]| {
            check_inference(&inference(leaves), Analysis::Sim, 3, true, "x")
        };
        assert!(check(&[]).is_ok());
        assert!(check(&[(20, None), (20, None), (5, None)]).is_ok());
        assert!(check(&[(5, None), (20, None)]).is_err());

        assert!(check(&[(5, Some(0.5)), (20, Some(0.25)), (1, Some(0.25))]).is_ok());
        assert!(check(&[(5, Some(1.0))]).is_ok());
        assert!(check(&[(5, Some(0.0))]).is_ok(), "rounded to nothing");
        // Every leave found, so they sum to one, each as MAGPIE writes it: to
        // six decimals, which rounds six even shares up, and can round up ten.
        assert!(check(&[(5, Some(0.166667)); 6]).is_ok());
        assert!(check(&[(5, Some(0.500001)), (5, Some(0.25)), (5, Some(0.25))]).is_ok());
        assert!(check(&[(5, Some(0.1 + 5e-7)); 10]).is_ok());
        assert!(check(&[(5, Some(0.10001)); 10]).is_err(), "more than rounding adds");

        assert!(check(&[(20, Some(0.25)), (5, Some(0.5))]).is_err(), "out of order");
        assert!(check(&[(20, Some(0.6)), (5, Some(0.6))]).is_err(), "more than all of it");
        assert!(check(&[(20, Some(0.5)), (5, None)]).is_err(), "one without");
        assert!(check(&[(20, None), (5, Some(0.5))]).is_err(), "one with");
        for share in [-0.1, 1.1, f64::NAN, f64::INFINITY] {
            assert!(check(&[(20, Some(share))]).is_err(), "{share}");
        }
        assert!(check(&[(101, Some(0.5))]).is_err(), "still raw draws, out of all of them");
        assert!(check(&[(0, Some(0.5))]).is_err());
    }

    #[test]
    fn impossible_move_scores_are_rejected() {
        assert!(check_moves(&[move_entry(74, 80.0)], None, "x").is_ok());
        assert!(check_moves(&[move_entry(0, -12.0)], None, "x").is_ok(), "a pass scores zero");
        assert!(check_moves(&[move_entry(-5, 0.0)], None, "x").is_err());
        // A 21x21 board can score far past the 15x15 board's ~1,700.
        assert!(check_moves(&[move_entry(9_000, 9_010.0)], None, "x").is_ok());
        assert!(check_moves(&[move_entry(150_000, 0.0)], None, "x").is_err());
        assert!(check_moves(&[move_entry(30, 250_000.0)], None, "x").is_err());
        assert!(check_moves(&[move_entry(30, f64::NAN)], None, "x").is_err());
    }

    #[test]
    fn a_worker_cannot_report_more_moves_than_it_generated() {
        let moves = vec![move_entry(30, 30.0), move_entry(20, 20.0)];
        assert!(check_moves(&moves, Some(50), "x").is_ok(), "truncation is normal");
        assert!(check_moves(&moves, Some(2), "x").is_ok());
        assert!(check_moves(&moves, Some(1), "x").is_err());
        // Cast to usize, -1 was larger than any list and passed.
        assert!(check_moves(&moves, Some(-1), "x").is_err());
    }

    fn ply(ply: i16, bingo_percentage: f64, average_score: f64) -> PlyStats {
        PlyStats { ply, bingo_percentage, average_score }
    }

    #[test]
    fn per_ply_statistics_are_statistics() {
        let with = |plies: Vec<PlyStats>| {
            let mut entry = move_entry(30, 30.0);
            entry.plies = plies;
            check_moves(&[entry], None, "x")
        };
        assert!(with(vec![ply(0, 12.5, 31.0), ply(1, 20.0, 35.2)]).is_ok());
        assert!(with(vec![ply(0, 140.0, 31.0)]).is_err(), "not a percentage");
        assert!(with(vec![ply(0, 12.5, -3.0)]).is_err(), "no play scores negative");
        assert!(with(vec![ply(0, f64::NAN, 3.0)]).is_err());
        assert!(with(vec![ply(-1, 12.5, 31.0)]).is_err());
        assert!(with(vec![ply(1, 12.5, 31.0), ply(0, 12.5, 31.0)]).is_err(), "out of order");
        assert!(with(vec![ply(0, 12.5, 31.0), ply(0, 12.5, 31.0)]).is_err(), "repeated");
    }

    #[test]
    fn probabilities_must_be_probabilities() {
        let mut entry = move_entry(30, 30.0);
        entry.win_percentage = Some(140.0);
        assert!(check_moves(&[entry], None, "x").is_err());

        let mut entry = move_entry(30, 30.0);
        entry.blended_utility = Some(-0.2);
        assert!(check_moves(&[entry], None, "x").is_err());
    }

    fn occurrence(rack: &str, count: i64) -> RackOccurrence {
        RackOccurrence { rack: rack.into(), count, mean: 12.5 }
    }

    /// The damaging one: occurrences are summed on receipt, so a duplicate
    /// silently inflates a generation's coverage rather than erroring.
    #[test]
    fn duplicate_racks_are_rejected() {
        assert!(check_rack_occurrences(&[occurrence("AEINRST", 3)]).is_ok());
        assert!(
            check_rack_occurrences(&[occurrence("AEINRST", 3), occurrence("AEINRST", 1)]).is_err()
        );
    }

    #[test]
    fn leave_results_report_full_racks_only() {
        assert!(check_rack_occurrences(&[occurrence("AEINRS", 3)]).is_err());
        assert!(check_rack_occurrences(&[occurrence("?", 3)]).is_err());
    }

    #[test]
    fn a_rack_that_did_not_occur_is_rejected() {
        assert!(check_rack_occurrences(&[occurrence("AEINRST", 0)]).is_err());
    }

    /// Occurrences are summed into `bigint` columns across every staged result
    /// of a generation, so a count no game could produce is not only wrong:
    /// near 2^63 it overflows the merge's sum on every merge, and the generation can
    /// never close.
    #[test]
    fn a_leave_batch_cannot_report_more_occurrences_than_its_games_drew() {
        // Twenty-odd turns a game, two racks a turn at most: an honest
        // hundred-game task is a few thousand occurrences.
        let honest: Vec<_> = (0..500).map(|i| occurrence(&format!("R{i:06}"), 9)).collect();
        assert!(check_rack_occurrence_total(&honest, 100).is_ok());
        assert!(check_rack_occurrence_total(&[occurrence("AEINRST", 100_000)], 100).is_ok());

        assert!(check_rack_occurrence_total(&[occurrence("AEINRST", 100_001)], 100).is_err());
        assert!(check_rack_occurrence_total(&[occurrence("AEINRST", i64::MAX)], 100).is_err());
        // The total, not each count: and adding them up must not itself wrap.
        let garbage = [occurrence("AEINRST", i64::MAX), occurrence("AEINRSU", i64::MAX)];
        assert!(check_rack_occurrence_total(&garbage, 100).is_err());
        let spread: Vec<_> = (0..101).map(|i| occurrence(&format!("R{i:06}"), 1_000)).collect();
        assert!(check_rack_occurrence_total(&spread, 100).is_err());
    }

    /// U-PLAUS-1: a pairs job's batch size counts pairs, so the games it
    /// dispatched are twice that; a games job's batch is already games. The
    /// confusion the `min_pairs`/`max_pairs` naming exists to prevent.
    /// (TESTING.md once called this `check_against_task`; the rule is
    /// `check_batch_size` against `games_dispatched`, which
    /// `registry::decode_result` runs for both job types.)
    #[test]
    fn a_pairs_batch_dispatches_two_games_a_pair_and_a_games_batch_does_not() {
        assert_eq!(games_dispatched(10, true), 20);
        assert_eq!(games_dispatched(10, false), 10);

        // Ten pairs are answered with twenty games, never ten.
        assert!(check_batch_size(20, games_dispatched(10, true)).is_ok());
        assert!(check_batch_size(10, games_dispatched(10, true)).is_err());
        // Ten games are answered with ten, never twenty.
        assert!(check_batch_size(10, games_dispatched(10, false)).is_ok());
        assert!(check_batch_size(20, games_dispatched(10, false)).is_err());

        // A batch size at the top of i32 cannot wrap into a small target.
        assert_eq!(games_dispatched(i32::MAX, true), i32::MAX);
    }

    /// U-PLAUS-2: exactly the dispatched count passes; one more or one fewer,
    /// for either job type, is refused and says why.
    #[test]
    fn a_batch_one_game_off_in_either_direction_is_rejected() {
        for (batch, pairs) in [(10, false), (10, true), (1, false), (1, true)] {
            let dispatched = games_dispatched(batch, pairs);
            assert!(check_batch_size(dispatched, dispatched).is_ok());
            for reported in [dispatched - 1, dispatched + 1] {
                let error = check_batch_size(reported, dispatched).unwrap_err();
                assert_eq!(error.status, axum::http::StatusCode::BAD_REQUEST);
                assert!(
                    error.message.contains(&format!(
                        "reports {reported} games but this task dispatched {dispatched}"
                    )),
                    "{}",
                    error.message
                );
            }
        }
    }

    /// A NUL reaches the text only escaped, after an odd run of backslashes;
    /// an escaped backslash before `u0000` is the text "\u0000", not a NUL.
    #[test]
    fn a_nul_is_found_only_where_json_escapes_one() {
        assert!(refuse_nul(r#"{"a":"x\u0000y"}"#).is_err());
        assert!(refuse_nul(r#"{"a":"x\\\u0000"}"#).is_err());
        assert!(refuse_nul(r#"{"a":"x\\u0000"}"#).is_ok());
        assert!(refuse_nul(r#"{"a":"u0000"}"#).is_ok());
        assert!(refuse_nul(r#"{"a":"plain"}"#).is_ok());
    }

    #[test]
    fn a_bracketed_tile_is_a_few_letters() {
        assert_eq!(rack_tiles("[CH]AB"), Some(3));
        assert_eq!(rack_tiles("[L·L]"), Some(1));
        assert_eq!(rack_tiles(&format!("[{}]", "Q".repeat(9))), None);
    }
}

/// Captured `worker/fake_worker.py` submissions, checked against what the
/// server runs on a submission before storing it.
///
/// The fake worker is the only client below tier 6, so a shape drift there is
/// invisible until a job of that type is actually run: its opening-rack
/// submission once read a `position` field the request does not have and
/// answered with a bare `{"moves": [...]}`, which no opening-rack job could
/// ever accept. Every fixture here is the worker's own output, never written
/// by hand: `scripts/fake-worker-fixtures.sh` regenerates every one, and
/// CI runs it with `--check`.
#[cfg(test)]
mod fixture_tests {
    use super::super::game::GameHandler;
    use super::super::game_pair::GamePairHandler;
    use super::super::handler::{
        GameResultsRecord, JobHandler, LeaveRecord, LeaveResponse, PositionAnalysisResponse,
    };
    use super::super::leave_gen::LeaveGenHandler;
    use super::super::opening_rack::OpeningRackHandler;
    use super::super::handler::{Analysis, PlayerSpec};
    use super::{
        check_analyses_against_players, check_batch_size, check_rack_occurrence_total,
        games_dispatched,
    };
    use crate::error::{AppError, AppResult};
    use crate::stats::outcomes::Pentanomial;
    use serde_json::Value;

    const GAMES: &str = include_str!("testdata/fake_worker_games.json");
    const GAMES_CAPTURED: &str = include_str!("testdata/fake_worker_games_captured.json");
    const GAMES_PLAY_CHOOSER: &str = include_str!("testdata/fake_worker_games_play_chooser.json");
    const GAME_PAIRS: &str = include_str!("testdata/fake_worker_game_pairs.json");
    const GAME_PAIRS_DIVERGENCE: &str =
        include_str!("testdata/fake_worker_game_pairs_divergence.json");
    const OPENING_RACK: &str = include_str!("testdata/fake_worker_opening_rack.json");
    const LEAVE_GENERATION: &str = include_str!("testdata/fake_worker_leave_generation.json");
    const STALE: &str = include_str!("testdata/fake_worker_stale.json");
    const ABANDON: &str = include_str!("testdata/fake_worker_abandon.json");
    const MALFORMED: [(&str, &str); 4] = [
        ("games", include_str!("testdata/fake_worker_malformed_games.json")),
        ("game_pairs", include_str!("testdata/fake_worker_malformed_game_pairs.json")),
        ("opening_rack", include_str!("testdata/fake_worker_malformed_opening_rack.json")),
        (
            "leave_generation",
            include_str!("testdata/fake_worker_malformed_leave_generation.json"),
        ),
    ];

    /// The batch every fixture was captured against: the contract
    /// assignments' `num_games` (10 games, or 10 pairs, and 10,000 games for
    /// leave generation), which is the job setting `decode_result` reads.
    const BATCH: i32 = 10;
    const LEAVE_GAMES: i32 = 10_000;

    fn decode<T: serde::de::DeserializeOwned>(payload: Value) -> AppResult<T> {
        serde_json::from_value(payload)
            .map_err(|e| AppError::bad_request(format!("malformed task response: {e}")))
    }

    // What `registry::decode_result` runs on a submission before it is stored,
    // one job type each, in its order: decode, `process_response`, then the
    // checks against the task -- all but `refuse_uncaptured_positions`, which
    // needs the job's capture setting (the fixture tests have no job), and the
    // route's `refuse_nul`. Everything short of the database -- which for
    // an opening-rack batch is also `check_batch_against_task`, comparing the
    // racks with the task's range.

    fn games(payload: Value, batch: i32) -> AppResult<GameResultsRecord> {
        let record = GameHandler::process_response(decode(payload)?)?;
        check_batch_size(record.all_games.games, games_dispatched(batch, false))?;
        Ok(record)
    }

    fn game_pairs(payload: Value, batch: i32) -> AppResult<GameResultsRecord> {
        let record = GamePairHandler::process_response(decode(payload)?)?;
        check_batch_size(record.all_games.games, games_dispatched(batch, true))?;
        Ok(record)
    }

    fn leave_generation(payload: Value, num_games: i32) -> AppResult<LeaveRecord> {
        let record = LeaveGenHandler::process_response(decode(payload)?)?;
        check_rack_occurrence_total(&record.racks, num_games)?;
        Ok(record)
    }

    fn validate(job_type: &str, payload: Value) -> AppResult<()> {
        match job_type {
            "games" => games(payload, BATCH).map(drop),
            "game_pairs" => game_pairs(payload, BATCH).map(drop),
            "opening_rack" => OpeningRackHandler::process_response(decode(payload)?).map(drop),
            "leave_generation" => leave_generation(payload, LEAVE_GAMES).map(drop),
            other => panic!("no job type {other}"),
        }
    }

    fn json(fixture: &str) -> Value {
        serde_json::from_str(fixture).expect("a fixture is JSON")
    }

    /// The players of the contract assignment a fixture answered, by the key
    /// its `task_request` gives each (`player`, `player1`, `player2`).
    fn players(assignment: &str, keys: &[&str]) -> Vec<PlayerSpec> {
        let assignment: Value = serde_json::from_str(assignment).unwrap();
        keys.iter()
            .map(|key| serde_json::from_value(assignment["task_request"][key].clone()).unwrap())
            .collect()
    }
    const ASSIGNMENT_GAMES: &str = include_str!("../../../contract-fixtures/assignment-games.json");

    /// U-FAKE-1: a `games` submission, plain and with captured positions.
    ///
    /// Emitted by `scripts/fake-worker-fixtures.sh`, which says how.
    #[test]
    fn the_fake_workers_games_submission_passes_validation() {
        let record = games(json(GAMES), BATCH).unwrap();
        assert_eq!(record.all_games.games, BATCH);
        assert!(record.pentanomial.is_none() && record.positions.is_empty());

        let record = games(json(GAMES_CAPTURED), 1).unwrap();
        assert!(record.positions.len() >= 18, "about twenty turns a game");
        assert!(record.positions.iter().all(|p| p.game_index == Some(0) && !p.moves.is_empty()));
        assert!(record.positions[0].previous_move.is_none(), "turn 0 follows nothing");
        assert!(record.positions[1].previous_move.is_some());
        // Each turn as its mover analyses it: player 1 (who moves first in
        // game 0) simulates, inferring as the fixture's override has it;
        // player 2 ranks statically. As MAGPIE does, and as the server holds
        // a result to (U-PLAUS-6).
        let mut players = players(ASSIGNMENT_GAMES, &["player1", "player2"]);
        players[0].use_inference = Some(true);
        check_analyses_against_players(&record.positions, &[&players[0], &players[1]], "x").unwrap();
        for position in &record.positions {
            let simmer = position.turn_number.unwrap() % 2 == 0;
            let expected = if simmer { Analysis::Sim } else { Analysis::Static };
            assert_eq!(position.analysis, expected, "turn {:?}", position.turn_number);
        }
        assert!(record.positions.iter().any(|p| p.inference.is_some()), "player 1 infers");
        // Without the override player 1 does not infer, and the same
        // submission is refused.
        players[0].use_inference = Some(false);
        assert!(check_analyses_against_players(&record.positions, &[&players[0], &players[1]], "x")
            .is_err());
    }

    /// U-FAKE-1b: a `games` submission of a PlayChooser player and a steering
    /// simmer, both of whose inferences use temperatures: every leave of every
    /// inference states its share.
    ///
    /// Emitted by `scripts/fake-worker-fixtures.sh`, which says how.
    #[test]
    fn the_fake_workers_play_chooser_submission_passes_validation() {
        let assignment = include_str!("../../../contract-fixtures/assignment-games-play-chooser.json");
        let record = games(json(GAMES_PLAY_CHOOSER), 2).unwrap();
        let players = players(assignment, &["player1", "player2"]);
        assert!(players[0].play_chooser.is_some() && players[0].num_plies == 0);
        check_analyses_against_players(&record.positions, &[&players[0], &players[1]], "x").unwrap();
        assert!(record.positions.iter().all(|p| p.analysis == Analysis::Sim));
        for seat in [1, 2] {
            let inferences: Vec<_> = record
                .positions
                .iter()
                .filter(|p| p.player == Some(seat))
                .filter_map(|p| p.inference.as_ref())
                .collect();
            assert!(!inferences.is_empty(), "player {seat} infers");
            assert!(inferences.iter().all(|i| i.leaves.iter().all(|leave| leave.share.is_some())));
        }
    }

    /// U-FAKE-2: a `game_pairs` submission, including the pentanomial
    /// cross-checks -- which the fixture is shown to be exercising, not
    /// skipping, by breaking each one.
    ///
    /// Emitted by `scripts/fake-worker-fixtures.sh`, which says how.
    #[test]
    fn the_fake_workers_game_pairs_submission_passes_the_pentanomial_cross_checks() {
        let record = game_pairs(json(GAME_PAIRS), BATCH).unwrap();
        let pentanomial = record.pentanomial.expect("a pairs result carries a pentanomial");
        let counts = Pentanomial { counts: pentanomial.map(|c| c as u64) };
        assert_eq!(counts.pairs(), BATCH as u64);
        assert_eq!(counts.pairs() * 2, record.all_games.games as u64);
        assert_eq!(
            counts.half_points(),
            2 * record.all_games.wins as u64 + record.all_games.ties as u64
        );
        let divergent = record.divergent_games.expect("the fake worker reports the subset");
        assert!(divergent.games % 2 == 0 && divergent.games <= record.all_games.games);

        // One split pair turned into a 3-1: the pair count still agrees, player
        // 1's half-points no longer do.
        assert!(pentanomial[2] > 0, "the fixture should have a split pair to move");
        let mut shifted = json(GAME_PAIRS);
        shifted["pentanomial"][2] = (pentanomial[2] - 1).into();
        shifted["pentanomial"][3] = (pentanomial[3] + 1).into();
        let error = game_pairs(shifted, BATCH).unwrap_err();
        assert!(error.message.contains("about player 1's score"), "{}", error.message);

        // One pair too many, in the bucket worth no half-points: only the pair
        // count disagrees.
        let mut extra = json(GAME_PAIRS);
        extra["pentanomial"][0] = (pentanomial[0] + 1).into();
        let error = game_pairs(extra, BATCH).unwrap_err();
        assert!(error.message.contains("exactly half the games"), "{}", error.message);
    }

    /// U-FAKE-2b: a `game_pairs` submission keeping first divergences, from the
    /// captured pairs assignment (two static players): the pentanomial
    /// cross-checks, the divergent subset against the whole (U-PLAUS-8), both
    /// games' positions at each diverging pair's first divergence, and
    /// positions its static players could have produced.
    ///
    /// Emitted by `scripts/fake-worker-fixtures.sh`, which says how.
    #[test]
    fn the_fake_workers_first_divergences_pass_validation() {
        let assignment = include_str!("../../../contract-fixtures/assignment-game-pairs.json");
        let pairs = serde_json::from_str::<Value>(assignment).unwrap()["task_request"]["num_games"]
            .as_i64()
            .unwrap() as i32;
        let record = game_pairs(json(GAME_PAIRS_DIVERGENCE), pairs).unwrap();
        let divergent = record.divergent_games.as_ref().expect("the subset is reported");
        assert!(divergent.games > 0, "the fixture should have a pair that diverged");
        super::super::game_pair::check_first_divergences(&record.positions, Some(divergent))
            .unwrap();
        assert_eq!(record.positions.len() as i32, divergent.games, "two per diverging pair");
        let players = players(assignment, &["player1", "player2"]);
        check_analyses_against_players(&record.positions, &[&players[0], &players[1]], "x").unwrap();
        assert!(record.positions.iter().all(|p| p.analysis == Analysis::Static));
    }

    /// U-FAKE-3: an `opening_rack` submission answers every requested rack.
    ///
    /// Emitted by `scripts/fake-worker-fixtures.sh`, which says how.
    #[test]
    fn the_fake_worker_speaks_the_opening_rack_response_shape() {
        let response: PositionAnalysisResponse =
            serde_json::from_str(OPENING_RACK).expect("should deserialize");
        let racks: Vec<&str> = response.racks.iter().map(|r| r.rack.as_str()).collect();
        // The racks of the assignment it answered, in order.
        assert_eq!(racks, ["AEINRST", "?AEILNT", "AABBCDE"]);
        assert!(response.racks.iter().all(|r| !r.moves.is_empty() && r.num_moves >= 1));
        // And it must satisfy the plausibility rules it will be checked against,
        // the assignment's simming player's analyses among them.
        let record = OpeningRackHandler::process_response(response).unwrap();
        assert_eq!(record.positions.len(), 3);
        let assignment = include_str!("../../../contract-fixtures/assignment-opening-rack.json");
        let player = &players(assignment, &["player"])[0];
        check_analyses_against_players(&record.positions, &[player], "x").unwrap();
        assert!(record.positions.iter().all(|p| p.analysis == Analysis::Sim));
    }

    /// U-FAKE-4: a `leave_generation` submission passes the occurrence rules,
    /// both the per-rack ones and the total against the task's games.
    ///
    /// Emitted by `scripts/fake-worker-fixtures.sh`, which says how.
    #[test]
    fn the_fake_workers_leave_submission_passes_the_occurrence_rules() {
        let response: LeaveResponse = serde_json::from_str(LEAVE_GENERATION).unwrap();
        super::check_rack_occurrences(&response.racks).unwrap();
        let record = leave_generation(json(LEAVE_GENERATION), LEAVE_GAMES).unwrap();
        // It reports the forced racks it was sent.
        let racks: Vec<&str> = record.racks.iter().map(|r| r.rack.as_str()).collect();
        assert_eq!(racks, ["AEINRST", "?AEGLNT"]);
    }

    /// U-FAKE-5, `--mode malformed`: every corruption, against every job
    /// type, is refused by the server's validation, each by the rule it was
    /// written to break. `odd_pair_count` is a consistent tally of eleven
    /// games, so for a plain games job it is the batch-size rule that catches
    /// it; the variants that only make sense for a game result fall back to a
    /// body with no `racks` for the other two types.
    ///
    /// Emitted by `scripts/fake-worker-fixtures.sh`, which says how.
    #[test]
    fn every_malformed_submission_is_rejected_for_the_rule_it_breaks() {
        const DECODE: &str = "malformed task response";
        let expected: [(&str, [(&str, &str); 5]); 4] = [
            (
                "games",
                [
                    ("wrong_type", DECODE),
                    ("missing_field", "missing field `wins`"),
                    ("inconsistent_counts", "wins + losses + ties must equal games"),
                    ("odd_pair_count", "reports 11 games but this task dispatched 10"),
                    ("empty", "missing field `all_games`"),
                ],
            ),
            (
                "game_pairs",
                [
                    ("wrong_type", DECODE),
                    ("missing_field", "missing field `wins`"),
                    ("inconsistent_counts", "wins + losses + ties must equal games"),
                    ("odd_pair_count", "an even, non-zero number of games"),
                    ("empty", "missing field `all_games`"),
                ],
            ),
            (
                "opening_rack",
                [
                    ("wrong_type", DECODE),
                    ("missing_field", "missing field `racks`"),
                    ("inconsistent_counts", "missing field `racks`"),
                    ("odd_pair_count", "missing field `racks`"),
                    ("empty", "missing field `racks`"),
                ],
            ),
            (
                "leave_generation",
                [
                    ("wrong_type", DECODE),
                    ("missing_field", "missing field `racks`"),
                    ("inconsistent_counts", "missing field `racks`"),
                    ("odd_pair_count", "missing field `racks`"),
                    ("empty", "missing field `racks`"),
                ],
            ),
        ];

        for ((job_type, fixture), (expected_type, reasons)) in MALFORMED.iter().zip(expected) {
            assert_eq!(*job_type, expected_type);
            let variants = json(fixture);
            let variants = variants.as_object().unwrap();
            assert_eq!(variants.len(), reasons.len(), "{job_type}: a corruption is missing");
            for (variant, reason) in reasons {
                let payload = variants[variant].clone();
                let error = validate(job_type, payload)
                    .expect_err("a malformed submission must be rejected");
                assert_eq!(error.status, axum::http::StatusCode::BAD_REQUEST);
                assert!(
                    error.message.contains(reason),
                    "{job_type}/{variant}: {}",
                    error.message
                );
            }
        }
    }

    /// U-FAKE-5, `--mode stale`: the result is a perfectly valid one -- so
    /// what the server refuses is the token alone -- under a claim token that
    /// is not the one the assignment issued. What the server then does with a
    /// token it never issued (`accepted: false`, nothing stored) needs the
    /// database, and is `tests/fake_worker.rs`, which posts this fixture.
    ///
    /// Emitted by `scripts/fake-worker-fixtures.sh`, which says how.
    #[test]
    fn a_stale_submission_differs_from_a_valid_one_only_in_its_token() {
        let body = json(STALE);
        let assignment: Value =
            serde_json::from_str(include_str!("../../../contract-fixtures/assignment-games.json"))
                .unwrap();
        let issued = assignment["claim_token"].as_str().unwrap();
        let token = body["claim_token"].as_str().unwrap();
        // A well-formed UUID, so the route reaches the claim lookup instead of
        // failing to parse the body -- and not the one that was issued.
        assert!(uuid::Uuid::parse_str(token).is_ok(), "{token}");
        assert_ne!(token, issued);
        games(body["result"].clone(), BATCH).unwrap();
    }

    /// U-FAKE-5, `--mode abandon`: the worker submits nothing at all, so the
    /// only server-side outcome is the heartbeat timeout reclaiming the claim
    /// (`worker_api::a_claim_still_silent_after_the_grace_is_reclaimed`).
    ///
    /// Emitted by `scripts/fake-worker-fixtures.sh`, which says how.
    #[test]
    fn an_abandoning_worker_submits_nothing() {
        assert_eq!(json(ABANDON), Value::Null);
    }
}
