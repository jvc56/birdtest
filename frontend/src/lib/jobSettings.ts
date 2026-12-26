/**
 * A job's configuration (`GET /api/jobs/:id/config`) and a player config's
 * as their pages show them: tables of the settings that matter most -- the
 * key rows -- with every setting a toggle away. A job's own settings are one
 * ordered list; its players' are another table, side by side.
 */
import type { JobType } from '$lib/api';
import { computeTime, jobTypeLabel, targetsText } from '$lib/format';
import { STEER_NUMBERS, isStatic, usesSimCutoff, type InferenceSteer, type PlayChooser } from '$lib/playChooser';
import {
  LAMC_FLAGS,
  LAMC_NUMBERS,
  RLAMC_LEVEL_NUMBERS,
  rolloutSummary,
  type Lamc,
  type LamcSettings,
  type OpeningBook,
  type Rlamc,
  type RlamcLevel
} from '$lib/rolloutSearch';

export interface PlayerSettings {
  /** Its part in a job ("player 1"); absent for a config read on its own. */
  role?: string;
  id: string;
  name: string;
  lexicon: string;
  leaves: string;
  win_pct: string | null;
  recorder_type: string;
  sort_strategy: string;
  num_plies: number;
  num_plies_recorded: number;
  num_plays: number;
  num_plays_recorded: number;
  max_iterations: number | null;
  stopping_pct: number | null;
  use_inference: boolean | null;
  time_limit_secs: number | null;
  /** The move generations the player may spend choosing one move; null is no budget. */
  movegens_per_move: number | null;
  use_wordmap: boolean;
  /** Retired (MAGPIE dropped the rack info table): stored, with no effect, and not shown. */
  use_rit: boolean;
  /** Retired (MAGPIE dropped the word info table): stored, with no effect, and not shown. */
  use_wit: boolean;
  min_play_iterations: number | null;
  threshold: string | null;
  sampling_rule: string | null;
  inference_margin: number | null;
  utility_w_winpct: number | null;
  utility_w_spread: number | null;
  utility_spread_scale: number | null;
  movegen_margin: number;
  /** 0 solves nothing; the pre-endgame needs it above 0 too. */
  endgame_plies: number;
  peg_max_bag: number;
  /** Null unless the pre-endgame runs. */
  peg_stage_top_k: number[] | null;
  peg_scenario_stride: number | null;
  peg_opp_model: string | null;
  peg_nested: boolean | null;
  /** Null unless nested lookahead is on. */
  peg_nested_cand_caps: number[] | null;
  peg_nested_max_depth: number | null;
  peg_nested_strides: number[] | null;
  /**
   * How a simmer's rollouts choose their plays (MAGPIE 0.2.0): null for a
   * static player; each search `{ enabled: false }` or on with every setting.
   */
  sim_finish: boolean | null;
  lamc: Lamc | null;
  rlamc: Rlamc | null;
  /** The opening book it opens each game with (MAGPIE 0.2.0), or null. */
  opening_book: OpeningBook | null;
  /**
   * Set for a player whose every move PlayChooser picks (MAGPIE 0.3.0): it has
   * no plies and no search settings of its own, only what PlayChooser reads.
   */
  play_chooser: PlayChooser | null;
  /** Whether a simmer steers its inferences; null for any other player. */
  inference_steer: InferenceSteer | null;
  /** The data tables a simmer or PlayChooser player reads, by name, or null. */
  pat: string | null;
  inference_temperatures: string | null;
  peg_adjust: string | null;
}

/** A player config as anyone may read it (`GET /api/player-configs`). */
export interface PublicPlayerConfig extends PlayerSettings {
  cloned_from_id: string | null;
  created_at: string;
}

