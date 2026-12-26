# MAGPIE settings vs. the birdtest schema

This document checks every MAGPIE argument against
[backend/migrations/0001_initial.sql](backend/migrations/0001_initial.sql). It
answers three questions:

- Which arguments does birdtest store?
- Which ones are stored incorrectly?
- In what order should a job page show the settings?

**Source.** MAGPIE's `birdtest-contribute` branch, at the commit that
[docker/Dockerfile:6](docker/Dockerfile#L6) pins. Line numbers prefixed
`config.c:` refer to `src/impl/config.c` at that commit:

- `arg_token_t` is defined at `config.c:100–279`.
- Each token is registered with its CLI name at `config.c:12405–12587`.

**Count.** `arg_token_t` has exactly **179 tokens**, not counting
`NUMBER_OF_ARG_TOKENS`. 45 are registered as commands (`cmd(...)`) and 134 as
options (`arg(...)`). 160 of them predate endgame and pre-endgame play in
games jobs (`ENDGAME_PEG_PLAN.md`, since deleted; see PLAN.md), which added 15: the
per-player `eplies1`/`eplies2`, `pegbag1`/`pegbag2`, `pegtopk1`/`pegtopk2`,
`pegstride1`/`pegstride2`, `pegpess1`/`pegpess2` and `pegnested1`/`pegnested2`,
and the nested-lookahead options `pegncaps`, `pegndepth` and `pegnstrides`.

## How a setting reaches MAGPIE

birdtest never sends MAGPIE a command line. A worker runs `magpie contribute`,
claims a task, and gets a JSON request built from the job's row and its player
configs' rows. For each task, `contribute` does three things:

1. It resets every per-player setting (`config.c:8416`) and every run-wide
   setting (`config.c:8948`) to a fixed value. That way nothing carries over
   from a contributor's `settings.txt` or from an earlier task.
2. It applies the values the request states.
3. It refuses any request that leaves out a required value
   (`config.c:8470`, `config.c:8506`, `config.c:8964`), or that states a
   pre-endgame setting a player does not use (`config.c:8492`).

So an argument counts as **covered** only when a column feeds it into every
request. An argument that `contribute` pins to a fixed value is not covered,
and that is deliberate.

Status values used in the table:

| Status | Meaning | Count |
|---|---|---:|
| Stored | A column holds it and every request states it. | 66 |
| Stored (per-player form) | MAGPIE's global option, which sets both players at once. birdtest states the per-player options (`l1`/`l2`, `pl1`/`pl2`, …) instead, so this needs no column of its own. | 18 |
| Run by a job type | A command that a job type runs. Its arguments come from that job type's config table. | 5 |
| Recorded | Not a setting, but birdtest records its value (a seed, a version, a builder). | 4 |
| Not stored | No column. The reason is given in the row. | 82 |

The 82 "Not stored" rows break down as follows:

| Reason | Count |
|---|---:|
| Interactive CLI command | 37 |
| Display, terminal or CLI-session option | 20 |
| A setting of the interactive `endgame` / `peg` commands, which a games player's solves do not read | 13 |
| Worker-local (data path, mmap, threads, transposition-table size) | 4 |
| Pinned by `contribute`, or read only by a feature it turns off (PlayChooser ×2, overtime ×2, small plays, heat map) | 6 |
| Other: challenge bonus, write buffer | 2 |

## Every argument

| # | Token | CLI name | Kind | Status | Where in `0001_initial.sql`, or why not |
|---:|---|---|---|---|---|
| 1 | `HELP` | `help` | command | Not stored | Interactive CLI command; no task runs it. |
| 2 | `SET` | `setoptions` | command | Not stored | Interactive CLI command. A task's settings are applied straight from its request JSON, not through `setoptions`. |
| 3 | `CGP` | `cgp` | command | Not stored | Loads a position. Opening-rack tasks always start on an empty board: the request carries no position to load. |
| 4 | `MOVES` | `addmoves` | command | Not stored | Interactive CLI command; no task runs it. |
| 5 | `RACK` | `rack` | command | Run by a job type | Opening-rack job: each task's racks are unranked from `opening_rack_requests.rack_start` ([L1005](backend/migrations/0001_initial.sql#L1005)) + `rack_count` ([L1006](backend/migrations/0001_initial.sql#L1006)), over the space set by `job_opening_rack_config.rack_size` ([L694](backend/migrations/0001_initial.sql#L694)). |
| 6 | `RANDOM_RACK` | `rrack` | command | Not stored | Interactive CLI command; no task runs it. |
| 7 | `GEN` | `generate` | command | Run by a job type | Opening-rack job (`job_type` ([L380](backend/migrations/0001_initial.sql#L380)) `opening_rack`) generates moves for every rack. |
| 8 | `SIM` | `simulate` | command | Run by a job type | Opening-rack job with a simming player (`num_plies > 0`, [L578](backend/migrations/0001_initial.sql#L578)). |
| 9 | `SNOPRUNE` | `snoprune` | command | Not stored | Sim that protects named moves from pruning. Needs a hand-picked move list, which no job type has. |
| 10 | `GEN_AND_SIM` | `gsimulate` | command | Not stored | CLI shortcut. The opening-rack executor does gen + sim itself (see `generate`, `simulate`). |
| 11 | `RACK_AND_GEN` | `rg` | command | Not stored | CLI shortcut. The opening-rack executor does the same steps itself. |
| 12 | `RACK_AND_GEN_AND_SIM` | `rgsimulate` | command | Not stored | CLI shortcut. The opening-rack executor does the same steps itself. |
| 13 | `INFER` | `infer` | command | Not stored | Standalone inference. Inference inside a sim is covered by `use_inference` ([L589](backend/migrations/0001_initial.sql#L589)) and `inference_margin` ([L601](backend/migrations/0001_initial.sql#L601)). |
| 14 | `ENDGAME` | `endgame` | command | Not stored | Interactive command. A games or game-pairs player solves its endgames in autoplay instead, as `endgame_plies` asks (see `eplies1`/`eplies2`). |
| 15 | `PEG` | `peg` | command | Not stored | Interactive command. A games or game-pairs player solves its pre-endgames in autoplay instead, as `peg_max_bag` asks (see `pegbag1`/`pegbag2`). |
| 16 | `AUTOPLAY` | `autoplay` | command | Run by a job type | Games and game-pairs jobs (`job_type` ([L381](backend/migrations/0001_initial.sql#L381))). Its `<num_games>` is `job_game_config.games_per_batch` ([L706](backend/migrations/0001_initial.sql#L706)) / `job_game_pair_config.pairs_per_batch` ([L733](backend/migrations/0001_initial.sql#L733)) (sent as `game_requests.num_games` ([L1025](backend/migrations/0001_initial.sql#L1025))); its recorder list is `games` plus `positions` when `capture_positions` ([L724](backend/migrations/0001_initial.sql#L724)) is on, or `divergentpositions` on a pairs job with `capture_first_divergence` ([L752](backend/migrations/0001_initial.sql#L752)) too. |
| 17 | `CONVERT` | `convert` | command | Recorded | Not a setting. The server and workers run it to build wordmaps and rack info tables (no word info table: retired), tracked in `derived_data` ([L307](backend/migrations/0001_initial.sql#L307)). |
| 18 | `CONTRIBUTE` | `contribute` | command | Not stored | The worker's entry point, not a setting. |
| 19 | `P1_NAME` | `p1` | command | Not stored | Cosmetic. birdtest's own label is `player_configs.name` ([L546](backend/migrations/0001_initial.sql#L546)), which MAGPIE never reads. |
| 20 | `P2_NAME` | `p2` | command | Not stored | Cosmetic. birdtest's own label is `player_configs.name` ([L546](backend/migrations/0001_initial.sql#L546)), which MAGPIE never reads. |
| 21 | `LEAVE_GEN` | `leavegen` | command | Run by a job type | Leave-generation job (`job_type` ([L383](backend/migrations/0001_initial.sql#L383))). Per-generation targets are `job_leave_config.target_rack_counts` ([L777](backend/migrations/0001_initial.sql#L777)). `contribute` passes one generation at a time with a target no rack can reach, and ends the task after `num_iterations` ([L769](backend/migrations/0001_initial.sql#L769)) games. `games_before_force_draw` has no column: the server's forced racks (`leave_requests.forced_racks` ([L1042](backend/migrations/0001_initial.sql#L1042))) replace it. |
| 22 | `CREATE_DATA` | `createdata` | command | Not stored | Interactive CLI command; no task runs it. |
| 23 | `DATA_PATH` | `path` | option | Not stored | Worker-local; doesn't change what a task computes. Each file is pinned by content instead (`input_data`). |
| 24 | `BINGO_BONUS` | `bb` | option | Stored | `jobs.bingo_bonus` ([L425](backend/migrations/0001_initial.sql#L425)) |
| 25 | `CHALLENGE_BONUS` | `cb` | option | Not stored | Only the `challenge` command reads it. Autoplay never plays a phony, so no task gets challenged. |
| 26 | `BOARD_LAYOUT` | `bdn` | option | Stored | `jobs.layout_id` ([L418](backend/migrations/0001_initial.sql#L418)), sent as `board_layout` ([L959](backend/migrations/0001_initial.sql#L959), [L973](backend/migrations/0001_initial.sql#L973), [L989](backend/migrations/0001_initial.sql#L989)) |
| 27 | `GAME_VARIANT` | `var` | option | Stored | `jobs.variant` ([L416](backend/migrations/0001_initial.sql#L416)) |
| 28 | `LETTER_DISTRIBUTION` | `ld` | option | Stored | `jobs.letterdist_id` ([L417](backend/migrations/0001_initial.sql#L417)), sent as `letter_distribution` |
| 29 | `LEXICON` | `lex` | option | Stored (per-player form) | Global form of `l1`/`l2`: `player_configs.kwg_id` ([L559](backend/migrations/0001_initial.sql#L559)) on each player config. |
| 30 | `USE_WMP` | `wmp` | option | Stored (per-player form) | Global form of `w1`/`w2`: `player_configs.use_wordmap` ([L594](backend/migrations/0001_initial.sql#L594)) on each player config. |
| 31 | `USE_RIT` | `rit` | option | Stored, retired (no effect) | Global form of `rit1`/`rit2`: `player_configs.use_rit` ([L595](backend/migrations/0001_initial.sql#L595)) is still stored and returned, but the rack info table is retired: every assignment says `use_rit: false`, and no table is built or pinned. |
| 32 | `USE_MMAP_FOR_RIT` | `ritmmap` | option | Not stored | Worker-local, and moot: the rack info table is retired. |
| 33 | `USE_WIT` | `wit` | option | Stored (per-player form) | Global form of `wit1`/`wit2`: `player_configs.use_wit` ([L596](backend/migrations/0001_initial.sql#L596)) on each player config. Retired: stored, with no effect; every request states `use_wit: false`. |
| 34 | `LEAVES` | `leaves` | option | Stored (per-player form) | Global form of `k1`/`k2`: `player_configs.klv_id` ([L560](backend/migrations/0001_initial.sql#L560)) on each player config. |
| 35 | `P1_LEXICON` | `l1` | option | Stored | `player_configs.kwg_id` ([L559](backend/migrations/0001_initial.sql#L559)) on each player config |
| 36 | `P1_USE_WMP` | `w1` | option | Stored | `player_configs.use_wordmap` ([L594](backend/migrations/0001_initial.sql#L594)) on each player config |
| 37 | `P1_USE_RIT` | `rit1` | option | Stored, retired (no effect) | `player_configs.use_rit` ([L595](backend/migrations/0001_initial.sql#L595)) is stored and returned with no effect: every assignment says `use_rit: false` and `rit_name: null`, and no `derived_data` row of role `rit` is requested. |
| 38 | `P1_USE_WIT` | `wit1` | option | Stored | `player_configs.use_wit` ([L596](backend/migrations/0001_initial.sql#L596)) on each player config. Retired: stored, with no effect; every request states `use_wit: false`, and no table is built or pinned (old `derived_data` rows of role `wit` are inert) |
| 39 | `P1_LEAVES` | `k1` | option | Stored | `player_configs.klv_id` ([L560](backend/migrations/0001_initial.sql#L560)) on each player config |
| 40 | `P1_MOVE_SORT_TYPE` | `s1` | option | Stored | `player_configs.sort_strategy` ([L548](backend/migrations/0001_initial.sql#L548)) on each player config |
| 41 | `P1_MOVE_RECORD_TYPE` | `r1` | option | Stored | `player_configs.recorder_type` ([L547](backend/migrations/0001_initial.sql#L547)) on each player config |
| 42 | `P2_LEXICON` | `l2` | option | Stored | `player_configs.kwg_id` ([L559](backend/migrations/0001_initial.sql#L559)) on each player config |
| 43 | `P2_USE_WMP` | `w2` | option | Stored | `player_configs.use_wordmap` ([L594](backend/migrations/0001_initial.sql#L594)) on each player config |
| 44 | `P2_USE_RIT` | `rit2` | option | Stored, retired (no effect) | `player_configs.use_rit` ([L595](backend/migrations/0001_initial.sql#L595)) is stored and returned with no effect: every assignment says `use_rit: false` and `rit_name: null`, and no `derived_data` row of role `rit` is requested. |
| 45 | `P2_USE_WIT` | `wit2` | option | Stored | `player_configs.use_wit` ([L596](backend/migrations/0001_initial.sql#L596)) on each player config. Retired: stored, with no effect; every request states `use_wit: false`, and no table is built or pinned (old `derived_data` rows of role `wit` are inert) |
| 46 | `P2_LEAVES` | `k2` | option | Stored | `player_configs.klv_id` ([L560](backend/migrations/0001_initial.sql#L560)) on each player config |
| 47 | `P2_MOVE_SORT_TYPE` | `s2` | option | Stored | `player_configs.sort_strategy` ([L548](backend/migrations/0001_initial.sql#L548)) on each player config |
| 48 | `P2_MOVE_RECORD_TYPE` | `r2` | option | Stored | `player_configs.recorder_type` ([L547](backend/migrations/0001_initial.sql#L547)) on each player config |
| 49 | `WIN_PCT` | `winpct` | option | Stored | `player_configs.winpct_id` ([L561](backend/migrations/0001_initial.sql#L561)) on each player config. Run-wide in MAGPIE; job creation requires two simming players to agree on it. |
| 50 | `PLIES` | `plies` | option | Stored (per-player form) | Global form of `pl1`/`pl2`: `player_configs.num_plies` ([L578](backend/migrations/0001_initial.sql#L578)) on each player config. The opening-rack executor copies the player's value into it. |
| 51 | `SHPLIES` | `shplies` | option | Stored | `player_configs.num_plies_recorded` ([L579](backend/migrations/0001_initial.sql#L579)) on each player config. **Run-wide in MAGPIE but stored per player and never checked for agreement: see [Fix 1](#fix-1-plays-recorded-and-plies-recorded-are-run-wide-in-a-games-job).** |
| 52 | `SHOW_BU` | `showbu` | option | Not stored | Terminal display only; changes no result. |
| 53 | `ENDGAME_PLIES` | `eplies` | option | Not stored | A setting of the interactive `endgame` / `peg` commands. A games or game-pairs player's solves take theirs from the per-player options (`eplies1`, `pegbag1`, … below), which this one does not set. |
| 54 | `ENDGAME_TOP_K` | `etopk` | option | Not stored | A setting of the interactive `endgame` / `peg` commands. A games or game-pairs player's solves take theirs from the per-player options (`eplies1`, `pegbag1`, … below), which this one does not set. |
| 55 | `ENDGAME_TIME_LIMIT` | `etlim` | option | Not stored | A setting of the interactive `endgame` / `peg` commands. A games or game-pairs player's solves take theirs from the per-player options (`eplies1`, `pegbag1`, … below), which this one does not set. |
| 56 | `PEG_TOP_K` | `pegtopk` | option | Not stored | A setting of the interactive `endgame` / `peg` commands. A games or game-pairs player's solves take theirs from the per-player options (`eplies1`, `pegbag1`, … below), which this one does not set. |
| 57 | `PEG_TIME_LIMIT` | `pegtlim` | option | Not stored | A setting of the interactive `endgame` / `peg` commands. A games or game-pairs player's solves take theirs from the per-player options (`eplies1`, `pegbag1`, … below), which this one does not set. |
| 58 | `PEG_STRIDE` | `pegstride` | option | Not stored | A setting of the interactive `endgame` / `peg` commands. A games or game-pairs player's solves take theirs from the per-player options (`eplies1`, `pegbag1`, … below), which this one does not set. |
| 59 | `PEG_NOPRUNE` | `pnoprune` | option | Not stored | A setting of the interactive `endgame` / `peg` commands. A games or game-pairs player's solves take theirs from the per-player options (`eplies1`, `pegbag1`, … below), which this one does not set. |
| 60 | `PEG_PESSIMISTIC` | `pegpess` | option | Not stored | A setting of the interactive `endgame` / `peg` commands. A games or game-pairs player's solves take theirs from the per-player options (`eplies1`, `pegbag1`, … below), which this one does not set. |
| 61 | `PEG_NESTED` | `pegnested` | option | Not stored | A setting of the interactive `endgame` / `peg` commands. A games or game-pairs player's solves take theirs from the per-player options (`eplies1`, `pegbag1`, … below), which this one does not set. |
| 62 | `PEG_OUTCOMES` | `pegoutcomes` | option | Not stored | A setting of the interactive `endgame` / `peg` commands. A games or game-pairs player's solves take theirs from the per-player options (`eplies1`, `pegbag1`, … below), which this one does not set. Also display only. |
| 63 | `PEG_OUT_WIDTH` | `pegoutwidth` | option | Not stored | A setting of the interactive `endgame` / `peg` commands. A games or game-pairs player's solves take theirs from the per-player options (`eplies1`, `pegbag1`, … below), which this one does not set. Also display only. |
| 64 | `PEG_OUT_LINES` | `pegoutlines` | option | Not stored | A setting of the interactive `endgame` / `peg` commands. A games or game-pairs player's solves take theirs from the per-player options (`eplies1`, `pegbag1`, … below), which this one does not set. Also display only. |
| 65 | `NUMBER_OF_PLAYS` | `numplays` | option | Stored (per-player form) | Global form of `np1`/`np2`: `player_configs.num_plays` ([L582](backend/migrations/0001_initial.sql#L582)) on each player config. |
| 66 | `MAX_NUMBER_OF_DISPLAY_PLAYS` | `maxnumdplays` | option | Stored | `player_configs.num_plays_recorded` ([L585](backend/migrations/0001_initial.sql#L585)) on each player config. **Run-wide in MAGPIE but stored per player and never checked for agreement: see [Fix 1](#fix-1-plays-recorded-and-plies-recorded-are-run-wide-in-a-games-job).** |
| 67 | `NUMBER_OF_SMALL_PLAYS` | `numsmallplays` | option | Not stored | A setting of the interactive `endgame` / `peg` commands. A games or game-pairs player's solves take theirs from the per-player options (`eplies1`, `pegbag1`, … below), which this one does not set. |
| 68 | `MAX_ITERATIONS` | `iterations` | option | Stored (per-player form) | Global form of `i1`/`i2`: `player_configs.max_iterations` ([L587](backend/migrations/0001_initial.sql#L587)) on each player config. |
| 69 | `MOVEGEN_LIMIT` | `movegenlimit` | option | Not stored | A cap on a whole command's move generations, across its threads: a debugging and benchmarking budget for the CLI. birdtest never sends it; a task's budget is per player and per move (`movegens_per_move`, below). |
| 70 | `STOP_COND_PCT` | `scondition` | option | Stored (per-player form) | Global form of `sc1`/`sc2`: `player_configs.stopping_pct` ([L588](backend/migrations/0001_initial.sql#L588)) on each player config. MAGPIE's `none` is the same as `threshold = 'none'`, which birdtest does allow. |
| 71 | `INFERENCE_MARGIN` | `imargin` | option | Stored (per-player form) | Global form of `im1`/`im2`: `player_configs.inference_margin` ([L601](backend/migrations/0001_initial.sql#L601)) on each player config. |
| 72 | `MOVEGEN_MARGIN` | `mmargin` | option | Stored | `player_configs.movegen_margin` ([L612](backend/migrations/0001_initial.sql#L612)) on each player config. Run-wide in MAGPIE; job creation requires both players to agree on it. |
| 73 | `MIN_PLAY_ITERATIONS` | `minplayiterations` | option | Stored (per-player form) | Global form of `mi1`/`mi2`: `player_configs.min_play_iterations` ([L598](backend/migrations/0001_initial.sql#L598)) on each player config. |
| 74 | `USE_GAME_PAIRS` | `gp` | option | Stored | `job_type` ([L382](backend/migrations/0001_initial.sql#L382)) `game_pairs` (MAGPIE `config.c:9200`) |
| 75 | `USE_SMALL_PLAYS` | `sp` | option | Not stored | Endgame move-list format. `contribute` resets it to false (MAGPIE `config.c:9296`). |
| 76 | `SIM_WITH_INFERENCE` | `sinfer` | option | Stored (per-player form) | Global form of `si1`/`si2`: `player_configs.use_inference` ([L589](backend/migrations/0001_initial.sql#L589)) on each player config. **Opening-rack jobs force it off: see [Fix 2](#fix-2-opening-rack-jobs-ignore-inference).** |
| 77 | `USE_HEAT_MAP` | `useheatmap` | option | Not stored | Records heat-map data only. `contribute` resets it to false. |
| 78 | `WRITE_BUFFER_SIZE` | `wb` | option | Not stored | I/O buffer for autoplay's file recorders. `contribute` returns JSON, so this changes no result. |
| 79 | `HUMAN_READABLE` | `hr` | option | Not stored | Terminal display only; changes no result. `contribute` sets it to false. |
| 80 | `SHOW_MISTAKES` | `mistakes` | option | Not stored | Only `analyze` reads it; display only. |
| 81 | `RANDOM_SEED` | `seed` | option | Recorded | Per task, not a setting: `tasks.seed` ([L862](backend/migrations/0001_initial.sql#L862)), copied to `game_requests.seed` ([L1024](backend/migrations/0001_initial.sql#L1024)) and `leave_requests.seed` ([L1041](backend/migrations/0001_initial.sql#L1041)). An opening-rack task analyses rack *i* with seed + *i*. |
| 82 | `NUMBER_OF_THREADS` | `threads` | option | Not stored | Worker-local (the contributor's settings file). Results don't depend on it: `contribute` gives each game its own thread (per-game parallelism). |
| 83 | `PRINT_INTERVAL` | `pfrequency` | option | Not stored | Terminal display only; changes no result. `contribute` resets it to 0. |
| 84 | `EXEC_MODE` | `mode` | option | Not stored | CLI sync/async mode. |
| 85 | `TT_FRACTION_OF_MEM` | `ttfraction` | option | Not stored | Worker-local; doesn't change what a task computes. It also sizes the endgame transposition table a run's endgame and pre-endgame solves share: it changes how fast a solve runs, not what birdtest asks for. |
| 86 | `TIME_LIMIT` | `tlim` | option | Stored (per-player form) | Global form of `tl1`/`tl2`: `player_configs.time_limit_secs` ([L590](backend/migrations/0001_initial.sql#L590)) on each player config. |
| 87 | `SAMPLING_RULE` | `sr` | option | Stored (per-player form) | Global form of `sa1`/`sa2`: `player_configs.sampling_rule` ([L600](backend/migrations/0001_initial.sql#L600)) on each player config. |
| 88 | `THRESHOLD` | `threshold` | option | Stored (per-player form) | Global form of `th1`/`th2`: `player_configs.threshold` ([L599](backend/migrations/0001_initial.sql#L599)) on each player config. |
| 89 | `CUTOFF` | `cutoff` | option | Stored | `jobs.sim_cutoff` ([L426](backend/migrations/0001_initial.sql#L426)) |
| 90 | `UTILITY_W_WINPCT` | `uwin` | option | Stored (per-player form) | Global form of `uwin1`/`uwin2`: `player_configs.utility_w_winpct` ([L602](backend/migrations/0001_initial.sql#L602)) on each player config. |
| 91 | `UTILITY_W_SPREAD` | `uspread` | option | Stored (per-player form) | Global form of `uspread1`/`uspread2`: `player_configs.utility_w_spread` ([L603](backend/migrations/0001_initial.sql#L603)) on each player config. |
| 92 | `UTILITY_SPREAD_SCALE` | `uspreadscale` | option | Stored (per-player form) | Global form of `uspreadscale1`/`uspreadscale2`: `player_configs.utility_spread_scale` ([L604](backend/migrations/0001_initial.sql#L604)) on each player config. |
| 93 | `LOAD` | `load` | command | Not stored | Interactive CLI command; no task runs it. |
| 94 | `NEW_GAME` | `newgame` | command | Not stored | Interactive CLI command; no task runs it. |
| 95 | `EXPORT` | `export` | command | Not stored | Interactive CLI command; no task runs it. |
| 96 | `COMMIT` | `commit` | command | Not stored | Interactive CLI command; no task runs it. |
| 97 | `TOP_COMMIT` | `tcommit` | command | Not stored | Interactive CLI command; no task runs it. |
| 98 | `CHALLENGE` | `challenge` | command | Not stored | Interactive CLI command; no task runs it. |
| 99 | `UNCHALLENGE` | `unchallenge` | command | Not stored | Interactive CLI command; no task runs it. |
| 100 | `OVERTIME` | `overtimepenalty` | command | Not stored | Interactive CLI command; no task runs it. (Applies a penalty to a loaded game's history.) |
| 101 | `SWITCH_NAMES` | `switchnames` | command | Not stored | Interactive CLI command; no task runs it. |
| 102 | `SHOW_GAME` | `shgame` | command | Not stored | Interactive CLI command; no task runs it. |
| 103 | `SHOW_MOVES` | `shmoves` | command | Not stored | Interactive CLI command; no task runs it. |
| 104 | `SHOW_INFERENCE` | `shinference` | command | Not stored | Interactive CLI command; no task runs it. |
| 105 | `SHOW_ENDGAME` | `shendgame` | command | Not stored | Interactive CLI command; no task runs it. |
| 106 | `SHOW_PEG` | `shpeg` | command | Not stored | Interactive CLI command; no task runs it. |
| 107 | `SHOW_HEAT_MAP` | `heatmap` | command | Not stored | Interactive CLI command; no task runs it. |
| 108 | `NEXT` | `next` | command | Not stored | Interactive CLI command; no task runs it. |
| 109 | `PREVIOUS` | `previous` | command | Not stored | Interactive CLI command; no task runs it. |
| 110 | `GOTO` | `goto` | command | Not stored | Interactive CLI command; no task runs it. |
| 111 | `NOTE` | `note` | command | Not stored | Interactive CLI command; no task runs it. |
| 112 | `CNOTE` | `cnote` | command | Not stored | Interactive CLI command; no task runs it. |
| 113 | `PRINT_BOARDS` | `printboards` | option | Not stored | Terminal display only; changes no result. |
| 114 | `BOARD_COLOR` | `boardcolor` | option | Not stored | Terminal display only; changes no result. |
| 115 | `BOARD_TILE_GLYPHS` | `boardtiles` | option | Not stored | Terminal display only; changes no result. |
| 116 | `BOARD_BORDER` | `boardborder` | option | Not stored | Terminal display only; changes no result. |
| 117 | `BOARD_COLUMN_LABEL` | `boardcolumns` | option | Not stored | Terminal display only; changes no result. |
| 118 | `ON_TURN_MARKER` | `onturnmarker` | option | Not stored | Terminal display only; changes no result. |
| 119 | `ON_TURN_COLOR` | `onturncolor` | option | Not stored | Terminal display only; changes no result. |
| 120 | `ON_TURN_SCORE_STYLE` | `onturnscore` | option | Not stored | Terminal display only; changes no result. |
| 121 | `PRETTY` | `pretty` | option | Not stored | Terminal display only; changes no result. |
| 122 | `PRINT_ON_FINISH` | `printonfinish` | option | Not stored | Terminal display only; changes no result. `contribute` sets it to false. |
| 123 | `SHOW_PROMPT` | `shprompt` | option | Not stored | Terminal display only; changes no result. |
| 124 | `SAVE_SETTINGS` | `savesettings` | option | Not stored | CLI session behaviour; changes no result. |
| 125 | `AUTOSAVE_GCG` | `autosavegcg` | option | Not stored | CLI session behaviour; changes no result. |
| 126 | `FG_REQUIRED` | `fgrequired` | option | Not stored | Whether `newgame` needs a filename; CLI only. |
| 127 | `SHOW_GAME_WITH_MOVES` | `shwithmoves` | option | Not stored | Terminal display only; changes no result. |
| 128 | `P1_SIM_PLIES` | `pl1` | option | Stored | `player_configs.num_plies` ([L578](backend/migrations/0001_initial.sql#L578)) on each player config |
| 129 | `P2_SIM_PLIES` | `pl2` | option | Stored | `player_configs.num_plies` ([L578](backend/migrations/0001_initial.sql#L578)) on each player config |
| 130 | `P1_NUM_PLAYS` | `np1` | option | Stored | `player_configs.num_plays` ([L582](backend/migrations/0001_initial.sql#L582)) on each player config |
| 131 | `P2_NUM_PLAYS` | `np2` | option | Stored | `player_configs.num_plays` ([L582](backend/migrations/0001_initial.sql#L582)) on each player config |
| 132 | `P1_STOP_COND_PCT` | `sc1` | option | Stored | `player_configs.stopping_pct` ([L588](backend/migrations/0001_initial.sql#L588)) on each player config |
| 133 | `P2_STOP_COND_PCT` | `sc2` | option | Stored | `player_configs.stopping_pct` ([L588](backend/migrations/0001_initial.sql#L588)) on each player config |
| 134 | `P1_MAX_ITERATIONS` | `i1` | option | Stored | `player_configs.max_iterations` ([L587](backend/migrations/0001_initial.sql#L587)) on each player config |
| 135 | `P2_MAX_ITERATIONS` | `i2` | option | Stored | `player_configs.max_iterations` ([L587](backend/migrations/0001_initial.sql#L587)) on each player config |
| 136 | `P1_MIN_PLAY_ITERATIONS` | `mi1` | option | Stored | `player_configs.min_play_iterations` ([L598](backend/migrations/0001_initial.sql#L598)) on each player config |
| 137 | `P2_MIN_PLAY_ITERATIONS` | `mi2` | option | Stored | `player_configs.min_play_iterations` ([L598](backend/migrations/0001_initial.sql#L598)) on each player config |
| 138 | `P1_SIM_WITH_INFERENCE` | `si1` | option | Stored | `player_configs.use_inference` ([L589](backend/migrations/0001_initial.sql#L589)) on each player config |
| 139 | `P2_SIM_WITH_INFERENCE` | `si2` | option | Stored | `player_configs.use_inference` ([L589](backend/migrations/0001_initial.sql#L589)) on each player config |
| 140 | `P1_TIME_LIMIT` | `tl1` | option | Stored | `player_configs.time_limit_secs` ([L590](backend/migrations/0001_initial.sql#L590)) on each player config (must be 0 for a simmer; see [Notes](#lower-priority-notes)) |
| 141 | `P2_TIME_LIMIT` | `tl2` | option | Stored | `player_configs.time_limit_secs` ([L590](backend/migrations/0001_initial.sql#L590)) on each player config (must be 0 for a simmer; see [Notes](#lower-priority-notes)) |
| 142 | `MOVE_BUDGET` | `movebudget` | option | Stored (per-player form) | Global form of `mb1`/`mb2`: `player_configs.movegens_per_move` on each player config |
| 143 | `P1_MOVE_BUDGET` | `mb1` | option | Stored | `player_configs.movegens_per_move` on each player config: the move generations the player may spend choosing one move (its inference, simulation and solving together), null for none |
| 144 | `P2_MOVE_BUDGET` | `mb2` | option | Stored | `player_configs.movegens_per_move` on each player config, as `mb1` |
| 145 | `P1_PLAY_CHOOSER_TIME` | `pc1` | option | Not stored | Turns on PlayChooser (timed play). `contribute` resets it to -1 (off) before every task (MAGPIE `config.c:8444`): timed games are not reproducible from the seed, so game pairs would mean nothing. Deliberately omitted. |
| 146 | `P2_PLAY_CHOOSER_TIME` | `pc2` | option | Not stored | Turns on PlayChooser (timed play). `contribute` resets it to -1 (off) before every task (MAGPIE `config.c:8444`): timed games are not reproducible from the seed, so game pairs would mean nothing. Deliberately omitted. |
| 147 | `OVERTIME_PENALTY_POINTS` | `otpenalty` | option | Not stored | Only read by a PlayChooser clock, which `contribute` always turns off (see `pc1`/`pc2`). |
| 148 | `OVERTIME_PERIOD` | `otperiod` | option | Not stored | Only read by a PlayChooser clock, which `contribute` always turns off (see `pc1`/`pc2`). |
| 149 | `P1_THRESHOLD` | `th1` | option | Stored | `player_configs.threshold` ([L599](backend/migrations/0001_initial.sql#L599)) on each player config |
| 150 | `P2_THRESHOLD` | `th2` | option | Stored | `player_configs.threshold` ([L599](backend/migrations/0001_initial.sql#L599)) on each player config |
| 151 | `P1_SAMPLING_RULE` | `sa1` | option | Stored | `player_configs.sampling_rule` ([L600](backend/migrations/0001_initial.sql#L600)) on each player config |
| 152 | `P2_SAMPLING_RULE` | `sa2` | option | Stored | `player_configs.sampling_rule` ([L600](backend/migrations/0001_initial.sql#L600)) on each player config |
| 153 | `P1_UTILITY_W_WINPCT` | `uwin1` | option | Stored | `player_configs.utility_w_winpct` ([L602](backend/migrations/0001_initial.sql#L602)) on each player config |
| 154 | `P2_UTILITY_W_WINPCT` | `uwin2` | option | Stored | `player_configs.utility_w_winpct` ([L602](backend/migrations/0001_initial.sql#L602)) on each player config |
| 155 | `P1_UTILITY_W_SPREAD` | `uspread1` | option | Stored | `player_configs.utility_w_spread` ([L603](backend/migrations/0001_initial.sql#L603)) on each player config |
| 156 | `P2_UTILITY_W_SPREAD` | `uspread2` | option | Stored | `player_configs.utility_w_spread` ([L603](backend/migrations/0001_initial.sql#L603)) on each player config |
| 157 | `P1_UTILITY_SPREAD_SCALE` | `uspreadscale1` | option | Stored | `player_configs.utility_spread_scale` ([L604](backend/migrations/0001_initial.sql#L604)) on each player config |
| 158 | `P2_UTILITY_SPREAD_SCALE` | `uspreadscale2` | option | Stored | `player_configs.utility_spread_scale` ([L604](backend/migrations/0001_initial.sql#L604)) on each player config |
| 159 | `P1_INFERENCE_MARGIN` | `im1` | option | Stored | `player_configs.inference_margin` ([L601](backend/migrations/0001_initial.sql#L601)) on each player config |
| 160 | `P2_INFERENCE_MARGIN` | `im2` | option | Stored | `player_configs.inference_margin` ([L601](backend/migrations/0001_initial.sql#L601)) on each player config |
| 161 | `P1_ENDGAME_PLIES` | `eplies1` | option | Stored | `player_configs.endgame_plies` ([L624](backend/migrations/0001_initial.sql#L624)) on each player config (0 solves nothing, the pre-endgame included) |
| 162 | `P2_ENDGAME_PLIES` | `eplies2` | option | Stored | `player_configs.endgame_plies` ([L624](backend/migrations/0001_initial.sql#L624)) on each player config (0 solves nothing, the pre-endgame included) |
| 163 | `P1_PEG_MAX_BAG` | `pegbag1` | option | Stored | `player_configs.peg_max_bag` ([L625](backend/migrations/0001_initial.sql#L625)) on each player config |
| 164 | `P2_PEG_MAX_BAG` | `pegbag2` | option | Stored | `player_configs.peg_max_bag` ([L625](backend/migrations/0001_initial.sql#L625)) on each player config |
| 165 | `P1_PEG_TOP_K` | `pegtopk1` | option | Stored | `player_configs.peg_stage_top_k` ([L627](backend/migrations/0001_initial.sql#L627)) on each player config |
| 166 | `P2_PEG_TOP_K` | `pegtopk2` | option | Stored | `player_configs.peg_stage_top_k` ([L627](backend/migrations/0001_initial.sql#L627)) on each player config |
| 167 | `P1_PEG_STRIDE` | `pegstride1` | option | Stored | `player_configs.peg_scenario_stride` ([L628](backend/migrations/0001_initial.sql#L628)) on each player config |
| 168 | `P2_PEG_STRIDE` | `pegstride2` | option | Stored | `player_configs.peg_scenario_stride` ([L628](backend/migrations/0001_initial.sql#L628)) on each player config |
| 169 | `P1_PEG_PESSIMISTIC` | `pegpess1` | option | Stored | `player_configs.peg_opp_model` ([L629](backend/migrations/0001_initial.sql#L629)) on each player config (`'pessimistic'` for true) |
| 170 | `P2_PEG_PESSIMISTIC` | `pegpess2` | option | Stored | `player_configs.peg_opp_model` ([L629](backend/migrations/0001_initial.sql#L629)) on each player config (`'pessimistic'` for true) |
| 171 | `P1_PEG_NESTED` | `pegnested1` | option | Stored | `player_configs.peg_nested` ([L630](backend/migrations/0001_initial.sql#L630)) on each player config |
| 172 | `P2_PEG_NESTED` | `pegnested2` | option | Stored | `player_configs.peg_nested` ([L630](backend/migrations/0001_initial.sql#L630)) on each player config |
| 173 | `PEG_NESTED_CAND_CAPS` | `pegncaps` | option | Stored | `player_configs.peg_nested_cand_caps` ([L632](backend/migrations/0001_initial.sql#L632)) on each player config. One option for both players on the CLI; birdtest states it per player. |
| 174 | `PEG_NESTED_DEPTH` | `pegndepth` | option | Stored | `player_configs.peg_nested_max_depth` ([L633](backend/migrations/0001_initial.sql#L633)) on each player config. One option for both players on the CLI; birdtest states it per player. |
| 175 | `PEG_NESTED_STRIDES` | `pegnstrides` | option | Stored | `player_configs.peg_nested_strides` ([L634](backend/migrations/0001_initial.sql#L634)) on each player config. One option for both players on the CLI; birdtest states it per player. |
| 176 | `MULTI_THREADING_MODE` | `mtmode` | option | Stored | `job_game_config.threading_mode` ([L777](backend/migrations/0001_initial.sql#L777)) and `job_game_pair_config.threading_mode` ([L813](backend/migrations/0001_initial.sql#L813)), one per job, `igp` (the default) or `pgp`, stated on every games and pairs request as `threading_mode`. It changes results only when a player simulates: `igp` gives one game's simulation every thread, which makes an iteration-bounded simulation reproducible. Opening-rack and leave requests state none. `contribute` resets it to `pgp` before every task (MAGPIE `config.c:9295`, `config_contribute_reset_shared_settings`), then a games or pairs task takes it from the request, `igp` when absent (`config.c:9355`, `config_contribute_apply_threading_mode`). |
| 177 | `ANALYZE` | `analyze` | command | Not stored | Interactive CLI command; no task runs it. |
| 178 | `VERSION` | `version` | command | Recorded | Not a setting. Each claim records the worker's version in `task_claims.magpie_version` ([L932](backend/migrations/0001_initial.sql#L932)); each job sets a floor in `jobs.min_magpie_*` ([L441](backend/migrations/0001_initial.sql#L441)). |
| 179 | `BUILDERS` | `builders` | command | Recorded | Not a setting. The server asks its own MAGPIE and records the answer in `derived_data.builder` ([L314](backend/migrations/0001_initial.sql#L314)). |

### Rollout search and the static opening (MAGPIE 0.2.0)

MAGPIE main added the rollout finish, LAMC, RLAMC and the static opening after
the commit the list above counts, and `contribute` forced them off until
birdtest stated them (migration `0005_rollout_search.sql`, contract in
[`rollout_search.rs`](backend/src/rollout_search.rs)). Each is now stored and
stated on every request it applies to, and a job that turns any of them on
needs a MAGPIE floor of at least 0.2.0. Defaults are in
[`magpie_defaults.rs`](backend/src/magpie_defaults.rs), each beside the MAGPIE
constant it copies; bounds are the CLI's (`config_load_lamc`,
`config_load_rlamc`, `config_load_rollout_search`).

| MAGPIE argument(s) | Status | birdtest |
|---|---|---|
| `sfinish`, `sfinish1`, `sfinish2` | Stored | `player_configs.sim_finish`, null for a static player. `false` unless the config says otherwise: the CLI's default is on, but every simmer before 0.2.0 played with it off (`contribute` forced it), so the backfill and the default keep that |
| `lamc`, `lamc1`, `lamc2` | Stored | `player_configs.lamc` (JSONB) `enabled`, null for a static player |
| `lamcpool`, `lamckeep`, `lamcseed`, `lamcshallow`, `lamcrounds`, `lamcstable`, `lamcexplore`, `lamcuniverse`, `lamcevaluated`, `lamcmaxbag`, `lamcfinal`, `lamcfinalstatic`, `lamcrefine`, `lamctwins`, `lamclength`, `lamcbeta`, `lamcfeatures` | Stored | `player_configs.lamc`'s `pool_size`, `keep`, `seed_plays`, `shallow_samples`, `max_rounds`, `stable_rounds`, `explore_share`, `max_universe`, `max_evaluated`, `max_bag`, `num_finalists`, `static_finalists`, `refine`, `skip_twins`, `length_scale`, `ucb_beta`, `features` (lower-case names). Run-wide on the CLI; birdtest states them per player, and only when that player's LAMC is on. With RLAMC on too, `max_rounds` and `max_evaluated` default to 24 and 256, as the CLI sets them. The CLI does not hold `keep` to `pool_size` (`lamc.c` clamps it), so neither does birdtest |
| `rlamc`, `rlamc1`, `rlamc2` | Stored | `player_configs.rlamc` (JSONB) `enabled`, null for a static player; on, a simmer's `min_play_iterations` defaults to 50 (`RLAMC_DEFAULT_SIM_MIN_PLAY_ITERATIONS`) rather than 500 |
| `rlamcdepth`, `rlamcpeg` | Stored | `player_configs.rlamc`'s `depth` (1 to 4) and `pre_endgame` |
| `rlamcplies`, `rlamck`, `rlamcsamples`, `rlamchorizon`, `rlamcmargin`, `rlamccache`, `rlamcsearch`, `rlamcpool`, `rlamcrounds`, `rlamcfinish` | Stored | Each of `player_configs.rlamc`'s `levels`, one per depth: `last_ply`, `num_candidates`, `num_samples`, `horizon_plies`, `margin`, `decision_cache`, `search` (`lamc` or `topk`), `pool_size`, `rounds`, `finish`. The CLI takes up to `depth` levels and repeats the last; birdtest states exactly `depth` |
| `apstaticbag` | Stored | `job_game_config.autoplay_static_bag` and `job_game_pair_config.autoplay_static_bag`, 0 (never) by default and at most 100 (the CLI takes up to 1000, but no bag holds more than 100 tiles), stated on every games and pairs request. Opening-rack and leave requests state none |

The time-limit default RLAMC sets on the CLI (180 seconds) does not apply: a
simmer's `time_limit_secs` is always 0 in birdtest, so its results do not
depend on the machine that ran it.

### Opening books and inference carry-over (MAGPIE 0.2.0)

MAGPIE main also added opening books and inference carry-over. A player may
open with a book (migration `0006_opening_book.sql`, contract in
[`opening_book.rs`](backend/src/opening_book.rs)); carry-over is not a setting
yet, and `contribute` plays every task with it off, as every job so far was
played.

| MAGPIE argument(s) | Status | birdtest |
|---|---|---|
| `book`, `book1`, `book2` | Stored | `player_configs.opening_book`, null for none, for any player of a games or pairs job: the published book for the config's lexicon, pinned at creation by release, sha256 and size. Stated per player as `opening_book` (the book's name) |
| `obook` | Derived | `contribute` loads the book a player names, once its bytes match the `book` file the claim pins; one book a game, so a job's two players with books have the same one |
| `icarry` | Forced off | MAGPIE's default is on, but no job so far was played with it: `contribute` turns it off in every task until birdtest can state it |

### PlayChooser, steering and the data tables (MAGPIE 0.3.0)

`contribute` takes these from a request since MAGPIE 0.3.0 (migration
`0008_play_chooser.sql`, contract in
[`play_chooser.rs`](backend/src/play_chooser.rs)). They are for the players of
games and pairs jobs, and a job with a player that uses any needs a floor of at
least 0.3.0. This replaces what the list above says of `pc1` and `pc2`.

| MAGPIE argument(s) | Status | birdtest |
|---|---|---|
| `pc1`, `pc2` | Stored, on a budget | `player_configs.play_chooser` (JSONB, null for any other player). Not the option's seconds, which would make a player as strong as its machine: a task's PlayChooser spends `movegens_per_move` (`mb1`/`mb2`), which such a player must have. `book` names the opening book it plays where the contributor has one; it is not pinned |
| `isteer` | Stored | `player_configs.inference_steer` (JSONB) `enabled`, null for a static or PlayChooser player. Off unless the config says otherwise, whatever MAGPIE's default |
| `isteerracks`, `isteerrollouts`, `isteerbag` | Stored | `player_configs.inference_steer`'s `racks`, `rollouts` and `max_bag`, stated when it is on |
| `pat`, `pat1`, `pat2` | Stored | `player_configs.pat_id`, null for none |
| `inftemps`, `inftemps1`, `inftemps2` | Stored | `player_configs.inftemp_id`, null for none; only for a player that infers. With one, `im1`/`im2` is not read |
| `pegadjust`, `pegadjust1`, `pegadjust2` | Stored | `player_configs.pegadjust_id`, null for none |
| `otpenalty`, `otperiod` | Not stored | Read only by a PlayChooser clock, which a task's PlayChooser does not have |

## Settings birdtest accounts for incorrectly

All of these are covered by a column. What was wrong is how the column was
checked or shown:

- **Fix 1** could make a job record different data from what its page says.
- **Fixes 2 and 3** affected display only.
- **Fix 4** was an optional addition, not a bug.

**All four are implemented.** Each section below describes the problem as it
was, then the fix as built.

### Fix 1: Plays recorded and plies recorded are run-wide in a games job

**Status: implemented** -- steps 1 to 4 below (`A-ADMIN-26`, `F-SET-1`).
Step 5's query is kept for reference; nothing is in production to run it on.

**The problem.** `maxnumdplays` (`num_plays_recorded`) and `shplies`
(`num_plies_recorded`) are stored per player
([L579](backend/migrations/0001_initial.sql#L579),
[L585](backend/migrations/0001_initial.sql#L585)). In MAGPIE, however, each is
a single run-wide value:

- The games executor sets both from **player 1 only** (`config.c:9261–9270`).
- Both seats then read those values: `config.c:4079` for the capture cap, and
  `config.c:4169` and `config.c:4183` for plies.

The server handles them differently again
([jobs/mod.rs:733–741](backend/src/jobs/mod.rs#L733-L741)):

- It keeps player 1's `num_plays_recorded`.
- It keeps the larger of the two players' `num_plies_recorded`. That larger
  value never takes effect, because the worker never reports more plies than
  player 1's value.

Job creation compares the players' `movegen_margin` and win% model, but not
these two.

**The effect.** Take a games or game-pairs job with `capture_positions` on,
where player 2 states a different `num_plays_recorded` or a larger
`num_plies_recorded` than player 1:

- Player 2's positions are captured using player 1's numbers.
- The job page still shows player 2's own values as if they were applied.

With capture off, a games job never reads either value.

**The fix.** This needs no migration.

1. **Refuse the mismatch at job creation.** In
   [`validate_capture_play_cap`](backend/src/routes/admin.rs#L1822), which only
   runs when capture is on, refuse a job whose two configs differ on
   `num_plays_recorded` or `num_plies_recorded`. Use the field
   `capture_positions` and model the check on the `movegen_margin` check in
   [`validate_shared_player_options`](backend/src/routes/admin.rs#L1771).
   Add a test next to the existing capture tests.
2. **Simplify the server's ply cap.** In
   [jobs/mod.rs:737–741](backend/src/jobs/mod.rs#L737-L741), replace
   `player1.num_plies_recorded.max(player2.num_plies_recorded)` with player 1's
   value. Once step 1 is in place, the two values are always equal.
3. **Mark the values as unused when capture is off.**
   [`unusedPlayerSettings`](frontend/src/lib/jobSettings.ts#L336) should take
   the whole `JobConfig` instead of just the job type. For a games or pairs job
   with `capture_positions` off, it should mark `Plays recorded` and
   `Plies recorded` as unused. Update the caller in
   [JobSettings.svelte:45](frontend/src/lib/components/JobSettings.svelte#L45)
   and add cases to `jobSettings.test.ts`.
4. **Update the schema comment.** The comment above `movegen_margin`
   ([L599–605](backend/migrations/0001_initial.sql#L599-L605)) explains which
   per-player columns are really run-wide. Add these two, noting that for them
   it applies only to games and game-pairs jobs.
5. **Find existing jobs that are affected:**

   ```sql
   SELECT j.id, j.title, 'games' AS kind
   FROM jobs j
   JOIN job_game_config c ON c.job_id = j.id
   JOIN player_configs p1 ON p1.id = c.player1_config_id
   JOIN player_configs p2 ON p2.id = c.player2_config_id
   WHERE c.capture_positions
     AND (p1.num_plays_recorded <> p2.num_plays_recorded
          OR p1.num_plies_recorded <> p2.num_plies_recorded)
   UNION ALL
   SELECT j.id, j.title, 'game_pairs'
   FROM jobs j
   JOIN job_game_pair_config c ON c.job_id = j.id
   JOIN player_configs p1 ON p1.id = c.player1_config_id
   JOIN player_configs p2 ON p2.id = c.player2_config_id
   WHERE c.capture_positions
     AND (p1.num_plays_recorded <> p2.num_plays_recorded
          OR p1.num_plies_recorded <> p2.num_plies_recorded);
   ```

**Alternative.** MAGPIE could cap each seat by its own player's values. That
fixes the cause rather than refusing the setup, but it needs a MAGPIE release
and a higher version floor.

### Fix 2: Opening-rack jobs ignore inference

**Status: implemented** (`F-SET-1`).

**The problem.** The opening-rack executor forces `sim_with_inference` off
(`config.c:9032–9034`), because an opening rack has no previous play to infer
from. A simming config still stores `use_inference` and `inference_margin`;
the CHECK at [L642](backend/migrations/0001_initial.sql#L642) requires them.
The job page then shows "Inference: yes", and the search summary
([`playerSummary`](frontend/src/lib/jobSettings.ts#L125)) says "inference".

**The fix.** This is UI only. The columns have to stay, because the same
config can also be used in a games job.

- In [`unusedPlayerSettings`](frontend/src/lib/jobSettings.ts#L336), add an
  opening-rack set that contains `Inference` and `Inference margin`.
- Have `playerSummary` drop "inference" when it describes an opening-rack
  job's player.

### Fix 3: Leave jobs store a sim cutoff they never send

**Status: implemented** -- the row is hidden, and with Fix 4 a leave job that
states a cutoff is refused (`I-JOB-14f`). The column stays `NOT NULL`.

**The problem.** [`jobs.sim_cutoff`](backend/migrations/0001_initial.sql#L426)
is `NOT NULL` for every job. However, the leave-generation request has no
`sim_cutoff`, and MAGPIE's leave path doesn't read one (`config.c:9665`,
`states_cutoff=false`). The job page still listed "Sim cutoff" among a leave
job's settings.

**The fix.** Hide the row for leave jobs; the list below already does this.
You could also make the column nullable with
`CHECK ((job_type = 'leave_generation') = (sim_cutoff IS NULL))`, but that
adds a migration for little gain.

### Fix 4 (optional addition): bingo bonus and sim cutoff can't be set

**Status: implemented** -- both are optional fields of a job, validated as
below, on the job form beside the board, and bingo bonus is a row of the
job's settings next to Board (`A-ADMIN-27`, `I-JOB-14f`). A negative bonus is refused.

**The situation.** Both columns exist, and every request states them. However,
[`CreateJobBody`](backend/src/routes/admin.rs#L1164) has no field for either,
and [`create_job`](backend/src/routes/admin.rs#L1407-L1410) always writes
MAGPIE's defaults (50 and 0.005). The schema covers them, but no admin can
change them.

**To add them:**

1. Add two optional fields to `CreateJobBody`.
2. Validate them the way MAGPIE does:
   - `sim_cutoff` must be finite and within 0–100.
   - `bingo_bonus` must fit in an `i32`; also refusing negative values is
     probably sensible.
3. Bind `unwrap_or(magpie_defaults::…)`.
4. Add both inputs to the job form under its advanced settings.
5. Leave out `sim_cutoff` for leave jobs (see Fix 3).

If bingo bonus becomes settable, list it in the job list below, next to
Board.

### Lower-priority notes

These are limits rather than bugs. None of them needs a change today.

- **Integer width of `max_iterations` and `min_play_iterations`.** Both are
  `INT` ([L587](backend/migrations/0001_initial.sql#L587),
  [L598](backend/migrations/0001_initial.sql#L598)), but MAGPIE stores them
  as `uint64`. That caps them at 2,147,483,647. MAGPIE's own default of
  10¹² doesn't fit, but birdtest requires an explicit budget anyway. If a
  larger budget is ever needed, widen both to `BIGINT`.
- **`min_play_iterations` of 0.** The API requires at least 1; MAGPIE
  accepts 0.
- **`time_limit_secs`.** The column
  ([L590](backend/migrations/0001_initial.sql#L590)) is `INT`, while MAGPIE
  takes fractional seconds. The API requires 0 for a simmer, because a time
  limit makes results depend on hardware. A static player stores NULL, so the
  column is always 0 or NULL. Keep it anyway: MAGPIE requires the key for
  every simmer.
- **Margin precision.** MAGPIE stores `movegen_margin` and `inference_margin`
  in thousandths of a point (`double_to_equity`). A value finer than 0.001 is
  rounded on the worker, so two configs that differ only past the third
  decimal play identically. If you want them to look different only when
  they play differently, round to three decimals when creating the config.
- **Text columns without CHECK constraints.** `recorder_type`,
  `sort_strategy`, `threshold`, `sampling_rule` and `jobs.variant` are only
  validated in `admin.rs`. A CHECK constraint on each would stop a restored or
  hand-written row from holding a value that every worker refuses.

## Job settings, in display order

This is one ordered list for every job type, and the job page shows it so
([`jobSettings`](frontend/src/lib/jobSettings.ts)). A job shows only the rows
that apply to it, every one of them: the Job settings card has no "All
settings" toggle. Every label is in Title Case, and the job creation form uses
the same names.

| # | Setting | Shown for | Column(s) | MAGPIE argument |
|---:|---|---|---|---|
| 1 | Type ("Opening Rack Analysis", "Games", "Game Pairs", "Leave Generation") | all | `jobs.job_type` | `autoplay` / `gp` / `leavegen` / rack analysis |
| 2 | Variant | all | `jobs.variant` | `var` |
| 3 | Letter Distribution | all | `jobs.letterdist_id` | `ld` |
| 4 | Board | all | `jobs.layout_id` | `bdn` |
| 5 | Bingo Bonus | all | `jobs.bingo_bonus` | `bb` |
| 6 | Games To Play / Pairs To Play (with the significance test: Maximum Games / Maximum Pairs) | games, pairs | `max_games` / `max_pairs` | `autoplay` total |
| 7 | Significance Test ("no", or "yes (95%)" with its confidence) | games, pairs | `test_enabled`, `confidence_pct` | n/a |
| 8 | Position Recorder ("yes", "no", or "yes (first divergences)") | games, pairs | `capture_positions`, `capture_first_divergence` | `autoplay` recorder `positions`, or `divergentpositions` |
| 9 | Max Passes Per Rack | opening racks | `max_results_per_rack` | n/a (birdtest reissues the racks) |
| 10 | Win By ("—" at a maximum of 1) | opening racks | `win_margin` | n/a |
| 11 | Reanalyse Top Moves ("—" at a maximum of 1) | opening racks | `reissue_top_moves` | the request's `candidates` (MAGPIE 0.1.5) |
| 12 | Generations | leave | `cardinality(target_rack_counts)` | `leavegen` |
| 13 | Target Per Rack | leave | `target_rack_counts` | `leavegen` targets |
| 14 | Sim Cutoff ("not used" where no player simulates by itself: PlayChooser reads none) | games, pairs, opening racks | `jobs.sim_cutoff` | `cutoff` |
| 14a | Static Opening ("no", or "until bag ≤ 10") | games, pairs | `autoplay_static_bag` | `apstaticbag` (MAGPIE 0.2.0) |
| 15 | Minimum Games / Minimum Pairs | games, pairs with the test on | `min_games` / `min_pairs` | n/a |
| 16 | Games Per Task / Pairs Per Task | games, pairs, leave | `games_per_batch` / `pairs_per_batch` / `num_iterations` | `autoplay <num_games>`; leave: game cap per task |
| 17 | Racks Per Task | opening racks, leave | `racks_per_batch` / `racks_per_task` | `rack` batch; `leave_requests.forced_racks` |
| 18 | Oldest MAGPIE | all | `jobs.min_magpie_*` | `version` (compared at claim) |

So a games job without a test and an opening-rack job show 11 rows (a games
job with one, 12), and a leave job shows 10. An
opening-rack job's rack space and rack size (`total_racks`, `rack_size`) are
stored and sent, but no longer shown. Its three consensus rows are the only settings a job can change after
it is created (`PATCH /api/admin/jobs/:id/consensus`, the admin page's
Consensus card).

Compared with the groups the page showed before, this order made five
changes:

- **Bingo Bonus joined the rules**, next to Board, once Fix 4 made it
  settable: it is a rule of every game the job plays.
- **Position Recorder joined how much the job plays.** It decides what data
  the job produces, and whether "Moves Recorded" means anything (Fix 1).
- **The significance test is one row.** Significance Test says whether the
  test runs and at what confidence ("yes (95%)"). It replaced an SPRT row
  ("Elo H0 → H1") and its α and β rows when the match test replaced the SPRT,
  and a separate Confidence % row after that.
- **A leave job's "Games Per Task" shares row 16** with the games batch size,
  which is the same kind of setting.
- **A leave job no longer shows Sim Cutoff** (Fix 3).

Allocation and status are not on this list. They are the job's state rather
than its settings, and the page header already shows them.

## Player settings, in display order

This is one ordered list, and the player tables show it so
([`PLAYER_ROWS`](frontend/src/lib/jobSettings.ts)). The table has one value
column per player: one for an opening-rack or leave job, two side by side for
a games or pairs job.
**Rows 1–9 are the key rows**, shown for every player whether or not it
simulates or solves. Rows 10–33 appear after clicking **All settings**.
Every label is in Title Case, and the player-config form uses the same names, with the MAGPIE argument beside each ("Move Recorder
(-r)", "Sorted By (-s)", "PEG Schedule (-pegtopk1)").

| # | Setting | Column | MAGPIE argument | Never read by |
|---:|---|---|---|---|
| 1 | Lexicon | `kwg_id` | `l1`/`l2` (`lex`) | n/a |
| 2 | Leaves | `klv_id` | `k1`/`k2` (`leaves`) | leave jobs |
| 3 | Sorted By | `sort_strategy` | `s1`/`s2` | n/a |
| 4 | Move Recorder | `recorder_type` | `r1`/`r2` | every job but an opening-rack static analysis |
| 4a | PlayChooser ("yes (CSW24 opening book if installed)", "yes" without a book, or "no"), a key row listed only when a player has it. Rows 5–9 then read "chosen per move" for that player | `play_chooser` | `pc1`/`pc2`, on `mb1`/`mb2` | opening-rack jobs; leave jobs (they refuse a player with it) |
| 5 | Moves Generated | `num_plays` | `np1`/`np2` (`numplays`) | leave jobs; games and pairs jobs that record no positions and have no simmer (a static player's list only holds the best move it plays) |
| 6 | Plies (0 = static) | `num_plies` | `pl1`/`pl2` (`plies`) | n/a |
| 7 | Uses Inference ("no" for a static player) | `use_inference` | `si1`/`si2` (`sinfer`) | static players, opening-rack jobs (Fix 2) |
| 7a | Steers Inference, a key row listed only when a player does | `inference_steer` | `isteer`, `isteer*` | the same as 4a |
| 8 | Uses Preendgame ("yes (bag ≤ 2)" or "no"; no without the endgame) | `peg_max_bag` | `pegbag1`/`pegbag2` | opening-rack jobs; leave jobs |
| 9 | Uses Endgame ("yes (6 plies)" or "no") | `endgame_plies` | `eplies1`/`eplies2` | opening-rack jobs; leave jobs (they refuse a player that solves) |
| 9a | Opening Book ("CSW24 (book-CSW24-20261206)", "CSW24 if installed" for a PlayChooser player's, or "none"), a key row listed only when a player has a pinned one | `opening_book` | `book1`/`book2` on `obook` | opening-rack jobs; leave jobs (they refuse a player with one) |
| 9b | PAT Weights, a key row listed only when a player has one, as the next two are | `pat_id` | `pat1`/`pat2` | the same as 4a |
| 9c | Inference Temperatures | `inftemp_id` | `inftemps1`/`inftemps2` | the same as 4a |
| 9d | Preendgame Adjustments | `pegadjust_id` | `pegadjust1`/`pegadjust2` | the same as 4a |
| 10 | Win % Model | `winpct_id` | `winpct` | static players |
| 11 | Maximum Total Iterations | `max_iterations` | `i1`/`i2` (`iterations`) | static players |
| 12 | Movegens per Move ("—" for no budget) | `movegens_per_move` | `mb1`/`mb2` (`movebudget`) | jobs where no player simulates or solves: a static player generates once a move |
| 13 | Stopping % | `stopping_pct` | `sc1`/`sc2` (`scondition`) | static players |
| 14 | Moves Recorded | `num_plays_recorded` | `maxnumdplays` | leave jobs; games/pairs jobs without capture (Fix 1) |
| 15 | Plies Recorded ("—" for a static player) | `num_plies_recorded` | `shplies` | leave jobs; games/pairs jobs without capture (Fix 1) |
| 16 | Minimum Iterations per Play | `min_play_iterations` | `mi1`/`mi2` (`minplayiterations`) | static players |
| 17 | Stopping Threshold Rule | `threshold` | `th1`/`th2` (`threshold`) | static players |
| 18 | Sampling Rule | `sampling_rule` | `sa1`/`sa2` (`sr`) | static players |
| 19 | Inference Margin | `inference_margin` | `im1`/`im2` (`imargin`) | static players, opening-rack jobs (Fix 2) |
| 20 | Win % Utility Weight | `utility_w_winpct` | `uwin1`/`uwin2` (`uwin`) | static players |
| 21 | Spread Utility Weight | `utility_w_spread` | `uspread1`/`uspread2` (`uspread`) | static players |
| 22 | Spread Utility Scale | `utility_spread_scale` | `uspreadscale1`/`uspreadscale2` (`uspreadscale`) | static players |
| 23 | Time Limit (Seconds) | `time_limit_secs` | `tl1`/`tl2` (`tlim`) | static players (always 0 for a simmer) |
| 23a | Rollout Finish | `sim_finish` | `sfinish1`/`sfinish2` | static players |
| 23b | LAMC, then its 17 settings ("LAMC Pool Size" ... "LAMC Features"), those listed only when a player has LAMC on | `lamc` | `lamc1`/`lamc2`, `lamc*` | static players; players with LAMC off |
| 23c | RLAMC, then its depth, pre-endgame and each level setting ("RLAMC Search", "RLAMC Last Ply", ...: every level's value in order, "lamc, topk"), those listed only when a player has RLAMC on | `rlamc` | `rlamc1`/`rlamc2`, `rlamc*` | static players; players with RLAMC off |
| 24 | Movegen Margin ("—" unless the recorder is `equity`) | `movegen_margin` | `mmargin` | every job but an opening-rack static analysis |
| 25 | PEG Schedule | `peg_stage_top_k` | `pegtopk1`/`pegtopk2` | players without the pre-endgame; opening-rack and leave jobs |
| 26 | PEG Stride | `peg_scenario_stride` | `pegstride1`/`pegstride2` | the same |
| 27 | PEG Opponent | `peg_opp_model` | `pegpess1`/`pegpess2` | the same |
| 28 | Nested Lookahead | `peg_nested` | `pegnested1`/`pegnested2` | the same |
| 29 | Nested Caps | `peg_nested_cand_caps` | `pegncaps` | the same, and players without nested lookahead |
| 30 | Nested Depth | `peg_nested_max_depth` | `pegndepth` | the same |
| 31 | Nested Strides | `peg_nested_strides` | `pegnstrides` | the same |
| 32 | Wordmap | `use_wordmap` | `w1`/`w2` (`wmp`) | n/a |

`use_wit` (`wit1`/`wit2`, `wit`) and `use_rit` (`rit1`/`rit2`, `rit`) have no
row: the word and rack info tables are retired, the stored values have no
effect, and neither is shown nor counted as a difference between two
players.

How the "Never read by" column affects the display:

- A row that a job never reads is shown muted
  ([`unusedPlayerSettings`](frontend/src/lib/jobSettings.ts)): a leave job's
  set, an opening-rack job's (with the recorder and move-gen margin when its
  player simulates), and a games or pairs job's recorder and move-gen margin
  (autoplay generates with MAGPIE's own record type and a margin of 0), with
  its plays and plies recorded when it records no positions, and then its
  moves generated too when no player simulates.
- A simulation-only row (7, 10–12 and 15–22) shows "—" for a static player, and a
  pre-endgame row (24–30) shows "—" for a player that does not run it. So do
  Plies Recorded for a static player, which records no plies, and Movegen
  Margin unless the recorder keeps every move within the equity margin, the
  only recorder it bounds.
- When every player in the table is static, the simulation rows under All
  settings are left out instead of showing columns of dashes; Uses Inference,
  a key row, stays and shows "—". The key rows are shown for every player: a
  player that does not solve shows "no" for Uses Preendgame and Uses Endgame.

There is no "Search" summary row: it repeated rows 6–9, 11 and 12. The
search in a few words heads the table instead -- under each player's name in
a job's table, beside the name on a config's page, and in `playersLine` on
the job page -- leaving out what the job never reads.

Wordmap comes last. It only makes move generation faster: it is exact,
and checked against the hash pinned in `derived_data`. It does not change
which move is played.

## Coverage check

Every argument birdtest has to state appears in one of the two lists above.
That covers each row marked Stored, Stored (per-player form) or Run by a job
type:

| MAGPIE argument(s) | List row |
|---|---|
| `var` | Job 2 |
| `ld` | Job 3 |
| `bdn` | Job 4 |
| `bb` | Job 5 |
| `cutoff` | Job 15 |
| `gp` | Job 1 (job type `game_pairs`) |
| `autoplay` | Job 1, 6, 9, 17 |
| `leavegen` | Job 1, 13, 14, 17, 18 |
| `generate`, `simulate` | Job 1 (job type `opening_rack`); `simulate` also needs Player 3 > 0 |
| `rack` | Job 18 (the space and the rack size, `total_racks` and `rack_size`, are stored but not shown) |
| `l1`, `l2`, `lex` | Player 1 |
| `k1`, `k2`, `leaves` | Player 2 |
| `pl1`, `pl2`, `plies` | Player 3 |
| `np1`, `np2`, `numplays` | Player 4 |
| `s1`, `s2` | Player 5 |
| `winpct` | Player 6 |
| `i1`, `i2`, `iterations` | Player 7 |
| `sc1`, `sc2`, `scondition` | Player 8 |
| `si1`, `si2`, `sinfer` | Player 9 |
| `r1`, `r2` | Player 10 |
| `maxnumdplays` | Player 11 |
| `eplies1`, `eplies2` | Player 12 |
| `pegbag1`, `pegbag2` | Player 13 |
| `shplies` | Player 14 |
| `mi1`, `mi2`, `minplayiterations` | Player 15 |
| `th1`, `th2`, `threshold` | Player 16 |
| `sa1`, `sa2`, `sr` | Player 17 |
| `im1`, `im2`, `imargin` | Player 18 |
| `uwin1`, `uwin2`, `uwin` | Player 19 |
| `uspread1`, `uspread2`, `uspread` | Player 20 |
| `uspreadscale1`, `uspreadscale2`, `uspreadscale` | Player 21 |
| `tl1`, `tl2`, `tlim` | Player 22 |
| `sfinish1`, `sfinish2`, `sfinish` | Player 23a |
| `lamc1`, `lamc2`, `lamc`, `lamc*` | Player 23b |
| `rlamc1`, `rlamc2`, `rlamc`, `rlamc*` | Player 23c |
| `apstaticbag` | Job 14a |
| `book1`, `book2`, `book` | Player 9a |
| `pc1`, `pc2` | Player 4a |
| `isteer`, `isteer*` | Player 7a |
| `pat1`, `pat2`, `pat` | Player 9b |
| `inftemps1`, `inftemps2`, `inftemps` | Player 9c |
| `pegadjust1`, `pegadjust2`, `pegadjust` | Player 9d |
| `mmargin` | Player 23 |
| `pegtopk1`, `pegtopk2` | Player 24 |
| `pegstride1`, `pegstride2` | Player 25 |
| `pegpess1`, `pegpess2` | Player 26 |
| `pegnested1`, `pegnested2` | Player 27 |
| `pegncaps` | Player 28 |
| `pegndepth` | Player 29 |
| `pegnstrides` | Player 30 |
| `w1`, `w2`, `wmp` | Player 31 |
| `rit1`, `rit2`, `rit` | Retired: stored (`use_rit`), not displayed |
| `wit1`, `wit2`, `wit` | Retired: stored (`use_wit`), not displayed |

The **Recorded** rows are not settings, so they appear in neither list:

- **`seed`** is required on every request. The scheduler assigns it per task:
  games start at 1 and advance by the batch size, an opening-rack task uses
  its rack index, and a leave task draws one at random. It belongs on a
  task's page.
- **`version`, `builders`, `convert`** are record-keeping, not settings.
