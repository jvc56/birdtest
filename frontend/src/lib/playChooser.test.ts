import { describe, expect, it } from 'vitest';
import type { InputData } from './api';
import {
  belowNeeded,
  gamesOnlyConflict,
  isStatic,
  moveFloor,
  neededMagpie,
  playChooserUses,
  playerKind,
  staticOpeningConflict,
  steerLeastBudget,
  tablesFor,
  usesSimCutoff
} from './playChooser';

const none = { sim_finish: null, lamc: null, rlamc: null };
const chooser = { ...none, name: 'chooser', play_chooser: { book: null }, pat_id: 'p', inftemp_id: 't' };
const steered = {
  sim_finish: false,
  lamc: { enabled: false } as const,
  rlamc: { enabled: false } as const,
  name: 'steered',
  inference_steer: { enabled: true, racks: 500, rollouts: 60, max_bag: 20 } as const,
  inftemp_id: 't'
};

describe('F-PC-1 the oldest MAGPIE a job needs for its players', () => {
  it('is 0.3.0 for PlayChooser, steering or a table, and 0.2.0 or none without', () => {
    expect(neededMagpie([chooser, { ...none, name: 'plain' }], 0)).toEqual({
      version: '0.3.0',
      reason: "chooser's PlayChooser and PAT weights and inference temperatures"
    });
    expect(neededMagpie([steered, steered], 0)).toEqual({
      version: '0.3.0',
      reason: "steered's steered inference and inference temperatures"
    });
    expect(neededMagpie([{ ...none, name: 'p', pegadjust_id: 'g' }], 0)?.version).toBe('0.3.0');
    // Steering turned off, and tables not there, need nothing.
    const off = { ...steered, inference_steer: { enabled: false } as const, inftemp_id: null, pat_id: null, play_chooser: null };
    expect(neededMagpie([off], 0)).toBeNull();
    expect(neededMagpie([off], 8)).toEqual({ version: '0.2.0', reason: 'a static opening to bag 8' });
    expect(neededMagpie([chooser], 8)?.version).toBe('0.3.0');
  });
  it('compares a floor with it', () => {
    const needed = neededMagpie([chooser], 0);
    expect(belowNeeded('0.2.0', needed)).toBe(true);
    expect(belowNeeded('0.3.0', needed)).toBe(false);
    expect(belowNeeded('0.1.2', null)).toBe(false);
  });
});

describe("F-PC-5 the job form's floor", () => {
  const [newest, older] = [{ version: '0.3.0' }, { version: '0.2.0' }];
  it('is raised for the players and goes back without them', () => {
    const up = moveFloor('0.1.2', null, newest);
    expect(up).toEqual({ floor: '0.3.0', raised: { from: '0.1.2', to: '0.3.0' } });
    expect(moveFloor(up.floor, up.raised, null)).toEqual({ floor: '0.1.2', raised: null });
    // To what the players left need, which goes back to the first floor too.
    const down = moveFloor(up.floor, up.raised, older);
    expect(down).toEqual({ floor: '0.2.0', raised: { from: '0.1.2', to: '0.2.0' } });
    expect(moveFloor(down.floor, down.raised, null).floor).toBe('0.1.2');
  });
  it('stays where the admin put it', () => {
    const { raised } = moveFloor('0.1.2', null, newest);
    expect(moveFloor('0.4.0', raised, null)).toEqual({ floor: '0.4.0', raised: null });
    expect(moveFloor('0.4.0', null, newest)).toEqual({ floor: '0.4.0', raised: null });
    expect(moveFloor('0.3.0', null, null)).toEqual({ floor: '0.3.0', raised: null });
  });
  it('leaves a floor not filled in alone', () => {
    expect(moveFloor('', null, newest)).toEqual({ floor: '', raised: null });
  });
});