export interface JobConfig {
  job: {
    id: string;
    /** What the admin called it, and its name: the title and its players. */
    title: string;
    name: string;
    job_type: JobType;
    variant: string;
    letter_distribution: string;
    layout: string;
    bingo_bonus: number;
    sim_cutoff: number;
    min_magpie_version: string;
    /** The longest one of the job's tasks may run, in seconds. */
    max_task_seconds: number;
  };
  games?: {
    unit: 'game' | 'pair';
    per_batch: number;
    /** Off, the job plays `max_units` and stops; the test's settings are unused. */
    test_enabled: boolean;
    min_units: number;
    max_units: number;
    /** The significance test's confidence, in percent. */
    confidence_pct: number;
    capture_positions: boolean;
    /** Game pairs: only each pair's first divergence is kept. */
    capture_first_divergence: boolean;
    /**
     * How MAGPIE spends a task's threads: `igp` gives them all to one game's
     * simulation, `pgp` plays games in parallel. Matters only to a simmer.
     */
    threading_mode: 'igp' | 'pgp';
    /**
     * Until the bag holds this many tiles or fewer, both players play the
     * top static-equity play (MAGPIE 0.2.0); 0 is never.
     */
    autoplay_static_bag: number;
  };
  opening_racks?: {
    racks_per_batch: number;
    rack_size: number;
    total_racks: number;
    /** See `lib/consensus.ts`: one analysis per rack when the most is 1. */
    max_results_per_rack: number;
    /** How many of a rack's first-pass moves its later analyses rank. */
    reissue_top_moves: number;
    /** The lead over the runner-up, in rank-1 finishes, that settles a rack. */
    win_margin: number;
  };
  /** Its lexicon and wordmap setting are its player's, in `players`. */
  leave_generation?: {
    num_iterations: number;
    /** One occurrence target per generation, in order; its length is the generation count. */
    target_rack_counts: number[];
    racks_per_task: number;
  };
  players: PlayerSettings[];
}

type Value = string | number | boolean | null | undefined;

/** A setting as shown: blank is "—", a flag yes or no, a number grouped. */
export function show(value: Value): string {
  if (value === null || value === undefined || value === '') return '—';
  if (typeof value === 'boolean') return value ? 'yes' : 'no';
  if (typeof value === 'number') return value.toLocaleString();
  return value;
}

/** Whether a player solves its endgames, and so perhaps its pre-endgames. */
const solves = (p: PlayerSettings) => p.endgame_plies > 0;

/** Whether PlayChooser picks a player's moves, and so how it searches for each. */
const chooses = (p: PlayerSettings) => !!p.play_chooser;

/** What a setting PlayChooser makes for itself shows for its player. */
const PER_MOVE = 'chosen per move';
/** `value` for any player but PlayChooser's. */
const unlessChosen =
  (value: (p: PlayerSettings) => string) =>
  (p: PlayerSettings): string =>
    chooses(p) ? PER_MOVE : value(p);

/** A player's data tables in a few words, in the order MAGPIE's docs list them; empty for none. */
function tableNames(p: PlayerSettings): string[] {
  const names: string[] = [];
  if (p.pat) names.push('PAT weights');
  if (p.inference_temperatures) names.push('inference temperatures');
  if (p.peg_adjust) names.push('pre-endgame adjustments');
  return names;
}

/** Whether a player solves its endgames, and to what depth. */
export function endgameText(p: PlayerSettings): string {
  return solves(p) ? `yes (${p.endgame_plies} plies)` : 'no';
}

/** Whether a player solves its pre-endgames: never without the endgame, which it needs. */
export function preEndgameText(p: PlayerSettings): string {
  return solves(p) && p.peg_max_bag > 0 ? `yes (bag ≤ ${p.peg_max_bag})` : 'no';
}

/**
 * How a player searches, in a few words: what tells two configs apart. Its
 * endgame and pre-endgame solving follow the rest of the game's search.
 * Settings named in `unused` (by row id) are left out: an opening-rack job's
 * player never infers, and only a games or pairs job reaches the end of a
 * game.
 */
