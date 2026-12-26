import { describe, expect, it } from 'vitest';
import { jobSettings, keySettings, playerRows, playerSummary, differingSettings, settingsFor, show, unusedPlayerSettings, type JobConfig, type PlayerSettings } from './jobSettings';

const staticPlayer: PlayerSettings = {
  role: 'player 1', id: 'p1', name: 'static-NWL23', lexicon: 'NWL23', leaves: 'NWL23', win_pct: null,
  recorder_type: 'best', sort_strategy: 'equity', num_plies: 0, num_plies_recorded: 2,
  num_plays: 100, num_plays_recorded: 10, max_iterations: null, stopping_pct: null,
  use_inference: null, time_limit_secs: null, movegens_per_move: null, use_wordmap: true, use_rit: true,
  use_wit: false,
  min_play_iterations: null, threshold: null, sampling_rule: null, inference_margin: null,
  utility_w_winpct: null, utility_w_spread: null, utility_spread_scale: null, movegen_margin: 5,
  endgame_plies: 0, peg_max_bag: 0, peg_stage_top_k: null, peg_scenario_stride: null,
  peg_opp_model: null, peg_nested: null, peg_nested_cand_caps: null, peg_nested_max_depth: null,
  peg_nested_strides: null, sim_finish: null, lamc: null, rlamc: null, opening_book: null,
  play_chooser: null, inference_steer: null, pat: null, inference_temperatures: null, peg_adjust: null
};
const solvingPlayer: PlayerSettings = {
  ...staticPlayer, role: 'player 2', id: 'p3', name: 'solver-NWL23',
  endgame_plies: 6, peg_max_bag: 2, peg_stage_top_k: [32, 16, 8, 4, 2], peg_scenario_stride: 1,
  peg_opp_model: 'rational', peg_nested: true, peg_nested_cand_caps: [8, 4, 2],
  peg_nested_max_depth: 1, peg_nested_strides: [1, 1, 5, 7]
};
const simPlayer: PlayerSettings = {
  ...staticPlayer, role: 'player 2', id: 'p2', name: 'simmer-NWL23-4ply', win_pct: 'winpct',
  num_plies: 4, max_iterations: 1000, stopping_pct: 99, use_inference: true,
  time_limit_secs: 30, min_play_iterations: 100, threshold: 'gk16', sampling_rule: 'round_robin',
  inference_margin: 0, utility_w_winpct: 1, utility_w_spread: 0, utility_spread_scale: 1,
  sim_finish: false, lamc: { enabled: false }, rlamc: { enabled: false }, inference_steer: { enabled: false }
};
const config: JobConfig = {
  job: {
    id: 'j', title: 'n', name: 'n', job_type: 'game_pairs', variant: 'classic', letter_distribution: 'english',
    layout: 'standard15', bingo_bonus: 50, sim_cutoff: 0, min_magpie_version: '0.1.2',
    max_task_seconds: 3600
  },
  games: {
    unit: 'pair', per_batch: 1, test_enabled: true, min_units: 100, max_units: 5000,
    confidence_pct: 95, capture_positions: false,
    capture_first_divergence: false, threading_mode: 'igp', autoplay_static_bag: 0
  },
  players: [staticPlayer, simPlayer]
};

