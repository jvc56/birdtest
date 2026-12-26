//! How a simming player's rollouts choose their plays (MAGPIE 0.2.0): the
//! rollout finish, LAMC and RLAMC, all per player, and the run-wide
//! `autoplay_static_bag` of a games or game-pairs job.
//!
//! MAGPIE before 0.2.0 has none of them and `contribute` before it forced all
//! of them off, so every config made before this played with them off. A
//! simming player states all three (`sim_finish`, `lamc`, `rlamc`), off or on;
//! a static one none, as with every simulation setting. LAMC and RLAMC are
//! each `{"enabled": false}` when off, and when on state every setting MAGPIE
//! reads, so a task means the same thing on every build that runs it.
//!
//! The bounds are exactly what MAGPIE's CLI accepts (`config_load_lamc`,
//! `config_load_rlamc` and `config_load_rollout_search` in
//! `src/impl/config.c`, with the limits in `src/def/lamc_defs.h` and
//! `src/ent/rlamc_args.h`); a value it would refuse is refused here, on its
//! field, before a job is built on it. The CLI has no rule across two LAMC
//! settings (a `keep` above `pool_size` is clamped by the search, not
//! refused), so none is added here; RLAMC's one is a level per `depth`.

use crate::error::AppError;
use crate::magpie_defaults as defaults;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The oldest MAGPIE that plays these settings. An older build ignores the
/// keys and plays with all of them off, so a job that turns any on needs it
/// as its floor (`routes::admin`'s `rollout_floor_problem`).
pub const MIN_MAGPIE_VERSION: crate::version::Version =
    crate::version::Version { major: 0, minor: 2, patch: 0 };

// MAGPIE's limits, by the names it gives them.

/// `LAMC_MAX_POOL_SIZE`: `-lamcpool`, `-lamcseed`, `-lamcfinal` and
/// `-lamcfinalstatic` at most.
const LAMC_MAX_POOL_SIZE: i64 = 256;
/// `LAMC_MAX_KEEP`.
const LAMC_MAX_KEEP: i64 = 64;
/// `LAMC_MAX_SHALLOW_SAMPLES`.
const LAMC_MAX_SHALLOW_SAMPLES: i64 = 1000;
/// `LAMC_MAX_ROUNDS`: `-lamcrounds` and `-lamcstable` at most.
const LAMC_MAX_ROUNDS: i64 = 1000;
/// `LAMC_MAX_UNIVERSE`.
const LAMC_MAX_UNIVERSE: i64 = 100_000;
/// `LAMC_MAX_EVALUATED`.
const LAMC_MAX_EVALUATED: i64 = 2048;
/// `LAMC_MAX_BAG`.
const LAMC_MAX_BAG: i64 = 1000;
/// `RLAMC_MAX_DEPTH`.
const RLAMC_MAX_DEPTH: i64 = 4;
/// `RLAMC_MAX_PLY_INDEX`.
const RLAMC_MAX_PLY_INDEX: i64 = 31;
/// `RLAMC_MAX_CANDIDATES`.
const RLAMC_MAX_CANDIDATES: i64 = 64;
/// `RLAMC_MAX_SAMPLES`.
const RLAMC_MAX_SAMPLES: i64 = 4096;
/// `RLAMC_MAX_PLIES`: `-rlamchorizon` at most.
const RLAMC_MAX_PLIES: i64 = 16;
/// `RLAMC_MAX_MARGIN`.
const RLAMC_MAX_MARGIN: i64 = 1000;
/// `RLAMC_MAX_POOL_SIZE`.
const RLAMC_MAX_POOL_SIZE: i64 = 64;
/// `RLAMC_MAX_ROUNDS`.
const RLAMC_MAX_ROUNDS: i64 = 32;
/// The largest `autoplay_static_bag` a job takes: a bag never holds more than
/// 100 tiles in any distribution birdtest plays. MAGPIE's `-apstaticbag`
/// takes up to 1000, which is the same as 100.
pub const MAX_AUTOPLAY_STATIC_BAG: i32 = 100;

