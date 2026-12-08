/**
 * How a simming player's rollouts choose their plays (MAGPIE 0.1.6): the
 * rollout finish, LAMC and RLAMC, per player, and a games or pairs job's
 * `autoplay_static_bag`. The server checks every value against MAGPIE's CLI
 * bounds (`backend/src/rollout_search.rs`) and fills what a request leaves
 * out with MAGPIE's defaults; this module holds what the forms and the
 * settings tables need: the defaults the form shows, the bounds it holds an
 * input to, how a search reads in a table, and the floor a job using any of
 * them needs.
 */
import { versionAtLeast } from '$lib/consensus';

export interface LamcSettings {
  pool_size: number;
  keep: number;
  seed_plays: number;
  shallow_samples: number;
  max_rounds: number;
  stable_rounds: number;
  explore_share: number;
  max_universe: number;
  max_evaluated: number;
  max_bag: number;
  num_finalists: number;
  static_finalists: number;
  refine: boolean;
  skip_twins: boolean;
  length_scale: number;
  ucb_beta: number;
  features: string[];
}

/** `{"enabled": false}`, or on with every setting beside `enabled`. */
export type Lamc = { enabled: false } | ({ enabled: true } & LamcSettings);

export interface RlamcLevel {
  last_ply: number;
  num_candidates: number;
  num_samples: number;
  horizon_plies: number;
  margin: number;
  decision_cache: boolean;
  search: 'lamc' | 'topk';
  pool_size: number;
  rounds: number;
  finish: boolean;
}

export type Rlamc =
  | { enabled: false }
  | { enabled: true; depth: number; pre_endgame: boolean; levels: RlamcLevel[] };

/** The oldest MAGPIE that plays any of these: an older one ignores them. */
export const ROLLOUT_MIN_MAGPIE = '0.1.6';

/** Every play feature, as MAGPIE names them (`play_feature_get_name`). */
export const PLAY_FEATURES = [
  'score',
  'leave',
  'equity',
  'tiles',
  'type',
  'bagafter',
  'leaveshape',
  'leavedups',
  'location',
  'direction',
  'premium',
  'perimeter'
] as const;

/** `PLAY_FEATURE_DEFAULT_SET`: every feature but equity and leavedups. */
export const DEFAULT_FEATURES: readonly string[] = PLAY_FEATURES.filter(
  (f) => f !== 'equity' && f !== 'leavedups'
);

/** A numeric setting as the form offers it: its MAGPIE option, bounds and default. */
export interface NumberField<K extends string> {
  key: K;
  label: string;
  option: string;
  min: number;
  max: number;
  /** The default the server writes in when the field is left blank. */
  default: number;
  /** A decimal, not a whole number. */
  decimal?: true;
}

/**
 * LAMC's numeric settings, MAGPIE's bounds (`config_load_lamc`) and defaults
 * (`lamc_defs.h`). With RLAMC on the server's defaults for the rounds and the
 * surrogate are RLAMC's (24 and 256): see `lamcDefault`.
 */
export const LAMC_NUMBERS: NumberField<keyof LamcSettings>[] = [
  { key: 'pool_size', label: 'Pool Size', option: '-lamcpool', min: 2, max: 256, default: 16 },
  { key: 'keep', label: 'Keep', option: '-lamckeep', min: 1, max: 64, default: 4 },
  { key: 'seed_plays', label: 'Seed Plays', option: '-lamcseed', min: 1, max: 256, default: 12 },
  { key: 'shallow_samples', label: 'Shallow Samples', option: '-lamcshallow', min: 1, max: 1000, default: 4 },
  { key: 'max_rounds', label: 'Maximum Rounds', option: '-lamcrounds', min: 1, max: 1000, default: 12 },
  { key: 'stable_rounds', label: 'Stable Rounds', option: '-lamcstable', min: 1, max: 1000, default: 3 },
  { key: 'explore_share', label: 'Explore Share', option: '-lamcexplore', min: 0.01, max: 0.95, default: 0.3, decimal: true },
  { key: 'max_universe', label: 'Maximum Universe', option: '-lamcuniverse', min: 2, max: 100000, default: 100000 },
  { key: 'max_evaluated', label: 'Maximum Evaluated', option: '-lamcevaluated', min: 2, max: 2048, default: 128 },
  { key: 'max_bag', label: 'Maximum Bag', option: '-lamcmaxbag', min: 0, max: 1000, default: 1000 },
  { key: 'num_finalists', label: 'Finalists', option: '-lamcfinal', min: 0, max: 256, default: 0 },
  { key: 'static_finalists', label: 'Static Finalists', option: '-lamcfinalstatic', min: 0, max: 256, default: 10 },
  { key: 'length_scale', label: 'Length Scale', option: '-lamclength', min: 0.01, max: 100, default: 1.5, decimal: true },
  { key: 'ucb_beta', label: 'UCB Beta', option: '-lamcbeta', min: 0, max: 100, default: 1, decimal: true }
];

