/**
 * Stepping through a saved game on a job's page: which turn a button goes to,
 * and what the page shows there. The server sends a game's turns in order
 * (`GET /api/jobs/:id/games/...`), and a pair's two games as two lists.
 */
import type { SavedGames, SavedPosition } from '$lib/api';

/** The four buttons beside the turn. */
export type Step = 'start' | 'previous' | 'next' | 'end';

/** The turns saved of one of the loaded games; empty when it is not among them. */
function turnsOf(loaded: SavedGames | null, gameIndex: number): SavedPosition[] {
  return loaded?.games.find((g) => g.game_index === gameIndex)?.positions ?? [];
}

/** Whether `loaded` is the game (or pair) `position` is of. */
export function holds(loaded: SavedGames | null, position: SavedPosition): boolean {
  return loaded?.task_id === position.task_id && turnsOf(loaded, position.game_index).length > 0;
}

/**
 * Where in its loaded game a position is: how far the buttons can go either
 * way, and the game's last turn, counted from 1. Before the game is loaded
 * only a first turn is known to have nothing before it.
 */
export function placeIn(
  loaded: SavedGames | null,
  position: SavedPosition
): { atStart: boolean; atEnd: boolean; lastTurn: number | null } {
  if (!holds(loaded, position)) return { atStart: position.turn_number === 0, atEnd: false, lastTurn: null };
  const turns = turnsOf(loaded, position.game_index);
  const at = turns.findIndex((p) => p.turn_number === position.turn_number);
  return {
    atStart: at <= 0,
    atEnd: at === turns.length - 1,
    lastTurn: turns[turns.length - 1].turn_number + 1
  };
}

/**
 * A turn of a loaded game as the panel shows a position: in a game-pairs job
 * beside the pair's other game at the same turn, null when that game has
 * none there.
 */
export function turnAt(loaded: SavedGames, gameIndex: number, at: number, paired: boolean): SavedPosition | null {
  const position = turnsOf(loaded, gameIndex)[at];
  if (!position) return null;
  if (!paired) return position;
  const partner = turnsOf(loaded, gameIndex ^ 1).find((p) => p.turn_number === position.turn_number) ?? null;
  return { ...position, partner };
}

/** The turn `step` goes to from `from`, in the same game; the end it is at when there is none further. */
export function stepFrom(loaded: SavedGames, from: SavedPosition, step: Step, paired: boolean): SavedPosition | null {
  const turns = turnsOf(loaded, from.game_index);
  const at = turns.findIndex((p) => p.turn_number === from.turn_number);
  const last = turns.length - 1;
  const to = { start: 0, previous: Math.max(at - 1, 0), next: Math.min(at + 1, last), end: last }[step];
  return turnAt(loaded, from.game_index, to, paired);
}

/** Whether an element, or one it is in, is wider inside than out and scrolls: an arrow key moves it. */
function scrollsSideways(target: Partial<HTMLElement> | null): boolean {
  for (let e = target; e; e = e.parentElement ?? null) {
    if ((e.scrollWidth ?? 0) > (e.clientWidth ?? 0) && /^(auto|scroll)$/.test(getComputedStyle(e as Element).overflowX)) {
      return true;
    }
  }
  return false;
}

/**
 * The step an arrow key takes, or null when the key is not the page's to
 * take: one with a modifier (the browser's own back and forward), or typed
 * where it moves a cursor or a choice, or scrolls a table too wide for the
 * screen.
 */
export function stepForKey(
  e: Pick<KeyboardEvent, 'key' | 'altKey' | 'ctrlKey' | 'metaKey' | 'shiftKey' | 'defaultPrevented' | 'target'>
): Step | null {
  if (e.defaultPrevented || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return null;
  const target = e.target as Partial<HTMLElement> | null;
  if (/^(INPUT|TEXTAREA|SELECT)$/.test(target?.tagName ?? '') || target?.isContentEditable) return null;
  const step = e.key === 'ArrowLeft' ? 'previous' : e.key === 'ArrowRight' ? 'next' : null;
  return step && !scrollsSideways(target) ? step : null;
}
