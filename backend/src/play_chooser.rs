//! PlayChooser players, steered inferences and the three small data tables
//! MAGPIE's strongest player reads (MAGPIE 0.3.0).
//!
//! **PlayChooser** is MAGPIE's own player: from what it may spend on a move it
//! decides how many plays to simulate and how deep, whether to infer first,
//! and which solver to run near the end of the game. Birdtest's config for one
//! ([`PlayChooser`]) has no plies, and none of the settings PlayChooser makes
//! for itself; it has the win% model, utility weights and inference margin
//! PlayChooser reads, and a `movegens_per_move`, which is required. Work counted in
//! move generations is the same on every contributor's machine, which seconds
//! are not. It names the opening book to use where a contributor has it; the
//! book is not pinned, and a worker without it simulates the first move.
//!
//! **Steering** ([`InferenceSteer`]) sharpens a simmer's inference with short
//! simulations of a sample of the racks the opponent may hold. It works only
//! on an inference that weighs racks by temperature, so it needs an
//! `inftemp` table. PlayChooser steers when it sees fit.
//!
//! **The tables** ([`TABLES`]) are files of `data/strategy/`, pinned by a
//! player like its lexicon: position adjustments (`pat`), inference
//! temperatures (`inftemp`) and pre-endgame leave adjustments (`pegadjust`).
//! `contribute` loads one only when the task names it, for a simmer or a
//! PlayChooser player of a games or game-pairs job.
//!
//! An older MAGPIE ignores every one of these keys, and plays a PlayChooser
//! player statically without saying so, so a job using any has 0.3.0 as its
//! floor.

use crate::error::AppError;
use crate::magpie_defaults as defaults;
use crate::rollout_search::{refuse, switch_object, unknown_keys, Reader};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The oldest MAGPIE that plays any of this.
pub const MIN_MAGPIE_VERSION: crate::version::Version =
    crate::version::Version { major: 0, minor: 3, patch: 0 };

/// A PlayChooser player's own settings, as `player_configs.play_chooser`
/// stores them and a task sends them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayChooser {
    /// The opening book to play where the contributor has it, by name; null
    /// uses none. Not in `expected_data`: a worker without it still plays.
    pub book: Option<String>,
}

/// A simmer's steering: `{"enabled": false}`, or on with every setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InferenceSteer {
    pub enabled: bool,
    /// `None` exactly when `enabled` is false.
    #[serde(flatten)]
    pub settings: Option<SteerSettings>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SteerSettings {
    /// `-isteerracks`: how many racks are sampled.
    pub racks: i32,
    /// `-isteerrollouts`: how often each of a rack's plays is rolled out.
    pub rollouts: i32,
    /// `-isteerbag`: the most tiles in the bag before the opponent's play for
    /// its inference to be steered.
    pub max_bag: i32,
}

// MAGPIE's limits (`src/def/inference_defs.h`).

/// `INFERENCE_STEER_MIN_RACKS` and `INFERENCE_STEER_MAX_RACKS`.
const STEER_MIN_RACKS: i64 = 8;
const STEER_MAX_RACKS: i64 = 4000;
/// `INFERENCE_STEER_MAX_ROLLOUTS`.
const STEER_MAX_ROLLOUTS: i64 = 10_000;
/// `INFERENCE_STEER_MAX_MAX_BAG`.
const STEER_MAX_MAX_BAG: i64 = 1000;
/// `INFERENCE_STEER_MAX_PLAYS`: the plays rolled out of each rack at most, its
/// ten best and the one made.
const STEER_PLAYS: i64 = 11;
/// `INFERENCE_STEER_PLIES`: the plies of a rollout, a move generation each.
const STEER_PLIES: i64 = 2;
/// The most of a move's budget steering may use, as one part in this many.
const STEER_BUDGET_PARTS: i64 = 4;

const STEER_KEYS: [&str; 4] = ["enabled", "racks", "rollouts", "max_bag"];

impl InferenceSteer {
    pub fn off() -> Self {
        Self { enabled: false, settings: None }
    }
}

impl SteerSettings {
    /// The most move generations steering one inference can take.
    pub fn most_movegens(&self) -> i64 {
        i64::from(self.racks) * i64::from(self.rollouts) * STEER_PLAYS * STEER_PLIES
    }

    /// The smallest `movegens_per_move` that leaves three quarters of a move
    /// for the simulation the inference is for. Steering stopped partway is
    /// thrown away, so a smaller budget can go on it whole and leave nothing.
    pub fn least_budget(&self) -> i64 {
        self.most_movegens() * STEER_BUDGET_PARTS
    }
}