/// Every play feature, by the name `play_feature_get_name` gives it, in
/// `play_feature_t` order (`src/def/play_feature_defs.h`). MAGPIE reads a
/// name in any case (`play_feature_from_name`); a config stores it as here.
pub const PLAY_FEATURES: [&str; 12] = [
    "score", "leave", "equity", "tiles", "type", "bagafter", "leaveshape", "leavedups", "location",
    "direction", "premium", "perimeter",
];

/// A player's LAMC: `{"enabled": false}`, or on with every setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lamc {
    pub enabled: bool,
    /// `None` exactly when `enabled` is false. Flattened, so the settings sit
    /// beside `enabled` on the wire and in the row.
    #[serde(flatten)]
    pub settings: Option<LamcSettings>,
}

/// LAMC's settings, each MAGPIE's option of the same meaning (`LamcArgs` in
/// `src/ent/lamc_args.h`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LamcSettings {
    /// `-lamcpool`.
    pub pool_size: i32,
    /// `-lamckeep`.
    pub keep: i32,
    /// `-lamcseed`.
    pub seed_plays: i32,
    /// `-lamcshallow`.
    pub shallow_samples: i32,
    /// `-lamcrounds`.
    pub max_rounds: i32,
    /// `-lamcstable`.
    pub stable_rounds: i32,
    /// `-lamcexplore`.
    pub explore_share: f64,
    /// `-lamcuniverse`.
    pub max_universe: i32,
    /// `-lamcevaluated`.
    pub max_evaluated: i32,
    /// `-lamcmaxbag`.
    pub max_bag: i32,
    /// `-lamcfinal`; 0 hands the sim as many plays as it would simulate.
    pub num_finalists: i32,
    /// `-lamcfinalstatic`.
    pub static_finalists: i32,
    /// `-lamcrefine`.
    pub refine: bool,
    /// `-lamctwins`.
    pub skip_twins: bool,
    /// `-lamclength`.
    pub length_scale: f64,
    /// `-lamcbeta`.
    pub ucb_beta: f64,
    /// `-lamcfeatures`, by name: at least one, none twice.
    pub features: Vec<String>,
}

/// A player's RLAMC: `{"enabled": false}`, or on with every setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rlamc {
    pub enabled: bool,
    #[serde(flatten)]
    pub settings: Option<RlamcSettings>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RlamcSettings {
    /// `-rlamcdepth`: how many levels of search, one entry of `levels` each.
    pub depth: i32,
    /// `-rlamcpeg`, which MAGPIE reads for the first level only.
    pub pre_endgame: bool,
    pub levels: Vec<RlamcLevel>,
}

/// One level of RLAMC's search (`RlamcSettings` in `src/ent/rlamc_args.h`).
/// Every key is stated whatever `search` is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RlamcLevel {
    /// `-rlamcplies`.
    pub last_ply: i32,
    /// `-rlamck` (top-k only).
    pub num_candidates: i32,
    /// `-rlamcsamples`.
    pub num_samples: i32,
    /// `-rlamchorizon`.
    pub horizon_plies: i32,
    /// `-rlamcmargin` (top-k only).
    pub margin: i32,
    /// `-rlamccache`.
    pub decision_cache: bool,
    /// `-rlamcsearch`: `"lamc"` or `"topk"`.
    pub search: String,
    /// `-rlamcpool` (LAMC search only).
    pub pool_size: i32,
    /// `-rlamcrounds` (LAMC search only).
    pub rounds: i32,
    /// `-rlamcfinish`: true is MAGPIE's `skip_finish` false.
    pub finish: bool,
}

impl Lamc {
    pub fn off() -> Self {
        Self { enabled: false, settings: None }
    }
}

impl Rlamc {
    pub fn off() -> Self {
        Self { enabled: false, settings: None }
    }
}

/// A simming player's three settings, as a config row stores them.
#[derive(Debug, Clone, PartialEq)]
pub struct RolloutSearch {
    pub sim_finish: bool,
    pub lamc: Lamc,
    pub rlamc: Rlamc,
}