export function playerSummary(p: PlayerSettings, unused: ReadonlySet<string> = NONE): string {
  let search: string;
  if (chooses(p)) {
    search = p.play_chooser?.book ? `PlayChooser, ${p.play_chooser.book} opening book if installed` : 'PlayChooser';
  } else if (isStatic(p)) {
    search = `static, by ${p.sort_strategy}`;
  } else {
    const parts = [`${p.num_plies}-ply sim`];
    // Equity is the usual sort, so only the other is worth saying.
    if (p.sort_strategy === 'score') parts.push('top plays by score');
    if (p.max_iterations !== null) parts.push(`${p.max_iterations.toLocaleString()} iterations`);
    if (p.stopping_pct !== null) parts.push(`stops at ${p.stopping_pct}%`);
    if (p.use_inference && !unused.has('use_inference')) {
      parts.push(p.inference_steer?.enabled ? 'steered inference' : 'inference');
    }
    const rollouts = rolloutSummary(p);
    if (rollouts) parts.push(rollouts);
    search = parts.join(', ');
  }
  const budget =
    p.movegens_per_move && !unused.has('movegens_per_move')
      ? [`${p.movegens_per_move.toLocaleString()} movegens a move`]
      : [];
  // Its first move, which comes before the rest of the game's search.
  const book = p.opening_book && !unused.has('opening_book') ? [`${p.opening_book.name} opening book`] : [];
  const tables = tableNames(p);
  if (tables.length) search += ` · ${tables.join(', ')}`;
  if (unused.has('endgame') || !solves(p)) return [...book, search, ...budget].join(' · ');
  const solving = [`${p.endgame_plies}-ply endgame`];
  if (p.peg_max_bag > 0) solving.push(`PEG ≤${p.peg_max_bag}`);
  return [...book, search, ...solving, ...budget].join(' · ');
}

/** One of a job's settings. `id` names the setting whatever its label says. */
export interface JobSetting {
  id: string;
  label: string;
  value: string;
}

const setting = (id: string, label: string, value: string): JobSetting => ({ id, label, value });

/**
 * The job's own settings and its type's, as one ordered list, all of them: a
 * job shows the rows that apply to it. First what the job is: its type; the
 * rules every game is played by -- variant, letter distribution, board, bingo
 * bonus; how much it plays -- a games job's target, its significance test and
 * whether it records positions, an opening-rack job's analyses per rack and
 * the agreement that settles a rack, a leave job's generations and each one's
 * target. Then the simulation cutoff, a games or pairs job's threading, the
 * test's minimum, batch sizes, the task time limit and the oldest
 * MAGPIE. A leave job's lexicon and wordmap are its player's, and shown with
 * it; it has no sim cutoff row, since it never simulates.
 */
export function jobSettings(c: JobConfig): JobSetting[] {
  const g = c.games;
  const o = c.opening_racks;
  const l = c.leave_generation;
  const units = g?.unit === 'pair' ? 'Pairs' : 'Games';
  const rows: JobSetting[] = [
    setting('type', 'Type', jobTypeLabel(c.job.job_type)),
    setting('variant', 'Variant', show(c.job.variant)),
    setting('letter_distribution', 'Letter Distribution', show(c.job.letter_distribution)),
    setting('board', 'Board', show(c.job.layout)),
    setting('bingo_bonus', 'Bingo Bonus', show(c.job.bingo_bonus))
  ];
  if (g) {
    // A job without a test stores the test's defaults, which it never reads:
    // shown, they would read as a test it runs.
    rows.push(
      g.test_enabled
        ? setting('max_units', `Maximum ${units}`, show(g.max_units))
        : setting('max_units', `${units} To Play`, show(g.max_units)),
      setting(
        'test_enabled',
        'Significance Test',
        g.test_enabled ? `yes (${show(g.confidence_pct)}%)` : 'no'
      ),
      setting(
        'capture_positions',
        'Position Recorder',
        g.capture_positions && g.capture_first_divergence ? 'yes (first divergences)' : show(g.capture_positions)
      )
    );
  }
  if (o) {
    rows.push(
      setting('max_results_per_rack', 'Max Passes Per Rack', show(o.max_results_per_rack)),
      // One analysis per rack settles each rack at its first: no agreement is
      // sought and nothing is reanalysed.
      setting('win_margin', 'Win By', o.max_results_per_rack > 1 ? show(o.win_margin) : '—'),
      setting('reissue_top_moves', 'Reanalyse Top Moves', o.max_results_per_rack > 1 ? show(o.reissue_top_moves) : '—')
    );
  }
  if (l) {
    rows.push(
      setting('generations', 'Generations', show(l.target_rack_counts.length)),
      setting('target_rack_counts', 'Target Per Rack', targetsText(l.target_rack_counts))
    );
  }
  // Stored for every such job, and read only by a player that simulates by itself.
  if (!l) rows.push(setting('sim_cutoff', 'Sim Cutoff', usesSimCutoff(c.players) ? show(c.job.sim_cutoff) : 'not used'));
  if (g) rows.push(setting('threading_mode', 'Threading', threadingText(g.threading_mode)));
  if (g) rows.push(setting('autoplay_static_bag', 'Static Opening', staticBagText(g.autoplay_static_bag)));
  if (g?.test_enabled) rows.push(setting('min_units', `Minimum ${units}`, show(g.min_units)));
  if (g) rows.push(setting('per_batch', `${units} Per Task`, show(g.per_batch)));
  if (l) rows.push(setting('num_iterations', 'Games Per Task', show(l.num_iterations)));
  if (o) rows.push(setting('racks_per_batch', 'Racks Per Task', show(o.racks_per_batch)));
  if (l) rows.push(setting('racks_per_task', 'Racks Per Task', show(l.racks_per_task)));
  rows.push(setting('max_task_seconds', 'Task Time Limit', timeLimitText(c.job.max_task_seconds)));
  rows.push(setting('min_magpie_version', 'Oldest MAGPIE', show(c.job.min_magpie_version)));
  return rows;
}