/// One of the data tables: what each is called wherever it is handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Table {
    /// Its role in `input_data` and `expected_data`.
    pub role: &'static str,
    /// The `player_configs` column, and the create request's field.
    pub column: &'static str,
    /// What a message calls it.
    pub label: &'static str,
}

pub const PAT: Table = Table { role: "pat", column: "pat_id", label: "PAT weights" };
pub const INFTEMP: Table =
    Table { role: "inftemp", column: "inftemp_id", label: "inference temperatures" };
pub const PEGADJUST: Table =
    Table { role: "pegadjust", column: "pegadjust_id", label: "pre-endgame adjustments" };
pub const TABLES: [Table; 3] = [PAT, INFTEMP, PEGADJUST];

/// Reads a create request's `play_chooser`: `{"book": "CSW24"}`, or
/// `{"book": null}` for none; with `book` left out, the one published for the
/// player's lexicon, if there is one. A named book must be that one: MAGPIE
/// ignores a book made for another lexicon, and the player would be shown as
/// having it.
pub fn resolve_play_chooser(mut err: AppError, value: &Value, lexicon: &str) -> (AppError, PlayChooser) {
    let published = crate::opening_book::for_lexicon(lexicon).map(|book| book.name.to_string());
    let none = PlayChooser { book: None };
    let Value::Object(map) = value else {
        refuse(&mut err, "play_chooser", "must be an object: {\"book\": <name, or null for none>}");
        return (err, none);
    };
    unknown_keys(&mut err, "play_chooser", map, &["book"]);
    let book = match map.get("book") {
        None => published,
        Some(Value::Null) => None,
        Some(Value::String(name)) if published.as_ref() == Some(name) => published,
        Some(_) => {
            let message = match published {
                Some(name) => format!("must be \"{name}\", the book published for {lexicon}, or null"),
                None => format!("must be null: no opening book is published for {lexicon}"),
            };
            refuse(&mut err, "play_chooser.book", message);
            None
        }
    };
    (err, PlayChooser { book })
}

/// Reads a create request's `inference_steer`, off when left out. What an
/// enabled one leaves out takes MAGPIE's default.
pub fn resolve_steer(mut err: AppError, value: Option<&Value>) -> (AppError, InferenceSteer) {
    let value = match value {
        None | Some(Value::Null) => return (err, InferenceSteer::off()),
        Some(value) => value,
    };
    let Some(map) = switch_object(&mut err, "inference_steer", value, &STEER_KEYS, "a steering setting") else {
        return (err, InferenceSteer::off());
    };
    let mut r = Reader { err: &mut err, prefix: "inference_steer".into(), map };
    let settings = SteerSettings {
        racks: r.int("racks", STEER_MIN_RACKS, STEER_MAX_RACKS, defaults::INFERENCE_STEER_RACKS),
        rollouts: r.int("rollouts", 1, STEER_MAX_ROLLOUTS, defaults::INFERENCE_STEER_ROLLOUTS),
        max_bag: r.int("max_bag", 1, STEER_MAX_MAX_BAG, defaults::INFERENCE_STEER_MAX_BAG),
    };
    (err, InferenceSteer { enabled: true, settings: Some(settings) })
}

