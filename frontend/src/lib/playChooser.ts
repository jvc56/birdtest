/**
 * PlayChooser players, steered inferences and the three small data tables
 * MAGPIE's strongest player reads (MAGPIE 0.3.0). The server checks and fills
 * in what a request states (`backend/src/play_chooser.rs`); this module holds
 * what the forms and the settings tables need: the bounds and defaults the
 * form shows, the tables that belong to a lexicon, what a player is called,
 * and the oldest MAGPIE a job needs for its players.
 */
import type { InputData } from '$lib/api';
import { versionAtLeast } from '$lib/consensus';
import { ROLLOUT_MIN_MAGPIE, rolloutFloorReason, type NumberField, type RolloutPlayer } from '$lib/rolloutSearch';

/** The oldest MAGPIE that plays any of this: an older one ignores it. */
export const PLAY_CHOOSER_MIN_MAGPIE = '0.3.0';

/** A player whose every move PlayChooser picks. */
export interface PlayChooser {
  /** The opening book it plays from where the contributor has it, or null for none. */
  book: string | null;
}

export interface SteerSettings {
  racks: number;
  rollouts: number;
  max_bag: number;
}

/** `{"enabled": false}`, or on with every setting beside `enabled`. */
export type InferenceSteer = { enabled: false } | ({ enabled: true } & SteerSettings);

/** Steering's settings, MAGPIE's bounds and defaults (`inference_defs.h`). */
export const STEER_NUMBERS: NumberField<keyof SteerSettings>[] = [
  { key: 'racks', label: 'Racks', option: '-isteerracks', min: 8, max: 4000, default: 500 },
  { key: 'rollouts', label: 'Rollouts', option: '-isteerrollouts', min: 1, max: 10000, default: 60 },
  { key: 'max_bag', label: 'Maximum Bag', option: '-isteerbag', min: 1, max: 1000, default: 20 }
];

/**
 * The smallest movegen budget steering may be given, as the server holds it:
 * four times the most it can take, which is eleven plays of each rack rolled
 * out two plies. A blank setting is its default.
 */
export function steerLeastBudget(racks: number | null, rollouts: number | null): number {
  const [byRacks, byRollouts] = STEER_NUMBERS;
  return (racks ?? byRacks.default) * (rollouts ?? byRollouts.default) * 11 * 2 * 4;
}

/** The ids of the tables that go with a lexicon and leaves, '' for one there is none of. */
export interface TableChoice {
  pat: string;
  inftemp: string;
  pegadjust: string;
}

/**
 * The tables PlayChooser is built to use with a player's files: the PAT
 * weights and pre-endgame adjustments of its lexicon and the temperatures of
 * its leaves, as MAGPIE names them. Of several imports of one, the first
 * listed (the newest), as the form picks its other files.
 */
export function tablesFor(files: InputData[], kwgId: string, klvId: string): TableChoice {
  const name = (id: string) => files.find((f) => f.id === id)?.name;
  const [lexicon, leaves] = [name(kwgId), name(klvId)];
  const find = (role: InputData['role'], wanted: string | undefined) =>
    files.find((f) => f.role === role && f.name === wanted)?.id ?? '';
  return {
    pat: find('pat', lexicon),
    inftemp: find('inftemp', leaves && `${leaves}_inftemp`),
    pegadjust: find('pegadjust', lexicon && `${lexicon}_pegadjust`)
  };
}

/** What decides which kind of player one is. */
export interface PlayerKind {
  num_plies: number;
  play_chooser?: PlayChooser | null;
}

/** Whether a player plays the top move of its list: no simulation, no PlayChooser. */
export function isStatic(p: PlayerKind): boolean {
  return p.num_plies === 0 && !p.play_chooser;
}

/** Which kind of player one is, in a word or two: a player with no plies is not always static. */
export function playerKind(p: PlayerKind): string {
  if (p.play_chooser) return 'PlayChooser';
  return p.num_plies > 0 ? `${p.num_plies}-ply sim` : 'static';
}