/** A job's task time limit, in its units and in the seconds it was set in: "1h (3,600 seconds)". */
export function timeLimitText(seconds: number): string {
  return `${computeTime(seconds)} (${seconds.toLocaleString()} seconds)`;
}

/** A games or pairs job's threading, spelt out as the job form names it. */
export function threadingText(mode: string): string {
  if (mode === 'igp') return 'Intra-game parallelism (all threads on one game)';
  if (mode === 'pgp') return 'Per-game parallelism (one game per thread)';
  return show(mode);
}

/** A games or pairs job's static opening: "no", or the bag it plays statically down to. */
export function staticBagText(bag: number): string {
  return bag > 0 ? `until bag ≤ ${bag}` : 'no';
}

/** A simmer's steering: "no", or its settings. */
export function steerText(steer: InferenceSteer | null): string {
  if (!steer?.enabled) return 'no';
  const [racks, rollouts, bag] = STEER_NUMBERS.map((f) => steer[f.key].toLocaleString());
  return `yes (${racks} racks, ${rollouts} rollouts, bag ≤ ${bag})`;
}

/** A player setting as the table lists it. */
interface PlayerRowSpec {
  /** Names the setting whatever its label says. */
  id: string;
  label: string;
  value: (p: PlayerSettings) => string;
  /** A key row: listed by "Key settings only"; the rest only under "All settings". */
  key?: true;
  /** A simmer's setting: "—" for any other player, hidden when none simulates. */
  sim?: true;
  /** One PlayChooser reads too: "—" for a static player, hidden when all are. */
  evaluates?: true;
  /** Listed only when one of the players has this on (a LAMC or RLAMC setting). */
  when?: (p: PlayerSettings) => boolean;
}

const list = (values: number[] | null) => (values ? values.join(', ') : '—');
const field =
  (k: keyof PlayerSettings) =>
  (p: PlayerSettings): string =>
    show(p[k] as Value);

const lamcOn = (p: PlayerSettings) => p.lamc?.enabled === true;
const rlamcOn = (p: PlayerSettings) => p.rlamc?.enabled === true;
const lamcValue =
  (k: keyof LamcSettings) =>
  (p: PlayerSettings): string => {
    if (!p.lamc?.enabled) return '—';
    const v = p.lamc[k];
    return Array.isArray(v) ? v.join(', ') : show(v);
  };
/** One RLAMC setting of every level, in level order. */
const levelValues =
  (k: keyof RlamcLevel) =>
  (p: PlayerSettings): string =>
    p.rlamc?.enabled ? p.rlamc.levels.map((level) => show(level[k])).join(', ') : '—';