const labels = (rows: { label: string }[]) => rows.map((r) => r.label);
const muted = (rows: { label: string; unused?: true }[]) => rows.filter((r) => r.unused).map((r) => r.label);
const byLabel = <T extends { label: string }>(rows: T[], label: string): T => rows.find((r) => r.label === label)!;
/** The player settings always shown, in order. */
const KEY_LABELS = [
  'Lexicon', 'Leaves', 'Sorted By', 'Move Recorder', 'Moves Generated', 'Plies', 'Uses Inference',
  'Uses Preendgame', 'Uses Endgame'
];
const SOLVER_LABELS = [
  'Uses Endgame', 'Uses Preendgame', 'PEG Schedule', 'PEG Stride', 'PEG Opponent', 'Nested Lookahead',
  'Nested Caps', 'Nested Depth', 'Nested Strides'
];
const book = {
  name: 'CSW24', release: 'book-CSW24-20261206', sha256: 'a'.repeat(64), bytes: 1305489072,
  lexicon: 'CSW24', letter_distribution: 'english', layout: 'standard15', bingo_bonus: 50, variant: 'classic'
};
const opening: JobConfig = {
  job: { ...config.job, job_type: 'opening_rack' },
  opening_racks: {
    racks_per_batch: 500, rack_size: 7, total_racks: 3199724,
    max_results_per_rack: 7, reissue_top_moves: 10, win_margin: 2
  },
  players: [{ ...simPlayer, role: 'player' }]
};
const leave: JobConfig = {
  job: { ...config.job, job_type: 'leave_generation' },
  leave_generation: { num_iterations: 10000, target_rack_counts: [100, 200, 5000], racks_per_task: 50 },
  players: [{ ...staticPlayer, role: 'player' }]
};

