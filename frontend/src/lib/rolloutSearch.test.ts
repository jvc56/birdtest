import { describe, expect, it } from 'vitest';
import {
  DEFAULT_FEATURES,
  LAMC_FLAGS,
  LAMC_NUMBERS,
  PLAY_FEATURES,
  RLAMC_LEVEL_NUMBERS,
  belowRolloutFloor,
  lamcDefault,
  newerBuildUses,
  rolloutFloorReason,
  rolloutSummary
} from './rolloutSearch';

const off = { sim_finish: false, lamc: { enabled: false as const }, rlamc: { enabled: false as const } };
const staticPlayer = { sim_finish: null, lamc: null, rlamc: null };

describe('F-ROLL-1 rollout search: what needs MAGPIE 0.1.6', () => {
  it('names what of a player or job needs 0.1.6, and nothing for one with all of it off', () => {
    expect(newerBuildUses(off)).toEqual([]);
    expect(newerBuildUses(staticPlayer)).toEqual([]);
    expect(newerBuildUses({ ...off, sim_finish: true })).toEqual(['rollout finish']);
    const lamc = { ...off, lamc: { enabled: true } } as unknown as typeof off;
    expect(newerBuildUses(lamc)).toEqual(['LAMC']);
    expect(rolloutFloorReason([{ ...off, name: 'a' }, { ...staticPlayer, name: 'b' }], 0)).toBeNull();
    expect(rolloutFloorReason([{ ...lamc, name: 'sim' }, { ...lamc, name: 'sim' }], 8)).toBe(
      "a static opening to bag 8, sim's LAMC"
    );
    const book = { name: 'CSW24' } as unknown as NonNullable<Parameters<typeof newerBuildUses>[0]['opening_book']>;
    expect(newerBuildUses({ ...staticPlayer, opening_book: book })).toEqual(['opening book']);
    expect(rolloutFloorReason([{ ...staticPlayer, opening_book: book, name: 'booked' }], 0)).toBe(
      "booked's opening book"
    );
    expect(belowRolloutFloor('0.1.5')).toBe(true);
    expect(belowRolloutFloor('0.1.6')).toBe(false);
    expect(belowRolloutFloor('1.0')).toBe(false);
  });

  it("offers every one of MAGPIE's settings, with its bounds and defaults", () => {
    // 17 LAMC settings: 14 numbers, 2 switches and the features; 10 per RLAMC level.
    expect(LAMC_NUMBERS.length + LAMC_FLAGS.length + 1).toBe(17);
    expect(RLAMC_LEVEL_NUMBERS.length + 3).toBe(10);
    for (const f of [...LAMC_NUMBERS, ...RLAMC_LEVEL_NUMBERS]) {
      expect(f.default).toBeGreaterThanOrEqual(f.min);
      expect(f.default).toBeLessThanOrEqual(f.max);
    }
    expect(DEFAULT_FEATURES).toEqual([
      'score', 'leave', 'tiles', 'type', 'bagafter', 'leaveshape', 'location', 'direction', 'premium', 'perimeter'
    ]);
    expect(PLAY_FEATURES).toHaveLength(12);
    // With RLAMC on, LAMC's rounds and surrogate default larger, as MAGPIE's CLI has them.
    expect([lamcDefault('max_rounds', false), lamcDefault('max_evaluated', false)]).toEqual([12, 128]);
    expect([lamcDefault('max_rounds', true), lamcDefault('max_evaluated', true)]).toEqual([24, 256]);
    expect(lamcDefault('pool_size', true)).toBe(16);
  });

  it('says what a player searches with in a few words', () => {
    expect(rolloutSummary(off)).toBe('');
    expect(
      rolloutSummary({
        sim_finish: true,
        lamc: { enabled: true } as never,
        rlamc: { enabled: true, depth: 2, pre_endgame: true, levels: [] }
      })
    ).toBe('LAMC, RLAMC depth 2, rollout finish');
  });
});