/**
 * The rollout finish, LAMC and RLAMC (MAGPIE 0.2.0), simulation rows. A
 * search's own settings are listed only when one of the players has it on,
 * "—" for one that does not; an RLAMC level setting lists every level's
 * value in order.
 */
const ROLLOUT_ROWS: PlayerRowSpec[] = [
  { id: 'sim_finish', label: 'Rollout Finish', value: field('sim_finish'), sim: true },
  { id: 'lamc', label: 'LAMC', value: (p) => (p.num_plies === 0 ? '—' : show(lamcOn(p))), sim: true },
  ...LAMC_NUMBERS.map(
    (f): PlayerRowSpec => ({ id: `lamc_${f.key}`, label: `LAMC ${f.label}`, value: lamcValue(f.key), sim: true, when: lamcOn })
  ),
  ...LAMC_FLAGS.map(
    (f): PlayerRowSpec => ({ id: `lamc_${f.key}`, label: `LAMC ${f.label}`, value: lamcValue(f.key), sim: true, when: lamcOn })
  ),
  { id: 'lamc_features', label: 'LAMC Features', value: lamcValue('features'), sim: true, when: lamcOn },
  { id: 'rlamc', label: 'RLAMC', value: (p) => (p.num_plies === 0 ? '—' : show(rlamcOn(p))), sim: true },
  {
    id: 'rlamc_depth',
    label: 'RLAMC Depth',
    value: (p) => (p.rlamc?.enabled ? show(p.rlamc.depth) : '—'),
    sim: true,
    when: rlamcOn
  },
  {
    id: 'rlamc_pre_endgame',
    label: 'RLAMC Preendgame',
    value: (p) => (p.rlamc?.enabled ? show(p.rlamc.pre_endgame) : '—'),
    sim: true,
    when: rlamcOn
  },
  { id: 'rlamc_search', label: 'RLAMC Search', value: levelValues('search'), sim: true, when: rlamcOn },
  ...RLAMC_LEVEL_NUMBERS.map(
    (f): PlayerRowSpec => ({ id: `rlamc_${f.key}`, label: `RLAMC ${f.label}`, value: levelValues(f.key), sim: true, when: rlamcOn })
  ),
  { id: 'rlamc_decision_cache', label: 'RLAMC Decision Cache', value: levelValues('decision_cache'), sim: true, when: rlamcOn },
  { id: 'rlamc_finish', label: 'RLAMC Finish', value: levelValues('finish'), sim: true, when: rlamcOn }
];

/**
 * Every player setting, in the order a reader compares them: the files, how
 * it searches, what it keeps and whether it infers and solves the end of the
 * game first (the key rows, always shown), then the rest of each. A row that
 * does not apply to a player shows "—": inference for a static player, the
 * plies one records, and the move-gen margin of a recorder that keeps no
 * moves by equity.
 */