/// What of a player needs MAGPIE [`MIN_MAGPIE_VERSION`], in words; empty for
/// none. `tables` is whether it has each of [`TABLES`], in their order.
pub fn newer_build_uses(play_chooser: bool, steer: Option<&InferenceSteer>, tables: [bool; 3]) -> Vec<&'static str> {
    let mut uses = Vec::new();
    if play_chooser {
        uses.push("PlayChooser");
    }
    if steer.is_some_and(|s| s.enabled) {
        uses.push("steered inference");
    }
    uses.extend(TABLES.iter().zip(tables).filter(|(_, has)| *has).map(|(table, _)| table.label));
    uses
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chooser(value: Value, lexicon: &str) -> Result<PlayChooser, Vec<(String, String)>> {
        let (err, resolved) = resolve_play_chooser(AppError::bad_request("x"), &value, lexicon);
        if err.fields.is_empty() { Ok(resolved) } else { Err(err.fields) }
    }

    fn steer(value: Value) -> Result<InferenceSteer, Vec<(String, String)>> {
        let (err, resolved) = resolve_steer(AppError::bad_request("x"), Some(&value));
        if err.fields.is_empty() { Ok(resolved) } else { Err(err.fields) }
    }

    /// U-PC-1: the book is the lexicon's published one unless the request says
    /// none, a lexicon without one gets null, and the key is always stated.
    #[test]
    fn a_play_chooser_names_its_lexicons_book_or_none() {
        let with = PlayChooser { book: Some("CSW24".into()) };
        let without = PlayChooser { book: None };
        assert_eq!(chooser(json!({}), "CSW24"), Ok(with.clone()));
        assert_eq!(chooser(json!({ "book": "CSW24" }), "CSW24"), Ok(with.clone()));
        assert_eq!(chooser(json!({ "book": null }), "CSW24"), Ok(without.clone()));
        assert_eq!(chooser(json!({}), "NWL23"), Ok(without.clone()));
        assert_eq!(serde_json::to_value(&with).unwrap(), json!({ "book": "CSW24" }));
        assert_eq!(serde_json::to_value(&without).unwrap(), json!({ "book": null }));

        for (value, lexicon, field) in [
            (json!({ "book": "CSW24" }), "NWL23", "play_chooser.book"),
            (json!({ "book": "../CSW24" }), "CSW24", "play_chooser.book"),
            (json!({ "book": true }), "CSW24", "play_chooser.book"),
            (json!({ "peg": false }), "CSW24", "play_chooser.peg"),
            (json!(true), "CSW24", "play_chooser"),
        ] {
            let problems = chooser(value.clone(), lexicon).expect_err(&value.to_string());
            assert_eq!(problems[0].0, field, "{value}");
        }
    }

    /// U-PC-2: steering is off or on with every setting, at MAGPIE's defaults
    /// and inside its bounds.
    #[test]
    fn steering_states_every_setting_or_is_off() {
        let on = json!({ "enabled": true, "racks": 500, "rollouts": 60, "max_bag": 20 });
        assert_eq!(serde_json::to_value(steer(json!({ "enabled": true })).unwrap()).unwrap(), on);
        assert_eq!(serde_json::to_value(steer(json!({ "enabled": false })).unwrap()).unwrap(), json!({ "enabled": false }));
        assert_eq!(resolve_steer(AppError::bad_request("x"), None).1, InferenceSteer::off());
        let back: InferenceSteer = serde_json::from_value(on).unwrap();
        assert_eq!(back.settings.unwrap().racks, 500);
        let off: InferenceSteer = serde_json::from_value(json!({ "enabled": false })).unwrap();
        assert_eq!(off, InferenceSteer::off());

        for (key, low, high) in [("racks", 8, 4000), ("rollouts", 1, 10_000), ("max_bag", 1, 1000)] {
            for ok in [low, high] {
                assert!(steer(json!({ "enabled": true, key: ok })).is_ok(), "{key} {ok}");
            }
            for bad in [low - 1, high + 1] {
                let problems = steer(json!({ "enabled": true, key: bad })).expect_err(key);
                assert_eq!(problems[0].0, format!("inference_steer.{key}"));
            }
            assert!(steer(json!({ "enabled": false, key: low })).is_err(), "{key} while off");
        }
        assert!(steer(json!({ "racks": 500 })).is_err(), "no enabled");
        assert!(steer(json!({ "enabled": true, "bag": 20 })).is_err(), "unknown key");
    }

    /// U-PC-3: at MAGPIE's defaults steering takes up to 660,000 generations,
    /// so a budget must be four times that.
    #[test]
    fn steering_needs_a_budget_four_times_its_cost() {
        let settings = steer(json!({ "enabled": true })).unwrap().settings.unwrap();
        assert_eq!(settings.most_movegens(), 660_000);
        assert_eq!(settings.least_budget(), 2_640_000);
        // At the bounds, past what an i32 holds.
        let most = SteerSettings { racks: 4000, rollouts: 10_000, max_bag: 1000 };
        assert_eq!(most.least_budget(), 3_520_000_000);
    }

    /// U-PC-4: what needs the newer build, and that steering turned off does not.
    #[test]
    fn the_newer_build_is_needed_for_each_of_the_three() {
        let on = InferenceSteer { enabled: true, settings: None };
        assert!(newer_build_uses(false, None, [false; 3]).is_empty());
        assert!(newer_build_uses(false, Some(&InferenceSteer::off()), [false; 3]).is_empty());
        assert_eq!(newer_build_uses(true, None, [false; 3]), ["PlayChooser"]);
        assert_eq!(newer_build_uses(false, Some(&on), [false, true, false]), ["steered inference", "inference temperatures"]);
        assert_eq!(newer_build_uses(false, None, [true, false, true]), ["PAT weights", "pre-endgame adjustments"]);
    }
}
