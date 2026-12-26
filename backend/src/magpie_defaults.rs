//! MAGPIE's defaults for every setting a task request states.
//!
//! A request used to leave most settings null, meaning "whatever the worker's
//! MAGPIE compiled in". That made a result a function of the task *and* of the
//! release that ran it: a release that changed a default played the same task
//! differently, and a version floor -- a minimum, not a pin -- could not keep
//! it out. So the server writes these values into the rows requests are built
//! from, once, when a player config or a job is created, and every request
//! states them. MAGPIE refuses a request that does not.
//!
//! Written into rows rather than applied at dispatch, so changing a value here
//! changes configs and jobs created afterwards only: an existing config keeps
//! playing as it did, and its ratings keep comparing like with like.
//!
//! Each value is MAGPIE's on `main`: the `CONFIG_DEFAULT_*`
//! constants and `config_contribute_reset_player_settings` in
//! `src/impl/config.c`, and `DEFAULT_BINGO_BONUS` in `src/def/config_defs.h`.
//! Keep them in step with that build.

// Settings every player states, simulating or not.

/// `-s`: the contribute reset sorts on equity. A simming player sorts its
/// candidates too, before simulating them.
pub const SORT_STRATEGY: &str = "equity";
/// `-np` (`CONFIG_DEFAULT_NUM_PLAYS`). Read by a static player as well: an
/// opening-rack analysis sizes its move list from it.
pub const NUM_PLAYS: i32 = 100;
/// `shplies` (`CONFIG_DEFAULT_SHPLIES`).
pub const NUM_PLIES_RECORDED: i32 = 2;
/// `-mmargin` (`CONFIG_DEFAULT_EQ_MARGIN`), in points.
pub const MOVEGEN_MARGIN: f64 = 5.0;

// Simulation settings: stated for a simming player only, since a static one
// never reads them.

/// `-sc` (`CONFIG_DEFAULT_STOP_COND_PCT`).
pub const STOPPING_PCT: f64 = 99.0;
/// `-si`: the contribute reset turns inference on.
pub const USE_INFERENCE: bool = true;
/// `-mi` (`CONFIG_DEFAULT_MIN_PLAY_ITERATIONS`).
pub const MIN_PLAY_ITERATIONS: i32 = 500;
/// `-th`: the contribute reset's `BAI_THRESHOLD_GK16`.
pub const THRESHOLD: &str = "gk16";
/// `-sa`: the contribute reset's `BAI_SAMPLING_RULE_TOP_TWO_IDS`.
pub const SAMPLING_RULE: &str = "top_two_ids";
/// `-im` (`CONFIG_DEFAULT_EQ_MARGIN`), in points.
pub const INFERENCE_MARGIN: f64 = 5.0;
/// `-uwin` (`CONFIG_DEFAULT_UTILITY_W_WINPCT`).
pub const UTILITY_W_WINPCT: f64 = 1.0;
/// `-uspread` (`CONFIG_DEFAULT_UTILITY_W_SPREAD`).
pub const UTILITY_W_SPREAD: f64 = 0.5;
/// `-uspreadscale` (`CONFIG_DEFAULT_UTILITY_SPREAD_SCALE`).
pub const UTILITY_SPREAD_SCALE: f64 = 100.0;

// Endgame and pre-endgame solving: off unless a config asks for it. When it
// does, a setting it leaves out takes these, MAGPIE's own CLI defaults
// (`autoplay_solver_settings_set_defaults` in
// `src/ent/autoplay_solver_settings.h`). The endgame depth and the
// pre-endgame's bag have none here: each is its stage's switch (0 is off), so
// a config that turns a stage on states it. The admin form pre-fills them.

/// `-pegtopk1`/`-pegtopk2`: survivors per halving stage.
pub const PEG_STAGE_TOP_K: [i32; 5] = [32, 16, 8, 4, 2];
/// `-pegstride1`/`-pegstride2`: full enumeration.
pub const PEG_SCENARIO_STRIDE: i32 = 1;
/// `-pegpess1`/`-pegpess2` false.
pub const PEG_OPP_MODEL: &str = "rational";
/// `-pegnested1`/`-pegnested2`.
pub const PEG_NESTED: bool = true;
/// `-pegncaps`.
pub const PEG_NESTED_CAND_CAPS: [i32; 3] = [8, 4, 2];
/// `-pegndepth` (`PEG_NESTED_DEFAULT_DEPTH`).
pub const PEG_NESTED_MAX_DEPTH: i32 = 1;
/// `-pegnstrides`: an inner pre-endgame's stride for a bag of 1, 2, 3 and 4
/// tiles (peg.c's bag-dependent default).
pub const PEG_NESTED_STRIDES: [i32; 4] = [1, 1, 5, 7];