/** LAMC's switches and their defaults. */
export const LAMC_FLAGS: { key: 'refine' | 'skip_twins'; label: string; option: string; default: boolean }[] = [
  { key: 'refine', label: 'Refine', option: '-lamcrefine', default: true },
  { key: 'skip_twins', label: 'Skip Twins', option: '-lamctwins', default: true }
];

/** What the server writes in for a LAMC setting left blank, RLAMC on or off. */
export function lamcDefault(key: keyof LamcSettings, rlamcOn: boolean): number | undefined {
  if (rlamcOn && key === 'max_rounds') return 24;
  if (rlamcOn && key === 'max_evaluated') return 256;
  return LAMC_NUMBERS.find((f) => f.key === key)?.default;
}

/** One RLAMC level's numeric settings (`config_load_rlamc`, `rlamc_settings_set_defaults`). */
export const RLAMC_LEVEL_NUMBERS: NumberField<keyof RlamcLevel>[] = [
  { key: 'last_ply', label: 'Last Ply', option: '-rlamcplies', min: 0, max: 31, default: 1 },
  { key: 'num_samples', label: 'Samples', option: '-rlamcsamples', min: 1, max: 4096, default: 4 },
  { key: 'horizon_plies', label: 'Horizon Plies', option: '-rlamchorizon', min: 0, max: 16, default: 5 },
  { key: 'pool_size', label: 'Pool Size', option: '-rlamcpool', min: 2, max: 64, default: 8 },
  { key: 'rounds', label: 'Rounds', option: '-rlamcrounds', min: 1, max: 32, default: 3 },
  { key: 'num_candidates', label: 'Candidates', option: '-rlamck', min: 1, max: 64, default: 6 },
  { key: 'margin', label: 'Margin', option: '-rlamcmargin', min: 0, max: 1000, default: 30 }
];

/** RLAMC's most levels (`RLAMC_MAX_DEPTH`). */
export const RLAMC_MAX_DEPTH = 4;
/** With RLAMC on, the server's default per-play minimum (`RLAMC_DEFAULT_SIM_MIN_PLAY_ITERATIONS`). */
export const RLAMC_MIN_PLAY_ITERATIONS = 50;
/** The largest `autoplay_static_bag` a job takes. */
export const MAX_AUTOPLAY_STATIC_BAG = 100;

/**
 * The opening book a player opens each game with (MAGPIE 0.1.6), as its
 * config pins it: the published book for its lexicon, and what it was made
 * for. The server holds the list of published books.
 */
export interface OpeningBook {
  name: string;
  release: string;
  sha256: string;
  bytes: number;
  lexicon: string;
  letter_distribution: string;
  layout: string;
  bingo_bonus: number;
  variant: string;
}

/** The settings a player's rollouts are read from, as the server sends them. */
export interface RolloutPlayer {
  sim_finish: boolean | null;
  lamc: Lamc | null;
  rlamc: Rlamc | null;
  /** Not a rollout setting, but one MAGPIE 0.1.6 plays too; absent is none. */
  opening_book?: OpeningBook | null;
}

/** What of a player needs MAGPIE 0.1.6, in words; empty for none. */
export function newerBuildUses(p: RolloutPlayer): string[] {
  const uses: string[] = [];
  if (p.sim_finish) uses.push('rollout finish');
  if (p.lamc?.enabled) uses.push('LAMC');
  if (p.rlamc?.enabled) uses.push('RLAMC');
  if (p.opening_book) uses.push('opening book');
  return uses;
}

/**
 * Why a job with these players and static bag needs MAGPIE 0.1.6, or null
 * when it plays the same on an older build.
 */
export function rolloutFloorReason(
  players: (RolloutPlayer & { name: string })[],
  autoplayStaticBag: number
): string | null {
  const reasons: string[] = [];
  if (autoplayStaticBag > 0) reasons.push(`a static opening to bag ${autoplayStaticBag}`);
  for (const p of players) {
    const uses = newerBuildUses(p);
    if (uses.length) reasons.push(`${p.name}'s ${uses.join(' and ')}`);
  }
  return reasons.length ? [...new Set(reasons)].join(', ') : null;
}

/** Whether `floor` is too old for a job that needs MAGPIE 0.1.6. */
export function belowRolloutFloor(floor: string): boolean {
  return !versionAtLeast(floor, ROLLOUT_MIN_MAGPIE);
}

/** A player's rollout search in a few words, for a summary: '' when it uses none. */
export function rolloutSummary(p: RolloutPlayer): string {
  const parts: string[] = [];
  if (p.lamc?.enabled) parts.push('LAMC');
  if (p.rlamc?.enabled) parts.push(`RLAMC depth ${p.rlamc.depth}`);
  if (p.sim_finish) parts.push('rollout finish');
  return parts.join(', ');
}