/// What of a player's settings needs MAGPIE [`MIN_MAGPIE_VERSION`], in words,
/// empty for none: a static player's (all `None`), and a simmer's with all
/// three off, play the same on any build.
pub fn newer_build_uses(sim_finish: Option<bool>, lamc: Option<&Lamc>, rlamc: Option<&Rlamc>) -> Vec<&'static str> {
    let mut uses = Vec::new();
    if sim_finish == Some(true) {
        uses.push("rollout finish");
    }
    if lamc.is_some_and(|l| l.enabled) {
        uses.push("LAMC");
    }
    if rlamc.is_some_and(|r| r.enabled) {
        uses.push("RLAMC");
    }
    uses
}

/// Whether a create request's `rlamc` turns RLAMC on, read before the rest is
/// checked: what LAMC and the simulation leave out defaults differently with
/// it on, as MAGPIE's CLI does.
pub fn rlamc_requested(rlamc: Option<&Value>) -> bool {
    rlamc.and_then(|v| v.get("enabled")).and_then(Value::as_bool).unwrap_or(false)
}

/// Resolves and checks a simming player's three settings from a create
/// request, each problem a field error added to `err` (`lamc.pool_size`,
/// `rlamc.levels[1].search`). What an enabled search leaves out takes
/// MAGPIE's default ([`crate::magpie_defaults`]); a setting of a search that
/// is off is refused, as a simulation setting is without plies.
pub fn resolve(
    mut err: AppError,
    sim_finish: Option<bool>,
    lamc: Option<&Value>,
    rlamc: Option<&Value>,
) -> (AppError, RolloutSearch) {
    let rlamc_on = rlamc_requested(rlamc);
    let lamc = match lamc {
        None | Some(Value::Null) => Lamc::off(),
        Some(value) => resolve_lamc(&mut err, value, rlamc_on),
    };
    let rlamc = match rlamc {
        None | Some(Value::Null) => Rlamc::off(),
        Some(value) => resolve_rlamc(&mut err, value),
    };
    let search = RolloutSearch { sim_finish: sim_finish.unwrap_or(defaults::SIM_FINISH), lamc, rlamc };
    (err, search)
}

const LAMC_KEYS: [&str; 18] = [
    "enabled", "pool_size", "keep", "seed_plays", "shallow_samples", "max_rounds", "stable_rounds",
    "explore_share", "max_universe", "max_evaluated", "max_bag", "num_finalists", "static_finalists",
    "refine", "skip_twins", "length_scale", "ucb_beta", "features",
];
const RLAMC_KEYS: [&str; 4] = ["enabled", "depth", "pre_endgame", "levels"];
const RLAMC_LEVEL_KEYS: [&str; 10] = [
    "last_ply", "num_candidates", "num_samples", "horizon_plies", "margin", "decision_cache", "search",
    "pool_size", "rounds", "finish",
];