// Run-wide settings, stored on the job.

/// `-bb` (`DEFAULT_BINGO_BONUS`).
pub const BINGO_BONUS: i32 = 50;
/// `-cutoff` (`CONFIG_DEFAULT_USER_CUTOFF`).
pub const SIM_CUTOFF: f64 = 0.005;

// Rollout search: the rollout finish, LAMC and RLAMC (MAGPIE 0.2.0). Stated
// for a simming player only, like the simulation settings. Off unless a config
// asks for one; when it does, a setting it leaves out takes these, MAGPIE's
// own CLI defaults on `main`.

/// `-sfinish1`/`-sfinish2`. Off, although MAGPIE's CLI has it on
/// (`config_set_lamc_defaults`): every config before 0.2.0 played with it off,
/// since `contribute` forced it off, and a new one plays the same unless it
/// asks for the finish.
pub const SIM_FINISH: bool = false;

// LAMC (`-lamc1`/`-lamc2`): `LAMC_DEFAULT_*` in `src/def/lamc_defs.h`, as
// `lamc_args_set_defaults` in `src/ent/lamc_args.h` sets them.

/// `-lamcpool` (`LAMC_DEFAULT_POOL_SIZE`).
pub const LAMC_POOL_SIZE: i32 = 16;
/// `-lamckeep` (`LAMC_DEFAULT_KEEP`).
pub const LAMC_KEEP: i32 = 4;
/// `-lamcseed` (`LAMC_DEFAULT_SEED_PLAYS`).
pub const LAMC_SEED_PLAYS: i32 = 12;
/// `-lamcshallow` (`LAMC_DEFAULT_SHALLOW_SAMPLES`).
pub const LAMC_SHALLOW_SAMPLES: i32 = 4;
/// `-lamcrounds` (`LAMC_DEFAULT_MAX_ROUNDS`), or with RLAMC on
/// [`RLAMC_LAMC_MAX_ROUNDS`].
pub const LAMC_MAX_ROUNDS: i32 = 12;
/// `-lamcstable` (`LAMC_DEFAULT_STABLE_ROUNDS`).
pub const LAMC_STABLE_ROUNDS: i32 = 3;
/// `-lamcexplore` (`LAMC_DEFAULT_EXPLORE_SHARE`).
pub const LAMC_EXPLORE_SHARE: f64 = 0.3;
/// `-lamcuniverse` (`LAMC_DEFAULT_MAX_UNIVERSE`, which is `LAMC_MAX_UNIVERSE`:
/// every play).
pub const LAMC_MAX_UNIVERSE: i32 = 100_000;
/// `-lamcevaluated` (`LAMC_DEFAULT_MAX_EVALUATED`), or with RLAMC on
/// [`RLAMC_LAMC_MAX_EVALUATED`].
pub const LAMC_MAX_EVALUATED: i32 = 128;
/// `-lamcmaxbag` (`LAMC_DEFAULT_MAX_BAG`, which is `LAMC_MAX_BAG`: any bag).
pub const LAMC_MAX_BAG: i32 = 1000;
/// `-lamcfinal`: 0 hands the sim as many plays as it would simulate without
/// LAMC (`lamc_args_set_defaults`).
pub const LAMC_NUM_FINALISTS: i32 = 0;
/// `-lamcfinalstatic` (`LAMC_DEFAULT_STATIC_FINALISTS`).
pub const LAMC_STATIC_FINALISTS: i32 = 10;
/// `-lamcrefine` (`lamc_args_set_defaults`).
pub const LAMC_REFINE: bool = true;
/// `-lamctwins` (`lamc_args_set_defaults`).
pub const LAMC_SKIP_TWINS: bool = true;
/// `-lamclength` (`LAMC_DEFAULT_LENGTH_SCALE`).
pub const LAMC_LENGTH_SCALE: f64 = 1.5;
/// `-lamcbeta` (`LAMC_DEFAULT_UCB_BETA`).
pub const LAMC_UCB_BETA: f64 = 1.0;
/// `-lamcfeatures`: `PLAY_FEATURE_DEFAULT_SET` in
/// `src/def/play_feature_defs.h`, by the names `play_feature_get_name` gives
/// them in `src/impl/play_feature_registry.c`.
pub const LAMC_FEATURES: [&str; 10] = [
    "score", "leave", "tiles", "type", "bagafter", "leaveshape", "location", "direction",
    "premium", "perimeter",
];
/// What the CLI's `-lamcrounds` and `-lamcevaluated` are, unless set, for a
/// player with RLAMC on (`RLAMC_DEFAULT_LAMC_MAX_ROUNDS`,
/// `RLAMC_DEFAULT_LAMC_MAX_EVALUATED` in `src/ent/rlamc_args.h`). A request
/// states both, so `contribute` never applies these: birdtest writes them in.
pub const RLAMC_LAMC_MAX_ROUNDS: i32 = 24;
pub const RLAMC_LAMC_MAX_EVALUATED: i32 = 256;