const PLAYER_ROWS: PlayerRowSpec[] = [
  { id: 'lexicon', label: 'Lexicon', value: field('lexicon'), key: true },
  { id: 'leaves', label: 'Leaves', value: field('leaves'), key: true },
  { id: 'sort_strategy', label: 'Sorted By', value: field('sort_strategy'), key: true },
  { id: 'recorder_type', label: 'Move Recorder', value: field('recorder_type'), key: true },
  {
    id: 'play_chooser',
    label: 'PlayChooser',
    value: (p) =>
      p.play_chooser ? (p.play_chooser.book ? `yes (${p.play_chooser.book} opening book if installed)` : 'yes') : 'no',
    key: true,
    // Listed only beside a player with one, as the book and the tables are.
    when: chooses
  },
  { id: 'num_plays', label: 'Moves Generated', value: unlessChosen(field('num_plays')), key: true },
  { id: 'num_plies', label: 'Plies', value: unlessChosen(field('num_plies')), key: true },
  { id: 'use_inference', label: 'Uses Inference', value: unlessChosen((p) => (p.use_inference ? 'yes' : 'no')), key: true },
  {
    id: 'inference_steer',
    label: 'Steers Inference',
    value: unlessChosen((p) => (isStatic(p) ? '—' : steerText(p.inference_steer))),
    key: true,
    when: (p) => p.inference_steer?.enabled === true
  },
  { id: 'pre_endgame', label: 'Uses Preendgame', value: unlessChosen(preEndgameText), key: true },
  { id: 'endgame', label: 'Uses Endgame', value: unlessChosen(endgameText), key: true },
  {
    id: 'opening_book',
    label: 'Opening Book',
    // PlayChooser's is not pinned: it plays on without it.
    value: (p) =>
      p.play_chooser?.book
        ? `${p.play_chooser.book} if installed`
        : p.opening_book
          ? `${p.opening_book.name} (${p.opening_book.release})`
          : 'none',
    key: true,
    // Listed only beside a player with one: most never have one.
    when: (p) => p.opening_book !== null
  },
  { id: 'pat', label: 'PAT Weights', value: (p) => p.pat ?? 'none', key: true, when: (p) => !!p.pat },
  {
    id: 'inference_temperatures',
    label: 'Inference Temperatures',
    value: (p) => p.inference_temperatures ?? 'none',
    key: true,
    when: (p) => !!p.inference_temperatures
  },
  {
    id: 'peg_adjust',
    label: 'Preendgame Adjustments',
    value: (p) => p.peg_adjust ?? 'none',
    key: true,
    when: (p) => !!p.peg_adjust
  },
  { id: 'win_pct', label: 'Win % Model', value: field('win_pct'), evaluates: true },
  { id: 'max_iterations', label: 'Maximum Total Iterations', value: field('max_iterations'), sim: true },
  // Any player's: a static one may state it too, though only a simmer or a
  // solver spends more than one generation a move (see unusedPlayerSettings).
  { id: 'movegens_per_move', label: 'Movegens per Move', value: field('movegens_per_move') },
  { id: 'stopping_pct', label: 'Stopping %', value: field('stopping_pct'), sim: true },
  { id: 'num_plays_recorded', label: 'Moves Recorded', value: field('num_plays_recorded') },
  {
    id: 'num_plies_recorded',
    label: 'Plies Recorded',
    value: (p) => (isStatic(p) ? '—' : show(p.num_plies_recorded))
  },
  { id: 'min_play_iterations', label: 'Minimum Iterations per Play', value: field('min_play_iterations'), sim: true },
  { id: 'threshold', label: 'Stopping Threshold Rule', value: field('threshold'), sim: true },
  { id: 'sampling_rule', label: 'Sampling Rule', value: field('sampling_rule'), sim: true },
  {
    id: 'inference_margin',
    label: 'Inference Margin',
    // With temperatures MAGPIE weighs every rack and reads no margin.
    value: (p) => (p.inference_temperatures ? 'not used' : show(p.inference_margin)),
    evaluates: true
  },
  { id: 'utility_w_winpct', label: 'Win % Utility Weight', value: field('utility_w_winpct'), evaluates: true },
  { id: 'utility_w_spread', label: 'Spread Utility Weight', value: field('utility_w_spread'), evaluates: true },
  { id: 'utility_spread_scale', label: 'Spread Utility Scale', value: field('utility_spread_scale'), evaluates: true },
  { id: 'time_limit_secs', label: 'Time Limit (Seconds)', value: field('time_limit_secs'), sim: true },
  ...ROLLOUT_ROWS,
  {
    id: 'movegen_margin',
    label: 'Movegen Margin',
    value: (p) => (p.recorder_type === 'equity' ? show(p.movegen_margin) : '—')
  },
  { id: 'peg_stage_top_k', label: 'PEG Schedule', value: (p) => list(p.peg_stage_top_k) },
  { id: 'peg_scenario_stride', label: 'PEG Stride', value: field('peg_scenario_stride') },
  { id: 'peg_opp_model', label: 'PEG Opponent', value: field('peg_opp_model') },
  { id: 'peg_nested', label: 'Nested Lookahead', value: field('peg_nested') },
  { id: 'peg_nested_cand_caps', label: 'Nested Caps', value: (p) => list(p.peg_nested_cand_caps) },
  { id: 'peg_nested_max_depth', label: 'Nested Depth', value: field('peg_nested_max_depth') },
  { id: 'peg_nested_strides', label: 'Nested Strides', value: (p) => list(p.peg_nested_strides) },
  // No `use_wit` or `use_rit` row: the word and rack info tables are retired
  // and the settings have no effect, so two players that differ only in them
  // do not differ.
  { id: 'use_wordmap', label: 'Wordmap', value: field('use_wordmap') }
];