fn resolve_lamc(err: &mut AppError, value: &Value, rlamc_on: bool) -> Lamc {
    let Some(map) = switch_object(err, "lamc", value, &LAMC_KEYS, "a LAMC setting") else {
        return Lamc::off();
    };
    if !map.get("enabled").and_then(Value::as_bool).unwrap_or(false) {
        return Lamc::off();
    }
    let mut r = Reader { err, prefix: "lamc".into(), map };
    // With RLAMC on, MAGPIE's CLI gives the depth 0 search a larger
    // surrogate and more rounds unless they are set (`config_set_sim_args_rlamc`).
    let (rounds, evaluated) = if rlamc_on {
        (defaults::RLAMC_LAMC_MAX_ROUNDS, defaults::RLAMC_LAMC_MAX_EVALUATED)
    } else {
        (defaults::LAMC_MAX_ROUNDS, defaults::LAMC_MAX_EVALUATED)
    };
    let settings = LamcSettings {
        pool_size: r.int("pool_size", 2, LAMC_MAX_POOL_SIZE, defaults::LAMC_POOL_SIZE),
        keep: r.int("keep", 1, LAMC_MAX_KEEP, defaults::LAMC_KEEP),
        seed_plays: r.int("seed_plays", 1, LAMC_MAX_POOL_SIZE, defaults::LAMC_SEED_PLAYS),
        shallow_samples: r.int("shallow_samples", 1, LAMC_MAX_SHALLOW_SAMPLES, defaults::LAMC_SHALLOW_SAMPLES),
        max_rounds: r.int("max_rounds", 1, LAMC_MAX_ROUNDS, rounds),
        stable_rounds: r.int("stable_rounds", 1, LAMC_MAX_ROUNDS, defaults::LAMC_STABLE_ROUNDS),
        explore_share: r.float("explore_share", 0.01, 0.95, defaults::LAMC_EXPLORE_SHARE),
        max_universe: r.int("max_universe", 2, LAMC_MAX_UNIVERSE, defaults::LAMC_MAX_UNIVERSE),
        max_evaluated: r.int("max_evaluated", 2, LAMC_MAX_EVALUATED, evaluated),
        max_bag: r.int("max_bag", 0, LAMC_MAX_BAG, defaults::LAMC_MAX_BAG),
        num_finalists: r.int("num_finalists", 0, LAMC_MAX_POOL_SIZE, defaults::LAMC_NUM_FINALISTS),
        static_finalists: r.int("static_finalists", 0, LAMC_MAX_POOL_SIZE, defaults::LAMC_STATIC_FINALISTS),
        refine: r.boolean("refine", defaults::LAMC_REFINE),
        skip_twins: r.boolean("skip_twins", defaults::LAMC_SKIP_TWINS),
        length_scale: r.float("length_scale", 0.01, 100.0, defaults::LAMC_LENGTH_SCALE),
        ucb_beta: r.float("ucb_beta", 0.0, 100.0, defaults::LAMC_UCB_BETA),
        features: r.features(),
    };
    Lamc { enabled: true, settings: Some(settings) }
}

fn resolve_rlamc(err: &mut AppError, value: &Value) -> Rlamc {
    let Some(map) = switch_object(err, "rlamc", value, &RLAMC_KEYS, "an RLAMC setting") else {
        return Rlamc::off();
    };
    if !map.get("enabled").and_then(Value::as_bool).unwrap_or(false) {
        return Rlamc::off();
    }
    let levels = match map.get("levels") {
        None | Some(Value::Null) => None,
        Some(Value::Array(levels)) => Some(levels.as_slice()),
        Some(_) => {
            refuse(err, "rlamc.levels", "must be a list of levels, one per depth");
            return Rlamc::off();
        }
    };
    let mut r = Reader { err: &mut *err, prefix: "rlamc".into(), map };
    // Left out, the depth is as many levels as are given, or one.
    let depth_given = !matches!(map.get("depth"), None | Some(Value::Null));
    let fallback = levels.map_or(defaults::RLAMC_DEPTH, |l| l.len().clamp(1, RLAMC_MAX_DEPTH as usize) as i32);
    let depth = r.int("depth", 1, RLAMC_MAX_DEPTH, fallback);
    let pre_endgame = r.boolean("pre_endgame", defaults::RLAMC_PRE_ENDGAME);
    let mut resolved = Vec::new();
    match levels {
        Some(levels) if levels.len() != depth as usize || (!depth_given && levels.len() > RLAMC_MAX_DEPTH as usize) => {
            let message = if depth_given {
                format!("has {} levels, and depth is {depth}: state one per level", levels.len())
            } else {
                format!("must have 1 to {RLAMC_MAX_DEPTH} levels, not {}", levels.len())
            };
            refuse(err, "rlamc.levels", message);
        }
        Some(levels) => {
            for (index, level) in levels.iter().enumerate() {
                resolved.push(resolve_level(err, index, level));
            }
        }
        None => {
            for index in 0..depth.max(0) as usize {
                resolved.push(resolve_level(err, index, &Value::Object(Map::new())));
            }
        }
    }
    Rlamc { enabled: true, settings: Some(RlamcSettings { depth, pre_endgame, levels: resolved }) }
}