// RLAMC (`-rlamc1`/`-rlamc2`): `rlamc_args_set_defaults` and
// `rlamc_settings_set_defaults` in `src/ent/rlamc_args.h`.

/// `-rlamcdepth`: one level of search.
pub const RLAMC_DEPTH: i32 = 1;
/// `-rlamcpeg`, which only the first level reads.
pub const RLAMC_PRE_ENDGAME: bool = true;
/// `-rlamcplies` (`RLAMC_DEFAULT_LAST_PLY`).
pub const RLAMC_LAST_PLY: i32 = 1;
/// `-rlamck` (`RLAMC_DEFAULT_CANDIDATES`).
pub const RLAMC_NUM_CANDIDATES: i32 = 6;
/// `-rlamcsamples` (`RLAMC_DEFAULT_SAMPLES`).
pub const RLAMC_NUM_SAMPLES: i32 = 4;
/// `-rlamchorizon` (`RLAMC_DEFAULT_PLIES`).
pub const RLAMC_HORIZON_PLIES: i32 = 5;
/// `-rlamcmargin` (`RLAMC_DEFAULT_MARGIN`), in points.
pub const RLAMC_MARGIN: i32 = 30;
/// `-rlamccache`.
pub const RLAMC_DECISION_CACHE: bool = true;
/// `-rlamcsearch`: a LAMC search (`lamc_search` true).
pub const RLAMC_SEARCH: &str = "lamc";
/// `-rlamcpool` (`RLAMC_DEFAULT_POOL_SIZE`).
pub const RLAMC_POOL_SIZE: i32 = 8;
/// `-rlamcrounds` (`RLAMC_DEFAULT_ROUNDS`).
pub const RLAMC_ROUNDS: i32 = 3;
/// `-rlamcfinish`: the finish on (`skip_finish` false).
pub const RLAMC_FINISH: bool = true;
/// What the CLI's `-mi` is, unless set, for a player with RLAMC on
/// (`RLAMC_DEFAULT_SIM_MIN_PLAY_ITERATIONS`): birdtest writes it in for a
/// config with RLAMC on that leaves `min_play_iterations` out. Its time limit
/// (`RLAMC_DEFAULT_SIM_TIME_LIMIT_SECONDS`, 180) has no counterpart: a
/// simmer's `time_limit_secs` is always 0 here, so that results do not
/// depend on a contributor's hardware.
pub const RLAMC_MIN_PLAY_ITERATIONS: i32 = 50;

// Steering of a simming player's inferences (MAGPIE 0.3.0): off unless a config
// asks for it, although MAGPIE's CLI has it on. When one does, a setting it
// leaves out takes these (`INFERENCE_STEER_DEFAULT_*` in
// `src/def/inference_defs.h`).

/// `-isteerracks` (`INFERENCE_STEER_DEFAULT_RACKS`).
pub const INFERENCE_STEER_RACKS: i32 = 500;
/// `-isteerrollouts` (`INFERENCE_STEER_DEFAULT_ROLLOUTS`).
pub const INFERENCE_STEER_ROLLOUTS: i32 = 60;
/// `-isteerbag` (`INFERENCE_STEER_DEFAULT_MAX_BAG`).
pub const INFERENCE_STEER_MAX_BAG: i32 = 20;

// Run-wide, on a games or game-pairs job.

/// `-apstaticbag`: 0, never (`config_contribute_reset_shared_settings`).
pub const AUTOPLAY_STATIC_BAG: i32 = 0;