/** A player setting: one value per player, and whether the players differ in it. */
export interface SettingRow {
  id: string;
  label: string;
  values: string[];
  differs: boolean;
  /** The config has it, and the job never reads it; absent when the job does. */
  unused?: true;
}

function row(id: string, label: string, values: string[]): SettingRow {
  return { id, label, values, differs: new Set(values).size > 1 };
}

/** Every endgame and pre-endgame row's id. */
const SOLVER_ROWS = [
  'endgame',
  'pre_endgame',
  'peg_stage_top_k',
  'peg_scenario_stride',
  'peg_opp_model',
  'peg_nested',
  'peg_nested_cand_caps',
  'peg_nested_max_depth',
  'peg_nested_strides'
];

const NONE: ReadonlySet<string> = new Set();

/**
 * What a leave job's bot never reads of its player, by row id: the leaves,
 * because every generation plays the KLV the server built from the one
 * before; the win% model and the moves generated, because it plays
 * statically (autoplay keeps only the best move a static player generates,
 * whatever its list holds); and what is kept of its moves -- the recorder,
 * the plays and plies recorded, and the move-gen margin that bounds an equity
 * recorder -- because it plays the best move and reports only the racks it
 * drew.
 */
const LEAVE_UNUSED: ReadonlySet<string> = new Set([
  'leaves',
  'win_pct',
  'num_plays',
  'recorder_type',
  'num_plays_recorded',
  'num_plies_recorded',
  'movegen_margin',
  // Only a games or pairs player opens with a book.
  'opening_book',
  // A leave game ends before the bag is small enough for either solver.
  ...SOLVER_ROWS
]);

/**
 * What an opening-rack job never reads of its player: an opening rack has no
 * previous play to infer from (MAGPIE turns inference off for it), and it is
 * analysed on an empty board, far from the endgame.
 */
const OPENING_RACK_UNUSED: ReadonlySet<string> = new Set([
  'use_inference',
  'inference_margin',
  // A book is what an opening-rack job makes, so its player never opens with one.
  'opening_book',
  ...SOLVER_ROWS
]);

/**
 * The recorder and the move-gen margin, which only an opening-rack static
 * analysis reads: autoplay generates every move of a games, pairs or leave job
 * with MAGPIE's own record type and a margin of 0, and an opening-rack simmer
 * ranks every play up to its candidate count whatever its recorder says.
 */
const RECORDER_ROWS = ['recorder_type', 'movegen_margin'];

/** What an opening-rack job whose player simulates never reads. */
const OPENING_RACK_SIM_UNUSED: ReadonlySet<string> = new Set([
  ...OPENING_RACK_UNUSED,
  ...RECORDER_ROWS
]);

/** What a games or pairs job that records positions never reads. */
const CAPTURED_UNUSED: ReadonlySet<string> = new Set(RECORDER_ROWS);

/**
 * What a games or pairs job that records no positions never reads: the plays
 * and plies recorded say what a captured position keeps, and nothing else.
 */
const UNCAPTURED_UNUSED: ReadonlySet<string> = new Set([
  ...RECORDER_ROWS,
  'num_plays_recorded',
  'num_plies_recorded'
]);

/**
 * What a games or pairs job that records no positions never reads when no
 * player simulates: a static player's moves generated only size the list
 * autoplay keeps its best move in, and only a captured position (or a
 * simmer's candidates) reads more of it.
 */
const UNCAPTURED_STATIC_UNUSED: ReadonlySet<string> = new Set([...UNCAPTURED_UNUSED, 'num_plays']);