/** The settings MAGPIE 0.3.0 is needed for, as an admin reads a player config. */
export interface NewerPlayer {
  play_chooser?: PlayChooser | null;
  inference_steer?: InferenceSteer | null;
  pat_id?: string | null;
  inftemp_id?: string | null;
  pegadjust_id?: string | null;
}

/**
 * Whether any of these players simulates by itself, the only kind a job's
 * simulation cutoff is for: PlayChooser always simulates with none.
 */
export function usesSimCutoff(players: PlayerKind[]): boolean {
  return players.some((p) => p.num_plies > 0 && !p.play_chooser);
}

/** The tiles in an English bag once both players have drawn their first racks. */
const FIRST_TURN_BAG = 86;

/**
 * Why a job cannot give these players this static opening, or null when it
 * can. The opening is played before PlayChooser is asked for a move, so one
 * that covers the first turn leaves PlayChooser's book unused. The server
 * counts the tiles of the job's own distribution.
 */
export function staticOpeningConflict(players: (NewerPlayer & { name: string })[], staticBag: number): string | null {
  const player = staticBag > 0 && staticBag < FIRST_TURN_BAG && players.find((p) => p.play_chooser?.book);
  return player
    ? `${player.name} opens with PlayChooser's ${player.play_chooser!.book} opening book, which a static opening would leave unused: set this to 0, or choose a player without the book.`
    : null;
}

/** What of a player needs MAGPIE 0.3.0, in the server's words; empty for none. */
export function playChooserUses(p: NewerPlayer): string[] {
  const uses: string[] = [];
  if (p.play_chooser) uses.push('PlayChooser');
  if (p.inference_steer?.enabled) uses.push('steered inference');
  if (p.pat_id) uses.push('PAT weights');
  if (p.inftemp_id) uses.push('inference temperatures');
  if (p.pegadjust_id) uses.push('pre-endgame adjustments');
  return uses;
}

/**
 * Why this player can only play games and game pairs, or null when it can be
 * in any job: MAGPIE plays an opening rack or a leave game without any of it.
 */
export function gamesOnlyConflict(p: NewerPlayer & { name: string }): string | null {
  const uses = playChooserUses(p);
  return uses.length ? `${p.name} plays with ${uses.join(' and ')}, which only games and game-pairs jobs do.` : null;
}

/**
 * The oldest MAGPIE a job with these players and static opening needs, and
 * what needs it; null when any build plays it the same.
 */
export function neededMagpie(
  players: (RolloutPlayer & NewerPlayer & { name: string })[],
  autoplayStaticBag: number
): { version: string; reason: string } | null {
  const reasons = players
    .map((p) => ({ name: p.name, uses: playChooserUses(p) }))
    .filter((p) => p.uses.length)
    .map((p) => `${p.name}'s ${p.uses.join(' and ')}`);
  if (reasons.length) return { version: PLAY_CHOOSER_MIN_MAGPIE, reason: [...new Set(reasons)].join(', ') };
  const reason = rolloutFloorReason(players, autoplayStaticBag);
  return reason ? { version: ROLLOUT_MIN_MAGPIE, reason } : null;
}

/** Whether `floor` is older than a job needs. */
export function belowNeeded(floor: string, needed: { version: string } | null): boolean {
  return needed !== null && !versionAtLeast(floor, needed.version);
}

/** A floor the job form raised: what it was, and what to. */
export interface RaisedFloor {
  from: string;
  to: string;
}

/**
 * The job form's floor once what its players need has changed. One that was
 * raised for the players before goes back first, unless it was edited since:
 * no worker is offered a job whose floor is above every release. Then it is
 * raised to what the players need now, when it is older.
 */
export function moveFloor(
  floor: string,
  raised: RaisedFloor | null,
  needed: { version: string } | null
): { floor: string; raised: RaisedFloor | null } {
  const from = raised && floor === raised.to ? raised.from : floor;
  if (needed && from && belowNeeded(from, needed)) {
    return { floor: needed.version, raised: { from, to: needed.version } };
  }
  return { floor: from, raised: null };
}