fn resolve_level(err: &mut AppError, index: usize, value: &Value) -> RlamcLevel {
    let prefix = format!("rlamc.levels[{index}]");
    let empty = Map::new();
    let map = match value {
        Value::Object(map) => map,
        _ => {
            refuse(err, prefix.clone(), "must be an object of the level's settings");
            &empty
        }
    };
    unknown_keys(err, &prefix, map, &RLAMC_LEVEL_KEYS);
    let mut r = Reader { err, prefix, map };
    RlamcLevel {
        last_ply: r.int("last_ply", 0, RLAMC_MAX_PLY_INDEX, defaults::RLAMC_LAST_PLY),
        num_candidates: r.int("num_candidates", 1, RLAMC_MAX_CANDIDATES, defaults::RLAMC_NUM_CANDIDATES),
        num_samples: r.int("num_samples", 1, RLAMC_MAX_SAMPLES, defaults::RLAMC_NUM_SAMPLES),
        horizon_plies: r.int("horizon_plies", 0, RLAMC_MAX_PLIES, defaults::RLAMC_HORIZON_PLIES),
        margin: r.int("margin", 0, RLAMC_MAX_MARGIN, defaults::RLAMC_MARGIN),
        decision_cache: r.boolean("decision_cache", defaults::RLAMC_DECISION_CACHE),
        search: r.search(),
        pool_size: r.int("pool_size", 2, RLAMC_MAX_POOL_SIZE, defaults::RLAMC_POOL_SIZE),
        rounds: r.int("rounds", 1, RLAMC_MAX_ROUNDS, defaults::RLAMC_ROUNDS),
        finish: r.boolean("finish", defaults::RLAMC_FINISH),
    }
}

/// `value` as a search's object, its keys checked: unknown ones refused, and
/// with `enabled` false every other one too (`what` names them in the error).
/// `None` when there is nothing more to read.
pub(crate) fn switch_object<'a>(
    err: &mut AppError,
    field: &str,
    value: &'a Value,
    keys: &[&str],
    what: &str,
) -> Option<&'a Map<String, Value>> {
    let Value::Object(map) = value else {
        refuse(err, field, "must be an object: {\"enabled\": false}, or {\"enabled\": true} and its settings");
        return None;
    };
    unknown_keys(err, field, map, keys);
    match map.get("enabled") {
        Some(Value::Bool(true)) => Some(map),
        Some(Value::Bool(false)) => {
            for key in map.keys().filter(|k| k.as_str() != "enabled" && keys.contains(&k.as_str())) {
                if !map[key].is_null() {
                    refuse(
                        err,
                        format!("{field}.{key}"),
                        format!("is {what}: set {field}.enabled to true, or leave it out"),
                    );
                }
            }
            None
        }
        _ => {
            refuse(err, format!("{field}.enabled"), "must be true or false");
            None
        }
    }
}

/// One field's problem, added to `err`.
pub(crate) fn refuse(err: &mut AppError, field: impl Into<String>, message: impl Into<String>) {
    err.fields.push((field.into(), message.into()));
}

pub(crate) fn unknown_keys(err: &mut AppError, prefix: &str, map: &Map<String, Value>, keys: &[&str]) {
    for key in map.keys().filter(|k| !keys.contains(&k.as_str())) {
        refuse(err, format!("{prefix}.{key}"), format!("is not a setting; the settings are {}", keys.join(", ")));
    }
}

/// Reads one object's settings, each problem a field error under `prefix`. A
/// key left out or null takes its default.
pub(crate) struct Reader<'a> {
    pub(crate) err: &'a mut AppError,
    pub(crate) prefix: String,
    pub(crate) map: &'a Map<String, Value>,
}

