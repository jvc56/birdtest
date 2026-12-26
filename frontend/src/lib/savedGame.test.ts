import { afterEach, describe, expect, it, vi } from 'vitest';
import type { SavedGames, SavedPosition } from './api';
import { holds, placeIn, stepForKey, stepFrom, turnAt } from './savedGame';

const turn = (game_index: number, turn_number: number, task_id = 't'): SavedPosition => ({
  task_id, game_index, turn_number, rack: 'A', position: null, previous_move: null, previous_move_score: null,
  played_move: null, played_move_score: null, num_moves: 1, analysis: 'static', submitted_at: '', moves: [], inference: null
});
const game = (game_index: number, turns: number[]) => ({ game_index, positions: turns.map((t) => turn(game_index, t)) });
/** A pair whose second game went on two turns longer, and the first without its first turn. */
const pair: SavedGames = { task_id: 't', games: [game(2, [1, 2, 3]), game(3, [0, 1, 2, 3, 4, 5])] };

describe('F-GAME-1 stepping through a saved game', () => {
  const turnsFrom = (from: SavedPosition) =>
    (['start', 'previous', 'next', 'end'] as const).map((step) => stepFrom(pair, from, step, true)?.turn_number);

  it('goes to the start, a turn back, a turn on and the end', () => {
    expect(turnsFrom(turn(3, 2))).toEqual([0, 1, 3, 5]);
    // Not past either end, and the start is the first turn saved.
    expect(turnsFrom(turn(2, 1))).toEqual([1, 1, 2, 3]);
    expect(turnsFrom(turn(2, 3))).toEqual([1, 2, 3, 3]);
  });
  it('stays in its own game, beside the other one at that turn when it has one', () => {
    const next = stepFrom(pair, turn(3, 2), 'next', true)!;
    expect([next.game_index, next.partner?.game_index, next.partner?.turn_number]).toEqual([3, 2, 3]);
    const past = stepFrom(pair, turn(3, 3), 'next', true)!;
    expect([past.game_index, past.turn_number, past.partner]).toEqual([3, 4, null]);
    // A games job's positions have no partner, as the server sends them.
    expect(turnAt({ task_id: 't', games: [game(0, [0])] }, 0, 0, false)).not.toHaveProperty('partner');
    expect(turnAt(pair, 7, 0, true)).toBeNull();
  });
  it('says where in the game a position is, counting turns from 1', () => {
    expect(placeIn(pair, turn(3, 0))).toEqual({ atStart: true, atEnd: false, lastTurn: 6 });
    expect(placeIn(pair, turn(3, 5))).toEqual({ atStart: false, atEnd: true, lastTurn: 6 });
    expect(placeIn(pair, turn(2, 1))).toEqual({ atStart: true, atEnd: false, lastTurn: 4 });
  });
  it('knows only a first turn has nothing before it until the game is loaded', () => {
    expect(placeIn(null, turn(0, 3))).toEqual({ atStart: false, atEnd: false, lastTurn: null });
    expect(placeIn(null, turn(0, 0)).atStart).toBe(true);
    // Another task's game of the same index is not this one.
    expect(placeIn(pair, turn(3, 5, 'other')).lastTurn).toBeNull();
    expect([holds(pair, turn(3, 5)), holds(pair, turn(4, 0)), holds(null, turn(3, 5))]).toEqual([true, false, false]);
  });
});

describe('F-GAME-2 arrow keys', () => {
  const key = (k: string, over: Record<string, unknown> = {}) =>
    stepForKey({
      key: k, altKey: false, ctrlKey: false, metaKey: false, shiftKey: false, defaultPrevented: false, target: null, ...over
    } as Parameters<typeof stepForKey>[0]);
  it('step back and on', () => {
    expect([key('ArrowLeft'), key('ArrowRight'), key('ArrowUp'), key('a')]).toEqual(['previous', 'next', null, null]);
    expect(key('ArrowRight', { target: { tagName: 'BUTTON' } })).toBe('next');
  });
  it('are left alone with a modifier, once handled, and where they move a cursor', () => {
    expect(key('ArrowLeft', { altKey: true })).toBeNull();
    expect(key('ArrowLeft', { defaultPrevented: true })).toBeNull();
    for (const tagName of ['INPUT', 'TEXTAREA', 'SELECT']) expect(key('ArrowLeft', { target: { tagName } })).toBeNull();
    expect(key('ArrowLeft', { target: { tagName: 'DIV', isContentEditable: true } })).toBeNull();
  });
  it('are left alone in what they scroll sideways', () => {
    vi.stubGlobal('getComputedStyle', (e: { overflowX: string }) => e);
    const inside = (overflowX: string, scrollWidth: number) => ({
      tagName: 'TD', scrollWidth: 40, clientWidth: 40,
      parentElement: { tagName: 'DIV', overflowX, scrollWidth, clientWidth: 300 }
    });
    for (const overflowX of ['auto', 'scroll']) expect(key('ArrowRight', { target: inside(overflowX, 500) })).toBeNull();
    // One that fits has nothing to scroll, and a clipped one does not.
    expect(key('ArrowRight', { target: inside('auto', 300) })).toBe('next');
    expect(key('ArrowRight', { target: inside('hidden', 500) })).toBe('next');
    expect(key('ArrowLeft', { target: inside('auto', 500).parentElement })).toBeNull();
  });
  afterEach(() => vi.unstubAllGlobals());
});