describe('F-SET-1 job settings', () => {
  it('says how each player searches in a few words', () => {
    expect(playerSummary(staticPlayer)).toBe('static, by equity');
    expect(playerSummary(simPlayer)).toBe('4-ply sim, 1,000 iterations, stops at 99%, inference');
    // An opening rack has no previous play to infer from: the summary does
    // not claim inference it never runs.
    expect(playerSummary(opening.players[0], unusedPlayerSettings(opening))).toBe(
      '4-ply sim, 1,000 iterations, stops at 99%'
    );
  });

  it('shows blanks, flags and numbers plainly', () => {
    expect(show(null)).toBe('—');
    expect(show(true)).toBe('yes');
    expect(show(false)).toBe('no');
    expect(show(5000)).toBe((5000).toLocaleString());
  });

  it("lists every one of a games job's settings in one order, in Title Case", () => {
    const rows = jobSettings(config);
    expect(labels(rows)).toEqual([
      'Type', 'Variant', 'Letter Distribution', 'Board', 'Bingo Bonus', 'Maximum Pairs',
      'Significance Test', 'Position Recorder', 'Sim Cutoff', 'Threading', 'Static Opening', 'Minimum Pairs',
      'Pairs Per Task', 'Task Time Limit', 'Oldest MAGPIE'
    ]);
    // The job's own limit, in its units and the seconds it was set in.
    expect(byLabel(rows, 'Task Time Limit').value).toBe(`1h (${(3600).toLocaleString()} seconds)`);
    const shorter = jobSettings({ ...config, job: { ...config.job, max_task_seconds: 1800 } });
    expect(byLabel(shorter, 'Task Time Limit').value).toBe(`30m (${(1800).toLocaleString()} seconds)`);
    expect(rows[0].value).toBe('Game Pairs');
    // The test and its confidence in one row.
    expect(byLabel(rows, 'Significance Test').value).toBe('yes (95%)');
    expect(byLabel(rows, 'Bingo Bonus')).toEqual({ id: 'bingo_bonus', label: 'Bingo Bonus', value: '50' });
    // A games job counts games.
    const games = jobSettings({ ...config, games: { ...config.games!, unit: 'game' } });
    expect(labels(games)).toEqual(expect.arrayContaining(['Maximum Games', 'Minimum Games', 'Games Per Task']));
  });

  it('capitalises every job type', () => {
    const type = (job_type: JobConfig['job']['job_type']) => jobSettings({ ...config, job: { ...config.job, job_type } })[0].value;
    expect(type('opening_rack')).toBe('Opening Rack Analysis');
    expect(type('games')).toBe('Games');
    expect(type('game_pairs')).toBe('Game Pairs');
    expect(type('leave_generation')).toBe('Leave Generation');
  });

  it('says yes or no to recording positions, and when a pairs job keeps only first divergences', () => {
    const value = (games: Partial<NonNullable<JobConfig['games']>>) =>
      byLabel(jobSettings({ ...config, games: { ...config.games!, ...games } }), 'Position Recorder').value;
    expect(value({})).toBe('no');
    expect(value({ capture_positions: true })).toBe('yes');
    expect(value({ capture_positions: true, capture_first_divergence: true })).toBe('yes (first divergences)');
  });

  it("names a games or pairs job's threading as the form does", () => {
    const value = (threading_mode: 'igp' | 'pgp') =>
      byLabel(jobSettings({ ...config, games: { ...config.games!, threading_mode } }), 'Threading').value;
    expect(value('igp')).toBe('Intra-game parallelism (all threads on one game)');
    expect(value('pgp')).toBe('Per-game parallelism (one game per thread)');
    expect(labels(jobSettings(opening))).not.toContain('Threading');
  });

  it('says a sim cutoff is not used where no player simulates by itself', () => {
    const value = (players: PlayerSettings[]) => byLabel(jobSettings({ ...config, players }), 'Sim Cutoff').value;
    const chooser: PlayerSettings = { ...staticPlayer, name: 'chooser', play_chooser: { book: null } };
    expect(value([staticPlayer, simPlayer])).toBe('0');
    expect(value([chooser, simPlayer])).toBe('0');
    expect(value([chooser, staticPlayer])).toBe('not used');
    expect(value([staticPlayer])).toBe('not used');
  });

  it('shows a job without a test its target, and none of the test it does not run', () => {
    const rows = jobSettings({ ...config, games: { ...config.games!, test_enabled: false } });
    expect(byLabel(rows, 'Pairs To Play').value).toBe((5000).toLocaleString());
    expect(byLabel(rows, 'Significance Test').value).toBe('no');
    for (const hidden of ['Maximum Pairs', 'Minimum Pairs']) expect(labels(rows)).not.toContain(hidden);
  });

  it("lists an opening-rack job's analyses per rack, and a leave job's generations and no sim cutoff", () => {
    expect(labels(jobSettings(opening))).toEqual([
      'Type', 'Variant', 'Letter Distribution', 'Board', 'Bingo Bonus', 'Max Passes Per Rack',
      'Win By', 'Reanalyse Top Moves', 'Sim Cutoff', 'Racks Per Task', 'Task Time Limit',
      'Oldest MAGPIE'
    ]);
    const value = (label: string, o: Partial<NonNullable<JobConfig['opening_racks']>> = {}) =>
      byLabel(jobSettings({ ...opening, opening_racks: { ...opening.opening_racks!, ...o } }), label).value;
    expect(value('Max Passes Per Rack')).toBe('7');
    expect(value('Win By')).toBe('2');
    expect(value('Reanalyse Top Moves')).toBe('10');
    // One analysis per rack seeks no agreement and reanalyses nothing.
    expect(value('Win By', { max_results_per_rack: 1 })).toBe('—');
    expect(value('Reanalyse Top Moves', { max_results_per_rack: 1 })).toBe('—');
    const rows = jobSettings(leave);
    expect(labels(rows)).toEqual([
      'Type', 'Variant', 'Letter Distribution', 'Board', 'Bingo Bonus', 'Generations', 'Target Per Rack',
      'Games Per Task', 'Racks Per Task', 'Task Time Limit', 'Oldest MAGPIE'
    ]);
    expect(byLabel(rows, 'Target Per Rack').value).toBe(`100 → 200 → ${(5000).toLocaleString()}`);
    // The lexicon and wordmap are the player's rows, not the job's.
    expect(labels(rows)).not.toContain('Lexicon');
    expect(labels(playerRows(leave.players))).toEqual(expect.arrayContaining(['Lexicon', 'Wordmap']));
  });

  it('marks the player settings each job never reads', () => {
    expect(muted(playerRows([staticPlayer], unusedPlayerSettings(leave)))).toEqual([
      'Leaves', 'Move Recorder', 'Moves Generated', 'Uses Preendgame', 'Uses Endgame', 'Movegens per Move', 'Moves Recorded',
      'Plies Recorded',
      'Movegen Margin', ...SOLVER_LABELS.slice(2)
    ]);
    // A leave job's simmer would show its win% model muted too (job creation
    // refuses one, but the set names it).
    expect(unusedPlayerSettings(leave).has('win_pct')).toBe(true);
    // What it plays with is not muted. (It plays statically: autoplay keeps
    // only the best move, whatever the list it generates into holds.)
    for (const used of ['Lexicon', 'Plies', 'Sorted By', 'Wordmap']) {
      expect(byLabel(playerRows([staticPlayer], unusedPlayerSettings(leave)), used).unused).toBeUndefined();
    }
    // An opening rack infers nothing and never reaches the end of a game; a
    // simmer ranks every play whatever its recorder, so neither the recorder
    // nor the move-gen margin is read.
    expect(muted(playerRows([simPlayer], unusedPlayerSettings(opening)))).toEqual([
      'Move Recorder', 'Uses Inference', 'Uses Preendgame', 'Uses Endgame', 'Inference Margin',
      'Movegen Margin', ...SOLVER_LABELS.slice(2)
    ]);
    // A static opening-rack analysis is the one reader of both.
    const staticOpening = { ...opening, players: [{ ...staticPlayer, role: 'player' }] };
    expect(muted(playerRows([staticPlayer], unusedPlayerSettings(staticOpening)))).toEqual([
      'Uses Inference', 'Uses Preendgame', 'Uses Endgame', 'Movegens per Move', ...SOLVER_LABELS.slice(2)
    ]);
    // A games job generates with MAGPIE's own recorder and a margin of 0, and
    // reads what is recorded only when it records positions.
    expect(muted(playerRows([staticPlayer], unusedPlayerSettings(config)))).toEqual([
      'Move Recorder', 'Moves Recorded', 'Plies Recorded', 'Movegen Margin'
    ]);
    const capturing = { ...config, games: { ...config.games!, capture_positions: true } };
    expect(muted(playerRows([staticPlayer], unusedPlayerSettings(capturing)))).toEqual([
      'Move Recorder', 'Movegen Margin'
    ]);
    // Between static players that record no positions, the moves generated
    // only size the list the best move is kept in: two counts are no
    // difference. A capture reads it (the ranked moves a position keeps), and
    // so does a simmer beside them (its candidates), which keeps it live.
    const twoStatic = { ...config, players: [staticPlayer, { ...staticPlayer, role: 'player 2', id: 'p4' }] };
    expect(muted(playerRows(twoStatic.players, unusedPlayerSettings(twoStatic)))).toEqual([
      'Move Recorder', 'Moves Generated', 'Movegens per Move', 'Moves Recorded', 'Plies Recorded', 'Movegen Margin'
    ]);
    const twoCounts = playerRows([staticPlayer, { ...staticPlayer, num_plays: 15 }], unusedPlayerSettings(twoStatic));
    expect(byLabel(twoCounts, 'Moves Generated').differs).toBe(false);
    const capturingStatic = { ...twoStatic, games: { ...twoStatic.games!, capture_positions: true } };
    expect(unusedPlayerSettings(capturingStatic).has('num_plays')).toBe(false);
    expect(unusedPlayerSettings(config).has('num_plays')).toBe(false);
    // A setting the job never reads is no difference between its players, so
    // two margins are not marked as one in a games job.
    const twoMargins = playerRows([staticPlayer, { ...staticPlayer, movegen_margin: 9 }], unusedPlayerSettings(config));
    expect(byLabel(twoMargins, 'Movegen Margin').differs).toBe(false);
    // Every id named is a row of the full table, so none is silently unmatched
    // (the opening book's beside a player with one).
    const every = playerRows([simPlayer, solvingPlayer, { ...staticPlayer, opening_book: book }]).map((r) => r.id);
    for (const job of [leave, opening, staticOpening, config, capturing, twoStatic]) {
      for (const id of unusedPlayerSettings(job)) expect(every).toContain(id);
    }
  });

  it('shows a movegen budget per move, and greys it where no player can spend one', () => {
    const budgeted = { ...simPlayer, movegens_per_move: 50000 };
    expect(byLabel(playerRows([budgeted, staticPlayer]), 'Movegens per Move').values).toEqual(['50,000', '—']);
    expect(playerSummary(budgeted)).toContain('50,000 movegens a move');
    expect(playerSummary(simPlayer)).not.toContain('movegens a move');
    // Only a simulation or a solve spends more than one generation a move.
    const twoStatic = { ...config, players: [staticPlayer, { ...staticPlayer, role: 'player 2', id: 'p4' }] };
    expect(unusedPlayerSettings(twoStatic).has('movegens_per_move')).toBe(true);
    const staticAndSolver = { ...config, players: [staticPlayer, solvingPlayer] };
    expect(unusedPlayerSettings(staticAndSolver).has('movegens_per_move')).toBe(false);
    expect(unusedPlayerSettings(config).has('movegens_per_move')).toBe(false);
    // Greyed, a budget is left out of the summary too.
    expect(playerSummary({ ...staticPlayer, movegens_per_move: 10 }, unusedPlayerSettings(twoStatic))).not.toContain('movegens');
  });

  it('lists every player setting in one order, the key rows first, in Title Case', () => {
    expect(labels(playerRows([simPlayer, solvingPlayer]))).toEqual([
      ...KEY_LABELS, 'Win % Model', 'Maximum Total Iterations', 'Movegens per Move', 'Stopping %', 'Moves Recorded',
      'Plies Recorded', 'Minimum Iterations per Play', 'Stopping Threshold Rule', 'Sampling Rule',
      'Inference Margin', 'Win % Utility Weight', 'Spread Utility Weight', 'Spread Utility Scale',
      'Time Limit (Seconds)', 'Rollout Finish', 'LAMC', 'RLAMC', 'Movegen Margin', ...SOLVER_LABELS.slice(2),
      'Wordmap'
    ]);
    expect(labels(keySettings([simPlayer, solvingPlayer]))).toEqual(KEY_LABELS);
    // Every key row is a row of the full table too, or toggling would drop it.
    const every = labels(playerRows([simPlayer]));
    for (const label of labels(keySettings([simPlayer]))) expect(every).toContain(label);
  });

  it('leaves out the simulation rows when nobody simulates, and always shows the key rows', () => {
    const rows = labels(playerRows([staticPlayer]));
    for (const sim of ['Win % Model', 'Maximum Total Iterations', 'Stopping Threshold Rule', 'Time Limit (Seconds)', 'Inference Margin']) {
      expect(rows).not.toContain(sim);
    }
    // The key rows whatever the player: a static one infers nothing and
    // solves nothing ("no" both).
    expect(labels(keySettings([staticPlayer]))).toEqual(KEY_LABELS);
    expect(byLabel(keySettings([staticPlayer]), 'Uses Inference').values).toEqual(['no']);
    expect(byLabel(keySettings([staticPlayer]), 'Uses Endgame').values).toEqual(['no']);
    // Beside a simmer, a static player shows a dash in them.
    expect(byLabel(playerRows([staticPlayer, simPlayer]), 'Win % Model')).toEqual({
      id: 'win_pct', label: 'Win % Model', values: ['—', 'winpct'], differs: true
    });
  });

  it('shows a dash where a setting does not apply to the player', () => {
    // A static player records no plies, whatever its config says.
    expect(byLabel(playerRows([staticPlayer, simPlayer]), 'Plies Recorded').values).toEqual(['—', '2']);
    // The margin bounds only a recorder that keeps moves by equity.
    const margin = (recorder_type: string) =>
      byLabel(playerRows([{ ...staticPlayer, recorder_type }]), 'Movegen Margin').values;
    expect(margin('best')).toEqual(['—']);
    expect(margin('all')).toEqual(['—']);
    expect(margin('equity')).toEqual(['5']);
  });

  it('puts the players side by side and marks what they differ in', () => {
    const rows = playerRows(config.players);
    expect(byLabel(rows, 'Plies')).toEqual({ id: 'num_plies', label: 'Plies', values: ['0', '4'], differs: true });
    expect(byLabel(rows, 'Lexicon').differs).toBe(false);
  });

  it('lists every setting the players differ in, key or not, and nothing else', () => {
    // A difference outside the key rows (Stopping %, Time Limit) is one too:
    // listed only under "All settings" it was missed.
    const differences = differingSettings(config.players, unusedPlayerSettings(config));
    expect(labels(differences)).toEqual(labels(playerRows(config.players, unusedPlayerSettings(config)).filter((r) => r.differs)));
    expect(labels(differences)).toEqual(expect.arrayContaining(['Plies', 'Uses Inference', 'Stopping %']));
    expect(differences.every((r) => r.differs)).toBe(true);
    expect(settingsFor(config.players, 'differences', unusedPlayerSettings(config))).toEqual(differences);
    // The other modes are the key rows and every row.
    expect(settingsFor(config.players, 'key')).toEqual(keySettings(config.players));
    expect(settingsFor(config.players, 'all')).toEqual(playerRows(config.players));
    // A setting the job never reads is never a difference.
    expect(labels(differingSettings([staticPlayer, { ...staticPlayer, movegen_margin: 9 }], unusedPlayerSettings(config)))).toEqual([]);
  });

  it('finds no difference in one player, or two alike', () => {
    expect(differingSettings([staticPlayer])).toEqual([]);
    expect(differingSettings([staticPlayer, { ...staticPlayer, role: 'player 2' }])).toEqual([]);
  });

  it('shows how a player solves the end of the game, where the job reaches it', () => {
    expect(playerSummary(solvingPlayer)).toBe('static, by equity · 6-ply endgame · PEG ≤2');
    expect(playerSummary({ ...solvingPlayer, peg_max_bag: 0 })).toBe('static, by equity · 6-ply endgame');
    // Where the job never reaches the end of a game, the summary leaves it out.
    expect(playerSummary(solvingPlayer, unusedPlayerSettings(opening))).toBe('static, by equity');
    const rows = playerRows([staticPlayer, solvingPlayer]);
    expect(byLabel(rows, 'Uses Endgame')).toEqual({
      id: 'endgame', label: 'Uses Endgame', values: ['no', 'yes (6 plies)'], differs: true
    });
    expect(byLabel(rows, 'Uses Preendgame').values).toEqual(['no', 'yes (bag ≤ 2)']);
    expect(byLabel(rows, 'PEG Schedule').values).toEqual(['—', '32, 16, 8, 4, 2']);
    expect(byLabel(rows, 'Nested Strides').values).toEqual(['—', '1, 1, 5, 7']);
    // The pre-endgame is off without the endgame, whatever its bag says.
    expect(byLabel(playerRows([{ ...solvingPlayer, endgame_plies: 0 }]), 'Uses Preendgame').values).toEqual(['no']);
    expect(keySettings([staticPlayer, solvingPlayer])).toContainEqual({
      id: 'pre_endgame', label: 'Uses Preendgame', values: ['no', 'yes (bag ≤ 2)'], differs: true
    });
  });

  it("F-BOOK-1 shows a player's opening book, first in its summary, and not for job types that play none", () => {
    const booked: PlayerSettings = { ...staticPlayer, id: 'p6', name: 'booked', opening_book: book };
    expect(playerSummary(booked)).toBe('CSW24 opening book · static, by equity');
    expect(playerSummary(booked, new Set(['opening_book']))).toBe('static, by equity');
    const rows = keySettings([staticPlayer, booked]);
    expect(rows).toContainEqual({
      id: 'opening_book', label: 'Opening Book', values: ['none', 'CSW24 (book-CSW24-20261206)'], differs: true
    });
    for (const job_type of ['opening_rack', 'leave_generation'] as const) {
      expect(unusedPlayerSettings({ ...config, job: { ...config.job, job_type } }).has('opening_book')).toBe(true);
    }
    expect(unusedPlayerSettings(config).has('opening_book')).toBe(false);
  });

  it('shows a PlayChooser player as what PlayChooser reads, not as a static player', () => {
    const chooser: PlayerSettings = {
      ...staticPlayer, id: 'p7', name: 'chooser', win_pct: 'winpct_english', movegens_per_move: 600000,
      num_plays_recorded: 5, inference_margin: 5, utility_w_winpct: 1, utility_w_spread: 0.5,
      utility_spread_scale: 100, play_chooser: { book: 'CSW24' }, pat: 'CSW24',
      inference_temperatures: 'CSW24_inftemp', peg_adjust: 'CSW24_pegadjust'
    };
    expect(playerSummary(chooser)).toBe(
      'PlayChooser, CSW24 opening book if installed · ' +
        'PAT weights, inference temperatures, pre-endgame adjustments · 600,000 movegens a move'
    );
    expect(playerSummary({ ...chooser, play_chooser: { book: null }, pat: null, inference_temperatures: null, peg_adjust: null }))
      .toBe('PlayChooser · 600,000 movegens a move');

    const rows = playerRows([chooser, staticPlayer]);
    const values = (label: string) => byLabel(rows, label).values;
    expect(values('PlayChooser')).toEqual(['yes (CSW24 opening book if installed)', 'no']);
    for (const label of ['Moves Generated', 'Plies', 'Uses Inference', 'Uses Preendgame', 'Uses Endgame']) {
      expect(values(label)[0], label).toBe('chosen per move');
    }
    // What it reads, which a static player has none of; a table's row only beside a player with one.
    expect(values('Win % Model')).toEqual(['winpct_english', '—']);
    expect(values('Spread Utility Weight')).toEqual(['0.5', '—']);
    expect(values('Plies Recorded')).toEqual(['2', '—']);
    expect(values('PAT Weights')).toEqual(['CSW24', 'none']);
    // Beside a player with a pinned book, its own is not "none".
    const pinned = { ...staticPlayer, opening_book: { name: 'CSW24', release: 'book-CSW24-20261206' } } as PlayerSettings;
    expect(byLabel(playerRows([chooser, pinned]), 'Opening Book').values).toEqual([
      'CSW24 if installed', 'CSW24 (book-CSW24-20261206)'
    ]);
    // With temperatures MAGPIE reads no margin.
    expect(values('Inference Margin')).toEqual(['not used', '—']);
    // A simmer's settings are not listed: no player here has any.
    for (const label of ['Maximum Total Iterations', 'LAMC', 'Stopping %']) expect(labels(rows)).not.toContain(label);
    expect(labels(playerRows([staticPlayer, simPlayer]))).not.toEqual(expect.arrayContaining(['PlayChooser']));
    expect(labels(playerRows([simPlayer]))).not.toContain('PAT Weights');

    // It spends its budget, so the row is live in a job with one.
    const job = { ...config, players: [chooser, staticPlayer] };
    expect(unusedPlayerSettings(job).has('movegens_per_move')).toBe(false);
  });

  it("shows a simmer's steering, and only where a player steers", () => {
    const steered: PlayerSettings = {
      ...simPlayer, id: 'p8', name: 'steered', inference_temperatures: 'NWL23_inftemp',
      inference_steer: { enabled: true, racks: 1500, rollouts: 60, max_bag: 20 }
    };
    expect(playerSummary(steered)).toContain('steered inference');
    expect(playerSummary(simPlayer)).not.toContain('steered');
    expect(byLabel(keySettings([simPlayer, steered, staticPlayer]), 'Steers Inference').values).toEqual([
      'no', 'yes (1,500 racks, 60 rollouts, bag ≤ 20)', '—'
    ]);
    expect(labels(playerRows([simPlayer, staticPlayer]))).not.toContain('Steers Inference');
  });

  it("shows a simmer's rollout search, each search's settings only where one is on, and a job's static opening", () => {
    const searcher: PlayerSettings = {
      ...simPlayer, id: 'p5', name: 'searcher', sim_finish: true,
      lamc: {
        enabled: true, pool_size: 16, keep: 4, seed_plays: 12, shallow_samples: 4, max_rounds: 24,
        stable_rounds: 3, explore_share: 0.3, max_universe: 100000, max_evaluated: 256, max_bag: 1000,
        num_finalists: 0, static_finalists: 10, refine: true, skip_twins: false, length_scale: 1.5,
        ucb_beta: 1, features: ['score', 'leave']
      },
      rlamc: {
        enabled: true, depth: 2, pre_endgame: true,
        levels: [
          { last_ply: 1, num_candidates: 6, num_samples: 4, horizon_plies: 5, margin: 30, decision_cache: true, search: 'lamc', pool_size: 8, rounds: 3, finish: true },
          { last_ply: 0, num_candidates: 4, num_samples: 2, horizon_plies: 2, margin: 30, decision_cache: false, search: 'topk', pool_size: 8, rounds: 3, finish: false }
        ]
      }
    };
    expect(playerSummary(searcher)).toBe(
      '4-ply sim, 1,000 iterations, stops at 99%, inference, LAMC, RLAMC depth 2, rollout finish'
    );
    const rows = playerRows([staticPlayer, simPlayer, searcher]);
    expect(byLabel(rows, 'Rollout Finish').values).toEqual(['—', 'no', 'yes']);
    expect(byLabel(rows, 'LAMC').values).toEqual(['—', 'no', 'yes']);
    expect(byLabel(rows, 'LAMC Pool Size').values).toEqual(['—', '—', '16']);
    expect(byLabel(rows, 'LAMC Skip Twins').values).toEqual(['—', '—', 'no']);
    expect(byLabel(rows, 'LAMC Features').values).toEqual(['—', '—', 'score, leave']);
    expect(byLabel(rows, 'RLAMC Depth').values).toEqual(['—', '—', '2']);
    expect(byLabel(rows, 'RLAMC Search').values).toEqual(['—', '—', 'lamc, topk']);
    expect(byLabel(rows, 'RLAMC Last Ply').values).toEqual(['—', '—', '1, 0']);
    expect(byLabel(rows, 'RLAMC Finish').values).toEqual(['—', '—', 'yes, no']);
    // Every one of MAGPIE's settings has a row: 14 numbers, 2 switches and
    // the features of LAMC's; the depth, the pre-endgame and 10 per level of
    // RLAMC's.
    expect(labels(rows).filter((l) => l.startsWith('LAMC '))).toHaveLength(17);
    expect(labels(rows).filter((l) => l.startsWith('RLAMC '))).toHaveLength(12);
    // Without a player that has one on, a search's own rows are not listed.
    expect(labels(playerRows([simPlayer])).some((l) => l.startsWith('LAMC ') || l.startsWith('RLAMC '))).toBe(false);
    // The job's static opening.
    const value = (autoplay_static_bag: number) =>
      byLabel(jobSettings({ ...config, games: { ...config.games!, autoplay_static_bag } }), 'Static Opening').value;
    expect(value(0)).toBe('no');
    expect(value(20)).toBe('until bag ≤ 20');
    expect(labels(jobSettings(opening))).not.toContain('Static Opening');
  });
});