impl Reader<'_> {
    fn value(&self, key: &str) -> Option<&Value> {
        self.map.get(key).filter(|v| !v.is_null())
    }

    fn refuse(&mut self, key: &str, message: String) {
        refuse(self.err, format!("{}.{key}", self.prefix), message);
    }

    pub(crate) fn int(&mut self, key: &str, min: i64, max: i64, default: i32) -> i32 {
        let Some(value) = self.value(key) else { return default };
        match value.as_i64() {
            Some(n) if (min..=max).contains(&n) => n as i32,
            _ => {
                self.refuse(key, format!("must be a whole number from {min} to {max}"));
                default
            }
        }
    }

    fn float(&mut self, key: &str, min: f64, max: f64, default: f64) -> f64 {
        let Some(value) = self.value(key) else { return default };
        match value.as_f64() {
            Some(x) if x.is_finite() && x >= min && x <= max => x,
            _ => {
                self.refuse(key, format!("must be a number from {min} to {max}"));
                default
            }
        }
    }

    fn boolean(&mut self, key: &str, default: bool) -> bool {
        let Some(value) = self.value(key) else { return default };
        match value.as_bool() {
            Some(b) => b,
            None => {
                self.refuse(key, "must be true or false".into());
                default
            }
        }
    }

    fn search(&mut self) -> String {
        let Some(value) = self.value("search") else { return defaults::RLAMC_SEARCH.into() };
        match value.as_str() {
            Some(s @ ("lamc" | "topk")) => s.into(),
            _ => {
                self.refuse("search", "must be 'lamc' or 'topk'".into());
                defaults::RLAMC_SEARCH.into()
            }
        }
    }

    /// The play features, as MAGPIE's `play_feature_parse_set` takes them:
    /// at least one, each a known name in any case, none twice. Stored by
    /// MAGPIE's own spelling.
    fn features(&mut self) -> Vec<String> {
        let default = || defaults::LAMC_FEATURES.iter().map(|f| f.to_string()).collect();
        let Some(value) = self.value("features") else { return default() };
        let known = PLAY_FEATURES.join(", ");
        let Some(items) = value.as_array() else {
            self.refuse("features", format!("must be a list of play features, from {known}"));
            return default();
        };
        if items.is_empty() {
            self.refuse("features", format!("must name at least one play feature, from {known}"));
            return default();
        }
        let mut features: Vec<String> = Vec::new();
        for item in items {
            let found = item
                .as_str()
                .and_then(|name| PLAY_FEATURES.iter().find(|f| f.eq_ignore_ascii_case(name)));
            match found {
                None => {
                    self.refuse("features", format!("{item} is not a play feature; they are {known}"));
                    return default();
                }
                Some(name) if features.iter().any(|f| f == name) => {
                    self.refuse("features", format!("names {name} twice"));
                    return default();
                }
                Some(name) => features.push(name.to_string()),
            }
        }
        features
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn resolved(sim_finish: Option<bool>, lamc: Value, rlamc: Value) -> (Vec<String>, RolloutSearch) {
        let (err, search) = resolve(AppError::bad_request("x"), sim_finish, Some(&lamc), Some(&rlamc));
        (err.fields.into_iter().map(|(field, _)| field).collect(), search)
    }

    /// U-ROLL-1: left out, all three are off, and a search turned on with
    /// nothing else takes MAGPIE's defaults -- LAMC's larger surrogate and
    /// rounds when RLAMC is on too, as the CLI has them.
    #[test]
    fn a_search_turned_on_alone_takes_magpies_defaults() {
        let (err, search) = resolve(AppError::bad_request("x"), None, None, None);
        assert!(err.fields.is_empty());
        assert_eq!(search, RolloutSearch { sim_finish: false, lamc: Lamc::off(), rlamc: Rlamc::off() });

        let (fields, search) = resolved(Some(true), json!({ "enabled": true }), json!({ "enabled": false }));
        assert!(fields.is_empty(), "{fields:?}");
        assert!(search.sim_finish);
        let lamc = search.lamc.settings.unwrap();
        assert_eq!((lamc.pool_size, lamc.keep, lamc.max_rounds, lamc.max_evaluated), (16, 4, 12, 128));
        assert_eq!(lamc.features, defaults::LAMC_FEATURES.to_vec());
        assert_eq!(search.rlamc, Rlamc::off());

        let (fields, search) = resolved(None, json!({ "enabled": true }), json!({ "enabled": true }));
        assert!(fields.is_empty(), "{fields:?}");
        let lamc = search.lamc.settings.unwrap();
        assert_eq!((lamc.max_rounds, lamc.max_evaluated), (24, 256), "RLAMC's own defaults");
        let rlamc = search.rlamc.settings.unwrap();
        assert_eq!((rlamc.depth, rlamc.pre_endgame, rlamc.levels.len()), (1, true, 1));
        assert_eq!(
            rlamc.levels[0],
            RlamcLevel {
                last_ply: 1, num_candidates: 6, num_samples: 4, horizon_plies: 5, margin: 30,
                decision_cache: true, search: "lamc".into(), pool_size: 8, rounds: 3, finish: true,
            }
        );
    }

    /// U-ROLL-2: every bound is the CLI's, inclusive at both ends.
    #[test]
    fn every_bound_is_the_clis() {
        for (key, low, high) in [
            ("pool_size", json!(2), json!(256)),
            ("keep", json!(1), json!(64)),
            ("seed_plays", json!(1), json!(256)),
            ("shallow_samples", json!(1), json!(1000)),
            ("max_rounds", json!(1), json!(1000)),
            ("stable_rounds", json!(1), json!(1000)),
            ("explore_share", json!(0.01), json!(0.95)),
            ("max_universe", json!(2), json!(100_000)),
            ("max_evaluated", json!(2), json!(2048)),
            ("max_bag", json!(0), json!(1000)),
            ("num_finalists", json!(0), json!(256)),
            ("static_finalists", json!(0), json!(256)),
            ("length_scale", json!(0.01), json!(100.0)),
            ("ucb_beta", json!(0.0), json!(100.0)),
        ] {
            for (value, ok) in [(low.clone(), true), (high.clone(), true)] {
                let (fields, _) = resolved(None, json!({ "enabled": true, key: value }), Value::Null);
                assert_eq!(fields.is_empty(), ok, "{key} {value}: {fields:?}");
            }
            let below = if low.is_f64() { json!(low.as_f64().unwrap() - 0.001) } else { json!(low.as_i64().unwrap() - 1) };
            let above = if high.is_f64() { json!(high.as_f64().unwrap() + 0.001) } else { json!(high.as_i64().unwrap() + 1) };
            for value in [below, above] {
                let (fields, _) = resolved(None, json!({ "enabled": true, key: value }), Value::Null);
                assert_eq!(fields, vec![format!("lamc.{key}")], "{key} {value}");
            }
        }
        for (key, low, high) in [
            ("last_ply", 0, 31),
            ("num_candidates", 1, 64),
            ("num_samples", 1, 4096),
            ("horizon_plies", 0, 16),
            ("margin", 0, 1000),
            ("pool_size", 2, 64),
            ("rounds", 1, 32),
        ] {
            for (value, ok) in [(low, true), (high, true), (low - 1, false), (high + 1, false)] {
                let (fields, _) =
                    resolved(None, Value::Null, json!({ "enabled": true, "levels": [{ key: value }] }));
                let expected = if ok { vec![] } else { vec![format!("rlamc.levels[0].{key}")] };
                assert_eq!(fields, expected, "{key} {value}");
            }
        }
        for (depth, ok) in [(0, false), (1, true), (4, true), (5, false)] {
            let (fields, _) = resolved(None, Value::Null, json!({ "enabled": true, "depth": depth }));
            assert_eq!(fields.is_empty(), ok, "depth {depth}: {fields:?}");
        }
    }

    /// U-ROLL-3: what the CLI refuses besides a bound -- a level per depth,
    /// a search other than lamc or topk, an unknown, empty or repeated play
    /// feature (any case is one) -- and what birdtest refuses as it does a
    /// simulation setting without plies: a setting of a search that is off.
    #[test]
    fn what_magpie_would_refuse_is_refused_on_its_field() {
        let refused = [
            (json!({ "enabled": true, "features": [] }), Value::Null, "lamc.features"),
            (json!({ "enabled": true, "features": ["score", "SCORE"] }), Value::Null, "lamc.features"),
            (json!({ "enabled": true, "features": ["scores"] }), Value::Null, "lamc.features"),
            (json!({ "enabled": true, "pool": 4 }), Value::Null, "lamc.pool"),
            (json!({ "enabled": false, "pool_size": 4 }), Value::Null, "lamc.pool_size"),
            (json!({ "pool_size": 4 }), Value::Null, "lamc.enabled"),
            (json!(true), Value::Null, "lamc"),
            (json!({ "enabled": true, "keep": 2.5 }), Value::Null, "lamc.keep"),
            (Value::Null, json!({ "enabled": true, "depth": 2, "levels": [{}] }), "rlamc.levels"),
            (Value::Null, json!({ "enabled": true, "levels": [{}, {}, {}, {}, {}] }), "rlamc.levels"),
            (Value::Null, json!({ "enabled": true, "levels": [{ "search": "LAMC" }] }), "rlamc.levels[0].search"),
            (Value::Null, json!({ "enabled": true, "levels": [{ "finish": "yes" }] }), "rlamc.levels[0].finish"),
            (Value::Null, json!({ "enabled": true, "levels": [{ "pre_endgame": true }] }), "rlamc.levels[0].pre_endgame"),
            (Value::Null, json!({ "enabled": false, "depth": 2 }), "rlamc.depth"),
        ];
        for (lamc, rlamc, field) in refused {
            let (fields, _) = resolved(None, lamc.clone(), rlamc.clone());
            assert_eq!(fields, vec![field.to_string()], "{lamc} {rlamc}");
        }
        let (fields, search) =
            resolved(None, json!({ "enabled": true, "features": ["Score", "PERIMETER"] }), Value::Null);
        assert!(fields.is_empty(), "{fields:?}");
        assert_eq!(search.lamc.settings.unwrap().features, vec!["score", "perimeter"], "MAGPIE's spelling");
        // A level left out of a deeper search takes the defaults, and given
        // levels with no depth set the depth.
        let (fields, search) = resolved(
            None,
            Value::Null,
            json!({ "enabled": true, "pre_endgame": false, "levels": [{ "search": "topk" }, { "last_ply": 3 }] }),
        );
        assert!(fields.is_empty(), "{fields:?}");
        let rlamc = search.rlamc.settings.unwrap();
        assert_eq!((rlamc.depth, rlamc.pre_endgame), (2, false));
        assert_eq!((rlamc.levels[0].search.as_str(), rlamc.levels[1].last_ply), ("topk", 3));
    }

    /// U-ROLL-4: a search off is `{"enabled": false}` on the wire and in the
    /// row, and on states its settings beside `enabled`, each round trip
    /// reading back what was written.
    #[test]
    fn a_search_is_enabled_and_its_settings_side_by_side() {
        let (_, search) = resolved(None, json!({ "enabled": true }), json!({ "enabled": true }));
        assert_eq!(serde_json::to_value(Lamc::off()).unwrap(), json!({ "enabled": false }));
        assert_eq!(serde_json::to_value(Rlamc::off()).unwrap(), json!({ "enabled": false }));
        let lamc = serde_json::to_value(&search.lamc).unwrap();
        assert_eq!(lamc["enabled"], json!(true));
        assert_eq!(lamc.as_object().unwrap().len(), LAMC_KEYS.len(), "{lamc}");
        assert_eq!(lamc["features"][0], json!("score"));
        let rlamc = serde_json::to_value(&search.rlamc).unwrap();
        assert_eq!(rlamc.as_object().unwrap().len(), RLAMC_KEYS.len(), "{rlamc}");
        assert_eq!(rlamc["levels"][0].as_object().unwrap().len(), RLAMC_LEVEL_KEYS.len(), "{rlamc}");
        assert_eq!(serde_json::from_value::<Lamc>(lamc).unwrap(), search.lamc);
        assert_eq!(serde_json::from_value::<Rlamc>(rlamc).unwrap(), search.rlamc);
        assert_eq!(serde_json::from_value::<Lamc>(json!({ "enabled": false })).unwrap(), Lamc::off());
        assert_eq!(
            newer_build_uses(Some(true), Some(&search.lamc), Some(&search.rlamc)),
            vec!["rollout finish", "LAMC", "RLAMC"]
        );
        assert!(newer_build_uses(Some(false), Some(&Lamc::off()), Some(&Rlamc::off())).is_empty());
        assert!(newer_build_uses(None, None, None).is_empty());
    }
}