describe('F-PC-2 what a player is called', () => {
  it('is not static for having no plies', () => {
    expect(playerKind({ num_plies: 0 })).toBe('static');
    expect(playerKind({ num_plies: 2, play_chooser: null })).toBe('2-ply sim');
    expect(playerKind({ num_plies: 0, play_chooser: { book: 'CSW24' } })).toBe('PlayChooser');
    expect([isStatic({ num_plies: 0 }), isStatic(chooserOf()), isStatic({ num_plies: 1 })]).toEqual([true, false, false]);
  });
  it('says why it plays only games and pairs', () => {
    expect(gamesOnlyConflict({ name: 'plain' })).toBeNull();
    expect(playChooserUses({ inference_steer: { enabled: false } })).toEqual([]);
    expect(gamesOnlyConflict({ name: 'tabled', pegadjust_id: 'x' })).toBe(
      'tabled plays with pre-endgame adjustments, which only games and game-pairs jobs do.'
    );
  });
});

const chooserOf = () => ({ num_plies: 0, play_chooser: { book: null } });

describe('F-PC-3 the tables of a lexicon and its leaves', () => {
  const file = (id: string, role: InputData['role'], name: string): InputData => ({
    id, role, name, path: `strategy/${name}`, sha256: id, bytes: 1, tarball_date: '20260925', imported_at: '', references: 0
  });
  const files = [
    file('k24', 'kwg', 'CSW24'), file('kNWL', 'kwg', 'NWL23'), file('kFR', 'kwg', 'FRA24'),
    file('l24', 'klv', 'CSW24'), file('lNWL', 'klv', 'NWL23'), file('lOwn', 'klv', 'mine'),
    file('pNew', 'pat', 'CSW24'), file('p21', 'pat', 'CSW24_super21'), file('pOld', 'pat', 'CSW24'),
    file('t24', 'inftemp', 'CSW24_inftemp'), file('tNWL', 'inftemp', 'NWL23_inftemp'),
    file('g24', 'pegadjust', 'CSW24_pegadjust')
  ];
  it('takes the weights and adjustments by lexicon and the temperatures by leaves', () => {
    expect(tablesFor(files, 'k24', 'l24')).toEqual({ pat: 'pNew', inftemp: 't24', pegadjust: 'g24' });
    expect(tablesFor(files, 'k24', 'lNWL')).toEqual({ pat: 'pNew', inftemp: 'tNWL', pegadjust: 'g24' });
  });
  it('is none for a lexicon or leaves without them, and before any is chosen', () => {
    expect(tablesFor(files, 'kFR', 'lOwn')).toEqual({ pat: '', inftemp: '', pegadjust: '' });
    expect(tablesFor(files, '', '')).toEqual({ pat: '', inftemp: '', pegadjust: '' });
  });
});

describe('F-PC-4 the budget steering needs', () => {
  it("is the server's: four times what it can take", () => {
    expect(steerLeastBudget(null, null)).toBe(2_640_000);
    expect(steerLeastBudget(8, 1)).toBe(704);
  });
});

describe('F-PC-6 what of a job PlayChooser does without', () => {
  const booked = { ...chooser, play_chooser: { book: 'CSW24' } };
  it('is its opening book, with a static opening that covers the first turn', () => {
    const plain = { ...none, name: 'plain' };
    expect(staticOpeningConflict([plain, booked], 20)).toContain("chooser opens with PlayChooser's CSW24 opening book");
    expect(staticOpeningConflict([booked, plain], 85)).not.toBeNull();
    // From the bag of an English first turn up there is no static opening.
    for (const bag of [0, 86]) expect(staticOpeningConflict([booked], bag)).toBeNull();
    expect(staticOpeningConflict([chooser, plain], 20)).toBeNull();
  });
  it("is the sim cutoff, which only a player simulating by itself reads", () => {
    const [stands, sims, chooses] = [{ num_plies: 0 }, { num_plies: 2 }, { num_plies: 0, play_chooser: { book: null } }];
    expect(usesSimCutoff([stands, sims])).toBe(true);
    expect(usesSimCutoff([chooses, sims])).toBe(true);
    expect(usesSimCutoff([chooses, stands])).toBe(false);
  });
});