/**
 * `unused`, and the movegen budget too when no player of the job can spend
 * it: only a simulation or a solve, PlayChooser's among them, generates more
 * than once a move.
 */
function withBudget(unused: ReadonlySet<string>, canSpend: boolean): ReadonlySet<string> {
  return canSpend ? unused : new Set([...unused, 'movegens_per_move']);
}

/** The player settings, by row id, that a job never reads. */
export function unusedPlayerSettings(c: JobConfig): ReadonlySet<string> {
  const simulates = c.players.some((p) => p.num_plies > 0);
  const solves = c.players.some((p) => p.endgame_plies > 0 || chooses(p));
  // A leave job refuses a player that solves, and an opening rack never
  // reaches a small bag: in either only a simulation can spend a budget.
  if (c.job.job_type === 'leave_generation') return withBudget(LEAVE_UNUSED, simulates);
  if (c.job.job_type === 'opening_rack') {
    return withBudget(simulates ? OPENING_RACK_SIM_UNUSED : OPENING_RACK_UNUSED, simulates);
  }
  if (c.games && !c.games.capture_positions) {
    // The rows are the job's, not each player's: a simmer's candidate count
    // is read, so the row stays live beside one.
    return withBudget(simulates ? UNCAPTURED_UNUSED : UNCAPTURED_STATIC_UNUSED, simulates || solves);
  }
  return withBudget(CAPTURED_UNUSED, simulates || solves);
}

function marked(rows: SettingRow[], unused: ReadonlySet<string>): SettingRow[] {
  // A setting the job never reads cannot tell its players apart, so it is
  // never marked as a difference.
  return rows.map((r) => (unused.has(r.id) ? { ...r, unused: true, differs: false } : r));
}

/**
 * The rows that apply to these players: every key row, and of the rest the
 * simulation rows only when one of them simulates (a static player shows "—"
 * in them beside a simmer), and those PlayChooser reads too beside its player.
 */
function rowsFor(players: PlayerSettings[], keyOnly: boolean, unused: ReadonlySet<string>): SettingRow[] {
  const simulates = players.some((p) => p.num_plies > 0);
  const evaluates = players.some((p) => !isStatic(p));
  return marked(
    PLAYER_ROWS.filter((spec) => !keyOnly || spec.key)
      .filter((spec) => (simulates || !spec.sim) && (evaluates || !spec.evaluates))
      .filter((spec) => !spec.when || players.some(spec.when))
      .map((spec) => row(spec.id, spec.label, players.map(spec.value))),
    unused
  );
}

/**
 * What a reader compares configs by first -- the files, the search, what is
 * kept, whether it infers and how the end of the game is solved -- one value
 * per player. `playerRows` has every setting. Rows whose ids are in `unused`
 * are marked so.
 */
export function keySettings(players: PlayerSettings[], unused = NONE): SettingRow[] {
  return rowsFor(players, true, unused);
}

/**
 * Every setting, one value per player, in the key rows' order with the rest
 * after them. Rows whose ids are in `unused` are marked so.
 */
export function playerRows(players: PlayerSettings[], unused = NONE): SettingRow[] {
  return rowsFor(players, false, unused);
}

/**
 * Every setting the players differ in, key or not, in `playerRows`' order:
 * what a reader of two configs is looking for. Empty for one player, or two
 * alike. A setting the job never reads (`unused`) is never a difference.
 */
export function differingSettings(players: PlayerSettings[], unused = NONE): SettingRow[] {
  return playerRows(players, unused).filter((r) => r.differs);
}

/**
 * What a player settings table lists: the settings the players differ in,
 * the key rows, or every one.
 */
export type SettingsMode = 'differences' | 'key' | 'all';

/** The rows a player settings table lists in `mode`. */
export function settingsFor(players: PlayerSettings[], mode: SettingsMode, unused = NONE): SettingRow[] {
  if (mode === 'differences') return differingSettings(players, unused);
  return mode === 'key' ? keySettings(players, unused) : playerRows(players, unused);
}
