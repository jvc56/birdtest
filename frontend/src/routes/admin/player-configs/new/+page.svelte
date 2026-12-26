<script lang="ts">
  import { onMount } from 'svelte';
  import { goto } from '$app/navigation';
  import { optionalIntList, optionalNumber } from '$lib/format';
  import { api, errorText, type InputData } from '$lib/api';
  import { PLAY_CHOOSER_MIN_MAGPIE, STEER_NUMBERS, steerLeastBudget, tablesFor } from '$lib/playChooser';
  import {
    DEFAULT_FEATURES,
    LAMC_FLAGS,
    LAMC_NUMBERS,
    PLAY_FEATURES,
    RLAMC_LEVEL_NUMBERS,
    RLAMC_MAX_DEPTH,
    RLAMC_MIN_PLAY_ITERATIONS,
    ROLLOUT_MIN_MAGPIE,
    lamcDefault,
    type RlamcLevel
  } from '$lib/rolloutSearch';

  let name = '';
  let recorderType = 'best';
  let sortStrategy: string = 'equity';
  // Files are picked from imported rows rather than typed: a config pins exact
  // bytes, which is what lets a worker be checked against them.
  let files: InputData[] = [];
  let kwgId = '';
  let klvId = '';
  let winpctId = '';
  // Which of the three kinds of player this is.
  let kind: 'static' | 'simming' | 'play_chooser' = 'static';
  $: simming = kind === 'simming';
  // PlayChooser picks every move (MAGPIE 0.3.0): it makes the search settings
  // itself, so the form offers only what it reads.
  $: chooses = kind === 'play_chooser';
  let maxIterations = 1000;
  // Blank is no budget.
  let movegensPerMove: number | null = null;
  let numPlies = 2;
  let numPlays = 10;
  // MAGPIE's default. A static player's list is sized by it too: an opening-rack
  // job cannot report more plays per rack than this.
  let staticNumPlays = 100;
  let numPlaysRecorded = 10;
  let numPliesRecorded = 2;
  let stoppingPct = 99;
  // The server takes a stopping percentage strictly between 0 and 100, which
  // `min` and `max` cannot say: they let both ends through. The browser
  // holds the form back with this instead.
  let stoppingInput: HTMLInputElement | undefined;
  $: stoppingInput?.setCustomValidity(
    stoppingPct > 0 && stoppingPct < 100 ? '' : 'Stopping % must be above 0 and below 100.'
  );
  let useInference = false;
  // The data tables of a simming or PlayChooser player (MAGPIE 0.3.0); '' is none.
  let patId = '';
  let inftempId = '';
  let pegadjustId = '';
  // PlayChooser is built to use the tables that belong to the player's files,
  // so choosing it picks them, and again for another lexicon or leaves; a
  // simmer starts without any, as every simmer before them played.
  let tablesOf = '';
  $: wantedTables = chooses ? `${kwgId}/${klvId}` : '';
  $: if (wantedTables !== tablesOf) {
    tablesOf = wantedTables;
    const own = chooses ? tablesFor(files, kwgId, klvId) : { pat: '', inftemp: '', pegadjust: '' };
    patId = own.pat;
    inftempId = own.inftemp;
    pegadjustId = own.pegadjust;
  }
  // Temperatures are read only by a player that infers, and steering works
  // only with them.
  $: usesTemperatures = (chooses || (simming && useInference)) && inftempId !== '';
  let steerOn = false;
  // Neither stays chosen, greyed out, for a player that would be made without it.
  $: if (simming && !useInference) inftempId = '';
  $: if (simming && !usesTemperatures) steerOn = false;
  let steerNumbers: Record<string, number | '' | null> = Object.fromEntries(STEER_NUMBERS.map((f) => [f.key, '']));
  $: steers = simming && steerOn && usesTemperatures;
  $: steerBudget = steerLeastBudget(optionalNumber(steerNumbers.racks), optionalNumber(steerNumbers.rollouts));
  $: steerProblem =
    steers && movegensPerMove && movegensPerMove < steerBudget
      ? `Steering can take a quarter of ${steerBudget.toLocaleString()} movegens: give the player at least that many a move, or none to have no budget, or steer with fewer racks or rollouts.`
      : '';
  // The opening book PlayChooser plays from where a contributor has it.
  let chooserBook = true;
  let showAdvanced = false;
  // Exhaustive on purpose: any MAGPIE option not stated here falls back to
  // whatever a worker's own process happens to have, which can differ across
  // workers.
  let useWordmap = true;
  // No word info table (-wit) or rack info table (-rit) choice: MAGPIE retired
  // both, the settings have no effect, and the server stores false for a
  // config that does not state them.
  // Blank means "MAGPIE's default" (see optionalNumber).
  const optional = optionalNumber;
  let minPlayIterations: number | '' = '';
  let threshold = '';
  let samplingRule = '';
  let inferenceMargin: number | '' = '';
  let utilityWWinpct: number | '' = '';
  let utilityWSpread: number | '' = '';
  let utilitySpreadScale: number | '' = '';
  let movegenMargin: number | '' = '';
  // Endgame and pre-endgame solving, for games and game-pairs jobs. The
  // endgame is the switch for both: the pre-endgame scores its emptier
  // scenarios with endgame solves, so it cannot run without one.
  let solveEndgame = false;
  // Its first move of each game from the opening book published for its
  // lexicon (MAGPIE 0.2.0), for games and game-pairs jobs.
  let openingBook = false;
  // MAGPIE's own `eplies` default. The server has none to fill in: the depth
  // is the endgame's switch (0 is off), so the form always states it.
  let endgamePlies = 6;
  let runPeg = false;
  // Pre-filled below MAGPIE's own 4: at 4, with the default schedule and
  // nested lookahead, one game took minutes on two threads.
  let pegMaxBag = 2;
  let showPegAdvanced = false;
  // Blank means MAGPIE's default, which the server writes into the config.
  let pegStageTopK = '';
  let pegScenarioStride: number | '' = '';
  let pegOppModel = '';
  let pegNested = true;
  let pegNestedCandCaps = '';
  let pegNestedMaxDepth: number | '' = '';
  let pegNestedStrides = '';
  $: if (!solveEndgame) runPeg = false;
  // How a simmer's rollouts choose their plays (MAGPIE 0.2.0): all off unless
  // asked for. A blank number is MAGPIE's default, which the server writes
  // into the config; the placeholders show it.
  let simFinish = false;
  let lamcOn = false;
  let lamcNumbers: Record<string, number | '' | null> = Object.fromEntries(LAMC_NUMBERS.map((f) => [f.key, '']));
  let lamcFlags: Record<string, boolean> = Object.fromEntries(LAMC_FLAGS.map((f) => [f.key, f.default]));
  let lamcFeatures: string[] = [...DEFAULT_FEATURES];
  let rlamcOn = false;
  let rlamcDepth = 1;
  let rlamcPreEndgame = true;
  type LevelForm = {
    numbers: Record<string, number | '' | null>;
    decision_cache: boolean;
    search: RlamcLevel['search'];
    finish: boolean;
  };
  const newLevel = (): LevelForm => ({
    numbers: Object.fromEntries(RLAMC_LEVEL_NUMBERS.map((f) => [f.key, ''])),
    decision_cache: true,
    search: 'lamc',
    finish: true
  });
  let rlamcLevels: LevelForm[] = [newLevel()];
  // One level per depth: a deeper search adds levels at their defaults, a
  // shallower one drops the deepest.
  $: if (rlamcLevels.length !== rlamcDepth && rlamcDepth >= 1 && rlamcDepth <= RLAMC_MAX_DEPTH) {
    rlamcLevels =
      rlamcLevels.length > rlamcDepth
        ? rlamcLevels.slice(0, rlamcDepth)
        : [...rlamcLevels, ...Array.from({ length: rlamcDepth - rlamcLevels.length }, newLevel)];
  }
  function toggleFeature(feature: string, on: boolean) {
    lamcFeatures = on
      ? PLAY_FEATURES.filter((f) => f === feature || lamcFeatures.includes(f))
      : lamcFeatures.filter((f) => f !== feature);
  }
  /** The numbers stated, blanks left out for the server to fill. */
  function stated(numbers: Record<string, number | '' | null>): Record<string, number> {
    const out: Record<string, number> = {};
    for (const [key, value] of Object.entries(numbers)) {
      const number = optional(value);
      if (number !== null) out[key] = number;
    }
    return out;
  }
  let error = '';
  // Whether `error` is the last submit's: only that is cleared by an edit, not
  // a failure to load the form's choices.
  let fromSubmit = false;
  let busy = false;

  $: lexica = files.filter((f) => f.role === 'kwg');
  $: leaves = files.filter((f) => f.role === 'klv');
  // A table of another kind was filed as a win% model until 2026-12; the server
  // refuses one, and MAGPIE cannot read it as one.
  $: winpcts = files.filter((f) => f.role === 'winpct' && f.name.startsWith('winpct'));
  // The tables fitted on the 21 by 21 board are named so; every job plays on 15.
  $: pats = files.filter((f) => f.role === 'pat' && !f.name.endsWith('_super21'));
  $: inftemps = files.filter((f) => f.role === 'inftemp');
  $: pegadjusts = files.filter((f) => f.role === 'pegadjust');
  // A simming or PlayChooser player loads a win% model; a static one never opens it.
  $: if (kind === 'static') winpctId = '';

  function label(file: InputData): string {
    return `${file.name} (${file.tarball_date}, ${file.sha256.slice(0, 8)})`;
  }

  function firstOfRole(role: string): string {
    return files.find((f) => f.role === role)?.id ?? '';
  }

  onMount(async () => {
    try {
      files = await api.inputData();
    } catch (e) {
      error = `Could not load input data: ${errorText(e)}`;
      return;
    }
    // Filtered from `files` here rather than read off the `$:` arrays above:
    // those are recomputed on the update cycle, not on assignment, so they
    // would still be empty on the next line and every default would be ''.
    kwgId = firstOfRole('kwg');
    klvId = firstOfRole('klv');
  });

  /** A list field's numbers, or throws naming the field. */
  function listField(text: string, label: string): number[] | null {
    const parsed = optionalIntList(text);
    if ('error' in parsed) throw new Error(`${label}: ${parsed.error}`);
    return parsed.values;
  }

  async function submit() {
    busy = true;
    error = '';
    try {
      // PlayChooser runs the solvers itself.
      const solves = solveEndgame && !chooses;
      const peg = solves && runPeg;
      const nested = peg && pegNested;
      const created = await api.createPlayerConfig({
        name,
        recorder_type: recorderType,
        // A simmer's sort chooses the plays it simulates; a static player's,
        // the play it makes.
        sort_strategy: chooses ? 'equity' : sortStrategy,
        kwg_id: kwgId,
        klv_id: klvId,
        winpct_id: simming || chooses ? winpctId || null : null,
        max_iterations: simming ? maxIterations : null,
        num_plies: simming ? numPlies : null,
        num_plays: simming ? numPlays : chooses ? null : staticNumPlays,
        num_plays_recorded: numPlaysRecorded,
        num_plies_recorded: simming || chooses ? numPliesRecorded : null,
        stopping_pct: simming ? stoppingPct : null,
        use_inference: simming ? useInference : null,
        // Always 0 for a simmer: a time limit makes results depend on the
        // contributor's hardware, so the iteration budget bounds a simulation.
        time_limit_secs: simming ? 0 : null,
        // Any player may state one; blank is no budget. PlayChooser needs one.
        movegens_per_move: optional(movegensPerMove),
        use_wordmap: useWordmap,
        // Left blank, the server writes MAGPIE's default into the config. These
        // are simulation settings, which a static player states none of: the
        // server refuses one that does.
        min_play_iterations: simming ? optional(minPlayIterations) : null,
        threshold: (simming && threshold) || null,
        sampling_rule: (simming && samplingRule) || null,
        // These four PlayChooser reads too.
        inference_margin: simming || chooses ? optional(inferenceMargin) : null,
        utility_w_winpct: simming || chooses ? optional(utilityWWinpct) : null,
        utility_w_spread: simming || chooses ? optional(utilityWSpread) : null,
        utility_spread_scale: simming || chooses ? optional(utilitySpreadScale) : null,
        movegen_margin: optional(movegenMargin),
        // 0 solves nothing. The pre-endgame's settings are stated only when it
        // runs, and the nested ones only with nested lookahead: the server
        // refuses a setting nothing would read.
        opening_book: openingBook && !chooses,
        endgame_plies: solves ? endgamePlies : 0,
        peg_max_bag: peg ? pegMaxBag : 0,
        peg_stage_top_k: peg ? listField(pegStageTopK, 'PEG Schedule') : null,
        peg_scenario_stride: peg ? optional(pegScenarioStride) : null,
        peg_opp_model: (peg && pegOppModel) || null,
        peg_nested: peg ? pegNested : null,
        peg_nested_cand_caps: nested ? listField(pegNestedCandCaps, 'Nested Caps') : null,
        peg_nested_max_depth: nested ? optional(pegNestedMaxDepth) : null,
        peg_nested_strides: nested ? listField(pegNestedStrides, 'Nested Strides') : null,
        // Simulation settings: a static player states none of them.
        sim_finish: simming ? simFinish : null,
        lamc: !simming
          ? null
          : lamcOn
            ? { enabled: true, ...stated(lamcNumbers), ...lamcFlags, features: lamcFeatures }
            : { enabled: false },
        rlamc: !simming
          ? null
          : rlamcOn
            ? {
                enabled: true,
                depth: rlamcDepth,
                pre_endgame: rlamcPreEndgame,
                levels: rlamcLevels.map((level) => ({
                  ...stated(level.numbers),
                  decision_cache: level.decision_cache,
                  search: level.search,
                  finish: level.finish
                }))
              }
            : { enabled: false },
        // Without `book`, the server fills in the lexicon's published one.
        play_chooser: !chooses ? null : chooserBook ? {} : { book: null },
        inference_steer: !simming ? null : steers ? { enabled: true, ...stated(steerNumbers) } : { enabled: false },
        pat_id: simming || chooses ? patId || null : null,
        inftemp_id: usesTemperatures ? inftempId : null,
        pegadjust_id: simming || chooses ? pegadjustId || null : null
      });
      goto('/admin/player-configs');
      return created;
    } catch (e) {
      error = errorText(e);
      fromSubmit = true;
    } finally {
      busy = false;
    }
  }
</script>

<h1 class="mb-6 text-2xl font-semibold">New player</h1>

<form class="card max-w-2xl space-y-4" on:submit|preventDefault={submit} on:input={() => { if (fromSubmit) { error = ''; fromSubmit = false; } }}>
  <div>
    <label class="label" for="name">Name</label>
    <input id="name" class="input" bind:value={name} placeholder="simmer-NWL23-4ply" maxlength="100" required />
  </div>

  <div class="grid grid-cols-2 gap-3">
    <div>
      <label class="label" for="recorder">Move Recorder (-r)</label>
      <select id="recorder" class="input" bind:value={recorderType}>
        <option value="best">best — keep only the top-ranked move (right for games jobs)</option>
        <option value="equity">equity — keep every move within the equity margin</option>
        <option value="all">all — keep every move</option>
      </select>
      <p class="mt-1 text-xs text-muted-foreground">
        This decides what move generation <em>keeps</em>, not which move is played.
        <strong>best</strong> throws away every candidate but the winner, so a static player
        using it can only ever report one move per position. A simmer is unaffected: it ranks
        every play up to its number of plays, whatever the recorder. Right for games jobs, where
        only the move played matters. A static opening-rack player wants a ranking, so it needs
        <strong>all</strong> unless it records exactly one play. (<strong>equity</strong> keeps only
        the moves within the equity margin of the best, which can be fewer than it reports.)
      </p>
    </div>
    <div>
      <label class="label" for="kwg">Lexicon (-l)</label>
      <select id="kwg" class="input" bind:value={kwgId} required>
        {#each lexica as file}<option value={file.id}>{label(file)}</option>{/each}
      </select>
    </div>
    <div>
      <label class="label" for="klv">Leaves (-k)</label>
      <select id="klv" class="input" bind:value={klvId} required>
        {#each leaves as file}<option value={file.id}>{label(file)}</option>{/each}
      </select>
    </div>
    {#if simming || chooses}
      <div>
        <label class="label" for="winpct">Win % Model (-winpct)</label>
        <select id="winpct" class="input" bind:value={winpctId} required>
          <option value="">choose one</option>
          {#each winpcts as file}<option value={file.id}>{label(file)}</option>{/each}
        </select>
      </div>
    {/if}
  </div>
  <p class="text-xs text-muted-foreground">
    Files are pinned by content, not by name: a player names exact bytes, and a
    worker whose copy does not match declines the task rather than contributing
    something incomparable. New data means a new player — clone this one once
    the newer files are imported. A static player must not name a win% model or a
    data table, because MAGPIE never loads one for it.
  </p>

  <div>
    <label class="label" for="npres">Moves Recorded (maxnumdplays)</label>
    <input id="npres" type="number" min="1" required class="input" bind:value={numPlaysRecorded} />
    <p class="mt-1 text-xs text-muted-foreground">
      How many ranked plays birdtest stores per analysed position. Separate from
      how many are generated or simulated, and never more than that: an
      opening-rack job refuses a player that reports more plays than it generates.
    </p>
  </div>

  {#if kind === 'static'}
    <div>
      <label class="label" for="nps">Moves Generated (-np)</label>
      <input id="nps" type="number" min="1" required class="input" bind:value={staticNumPlays} />
      <p class="mt-1 text-xs text-muted-foreground">
        How many plays move generation keeps. An opening-rack analysis ranks these, so
        it must be at least the plays to report.
      </p>
    </div>
  {/if}

  <fieldset class="space-y-1" data-testid="player-kind">
    <legend class="label">Chooses Its Moves By</legend>
    <div class="flex flex-wrap gap-x-6 gap-y-1">
      <label class="flex items-center gap-2 text-sm">
        <input type="radio" name="kind" value="static" bind:group={kind} />
        Static Player
      </label>
      <label class="flex items-center gap-2 text-sm">
        <input type="radio" name="kind" value="simming" bind:group={kind} />
        Simming Player
      </label>
      <label class="flex items-center gap-2 text-sm">
        <input type="radio" name="kind" value="play_chooser" bind:group={kind} />
        PlayChooser
      </label>
    </div>
    {#if chooses}
      <p class="text-xs text-muted-foreground">
        MAGPIE's PlayChooser picks every move. From what a move may cost (Movegens per Move, below) it
        decides how many plays to simulate and how deep, whether to infer first, and which solver to
        run near the end of the game, so none of that is set here. For games and game-pairs jobs, with
        intra-game threading; needs MAGPIE {PLAY_CHOOSER_MIN_MAGPIE} or later, and a job using this
        player gets that floor.
      </p>
    {/if}
  </fieldset>

  {#if chooses}
    <div class="grid grid-cols-2 gap-3">
      <div>
        <label class="label" for="npr">Plies Recorded (shplies)</label>
        <input id="npr" type="number" min="1" required class="input" bind:value={numPliesRecorded} />
      </div>
      <label class="flex items-end gap-2 text-sm">
        <input type="checkbox" bind:checked={chooserBook} />
        Opening Book, Where Installed
      </label>
    </div>
    <p class="text-xs text-muted-foreground">
      The book published for the player's lexicon, if there is one. A contributor without it takes the
      job all the same, and simulates the first move.
    </p>
  {/if}

  {#if simming}
    <div class="grid grid-cols-2 gap-3">
      <!-- The server's minimums: a simmer simulates at least 1 ply, and with one
           candidate MAGPIE plays it without simulating. -->
      <div><label class="label" for="iters">Maximum Total Iterations (-i)</label><input id="iters" type="number" min="1" class="input" bind:value={maxIterations} /></div>
      <div><label class="label" for="num_plies">Plies (-pl)</label><input id="num_plies" type="number" min="1" class="input" bind:value={numPlies} /></div>
      <div>
        <label class="label" for="np">Moves Generated (-np)</label><input id="np" type="number" min="2" class="input" bind:value={numPlays} />
        <p class="mt-1 text-xs text-muted-foreground">At least 2: with one, MAGPIE plays it without simulating.</p>
      </div>
      <div><label class="label" for="npr">Plies Recorded (shplies)</label><input id="npr" type="number" min="1" class="input" bind:value={numPliesRecorded} /></div>
      <div><label class="label" for="sc">Stopping % (-sc)</label><input id="sc" type="number" step="any" min="0" max="100" class="input" bind:this={stoppingInput} bind:value={stoppingPct} /></div>
      <p class="text-sm">No time limit: a simulation stops at its iteration budget, so what it finds does not depend on the contributor's hardware.</p>
      <label class="flex items-end gap-2 text-sm">
        <input type="checkbox" bind:checked={useInference} />
        Uses Inference (-si)
      </label>
    </div>

    <fieldset class="space-y-3 rounded border p-3" data-testid="rollout-search">
      <legend class="px-1 text-sm font-medium">Rollouts</legend>
      <p class="text-xs text-muted-foreground">
        How the simulation's rollouts choose their plays. Any of these on needs MAGPIE
        {ROLLOUT_MIN_MAGPIE} or later: a job using this player gets that floor. All off, the player
        plays as every player before them did.
      </p>
      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" bind:checked={simFinish} />
        Rollout Finish (-sfinish1)
      </label>
      <p class="text-xs text-muted-foreground">
        A rollout whose bag is empty at its horizon plays on to the end of the game by static equity.
      </p>

      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" bind:checked={lamcOn} />
        LAMC (-lamc1)
      </label>
      {#if lamcOn}
        <p class="text-xs text-muted-foreground">
          Locally Adaptive Monte Carlo picks the plays the simulation considers by short rollouts
          over a model of the plays' features. Blank is MAGPIE's default, shown.
        </p>
        <div class="grid grid-cols-2 gap-3 sm:grid-cols-3">
          {#each LAMC_NUMBERS as f (f.key)}
            <div>
              <label class="label" for="lamc-{f.key}">{f.label} ({f.option})</label>
              <input
                id="lamc-{f.key}"
                type="number"
                min={f.min}
                max={f.max}
                step={f.decimal ? 'any' : 1}
                class="input"
                placeholder={String(lamcDefault(f.key, rlamcOn))}
                bind:value={lamcNumbers[f.key]}
              />
            </div>
          {/each}
          {#each LAMC_FLAGS as f (f.key)}
            <label class="flex items-end gap-2 text-sm">
              <input type="checkbox" bind:checked={lamcFlags[f.key]} />
              {f.label} ({f.option})
            </label>
          {/each}
        </div>
        <fieldset>
          <legend class="label">Features (-lamcfeatures)</legend>
          <div class="grid grid-cols-3 gap-1 sm:grid-cols-4">
            {#each PLAY_FEATURES as feature}
              <label class="flex items-center gap-2 text-sm">
                <input
                  type="checkbox"
                  checked={lamcFeatures.includes(feature)}
                  on:change={(e) => toggleFeature(feature, e.currentTarget.checked)}
                />
                {feature}
              </label>
            {/each}
          </div>
          {#if lamcFeatures.length === 0}<p class="field-error">Choose at least one feature.</p>{/if}
        </fieldset>
      {/if}

      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" bind:checked={rlamcOn} />
        RLAMC (-rlamc1)
      </label>
      {#if rlamcOn}
        <p class="text-xs text-muted-foreground">
          Recursive rollouts: at the plies each level names, the player on turn chooses its play by a
          small search of its own instead of the top play by static equity. With RLAMC on, a blank
          Minimum Iterations per Play is {RLAMC_MIN_PLAY_ITERATIONS}, and LAMC's blank rounds and
          evaluated plays are 24 and 256, as in MAGPIE.
        </p>
        <div class="grid grid-cols-2 gap-3">
          <div>
            <label class="label" for="rlamcdepth">Depth (-rlamcdepth)</label>
            <input id="rlamcdepth" type="number" min="1" max={RLAMC_MAX_DEPTH} required class="input" bind:value={rlamcDepth} />
          </div>
          <label class="flex items-end gap-2 text-sm">
            <input type="checkbox" bind:checked={rlamcPreEndgame} />
            Preendgame Rule (-rlamcpeg)
          </label>
        </div>
        {#each rlamcLevels as level, index}
          <fieldset class="space-y-2 rounded border p-2">
            <legend class="px-1 text-sm">Level {index + 1}</legend>
            <div class="grid grid-cols-2 gap-3 sm:grid-cols-4">
              <div>
                <label class="label" for="rlamc-search-{index}">Search (-rlamcsearch)</label>
                <select id="rlamc-search-{index}" class="input" bind:value={level.search}>
                  <option value="lamc">lamc</option>
                  <option value="topk">topk</option>
                </select>
              </div>
              {#each RLAMC_LEVEL_NUMBERS as f (f.key)}
                <div>
                  <label class="label" for="rlamc-{f.key}-{index}">{f.label} ({f.option})</label>
                  <input
                    id="rlamc-{f.key}-{index}"
                    type="number"
                    min={f.min}
                    max={f.max}
                    step="1"
                    class="input"
                    placeholder={String(f.default)}
                    bind:value={level.numbers[f.key]}
                  />
                </div>
              {/each}
              <label class="flex items-end gap-2 text-sm">
                <input type="checkbox" bind:checked={level.decision_cache} />
                Decision Cache (-rlamccache)
              </label>
              <label class="flex items-end gap-2 text-sm">
                <input type="checkbox" bind:checked={level.finish} />
                Finish (-rlamcfinish)
              </label>
            </div>
          </fieldset>
        {/each}
        <p class="text-xs text-muted-foreground">
          Candidates and Margin are read by a top-k search, Pool Size and Rounds by a LAMC search;
          every level states all of them.
        </p>
      {/if}
    </fieldset>
  {/if}

  {#if simming || chooses}
    <fieldset class="space-y-3 rounded border p-3" data-testid="data-tables">
      <legend class="px-1 text-sm font-medium">Data Tables</legend>
      <p class="text-xs text-muted-foreground">
        Three small files that MAGPIE's evaluation reads, each made for a lexicon or its leaves. A
        contributor without one downloads it with the task.
        {#if chooses}
          Those of the lexicon and leaves above are picked.
        {:else}
          With any of them the player needs MAGPIE {PLAY_CHOOSER_MIN_MAGPIE} or later, and plays only
          games and game-pairs jobs.
        {/if}
      </p>
      <div class="grid grid-cols-2 gap-3">
        <div>
          <label class="label" for="pat">PAT Weights (-pat)</label>
          <select id="pat" class="input" bind:value={patId}>
            <option value="">none</option>
            {#each pats as file}<option value={file.id}>{label(file)}</option>{/each}
          </select>
          <p class="mt-1 text-xs text-muted-foreground">
            Values the board position when plays are ranked. Needs the win% model of the job's letter
            distribution, winpct_english for English.
          </p>
        </div>
        <div>
          <label class="label" for="pegadjust">Preendgame Adjustments (-pegadjust)</label>
          <select id="pegadjust" class="input" bind:value={pegadjustId}>
            <option value="">none</option>
            {#each pegadjusts as file}<option value={file.id}>{label(file)}</option>{/each}
          </select>
          <p class="mt-1 text-xs text-muted-foreground">Corrects leave values as the bag runs out.</p>
        </div>
        <div>
          <label class="label" for="inftemp">Inference Temperatures (-inftemps)</label>
          <select id="inftemp" class="input" bind:value={inftempId} disabled={simming && !useInference}>
            <option value="">none</option>
            {#each inftemps as file}<option value={file.id}>{label(file)}</option>{/each}
          </select>
          <p class="mt-1 text-xs text-muted-foreground">
            {#if simming && !useInference}
              For a player that uses inference.
            {:else if usesTemperatures}
              Inference weighs every rack the opponent may hold, so MAGPIE ignores the Inference Margin.
            {:else}
              Has inference weigh every rack the opponent may hold, in place of the Inference Margin.
            {/if}
          </p>
        </div>
      </div>
      {#if simming}
        <label class="flex items-center gap-2 text-sm" title={usesTemperatures ? '' : 'Steering needs inference temperatures'}>
          <input type="checkbox" bind:checked={steerOn} disabled={!usesTemperatures} />
          Steered Inference (-isteer)
        </label>
        <p class="text-xs text-muted-foreground">
          Short simulations of a sample of the racks the opponent may hold sharpen the inference. Works
          only with inference temperatures. Blank is MAGPIE's default, shown.
        </p>
        {#if steers}
          <div class="grid grid-cols-3 gap-3">
            {#each STEER_NUMBERS as f (f.key)}
              <div>
                <label class="label" for="steer-{f.key}">{f.label} ({f.option})</label>
                <input
                  id="steer-{f.key}"
                  type="number"
                  min={f.min}
                  max={f.max}
                  step="1"
                  class="input"
                  placeholder={String(f.default)}
                  bind:value={steerNumbers[f.key]}
                />
              </div>
            {/each}
          </div>
          {#if steerProblem}<p class="field-error">{steerProblem}</p>{/if}
        {/if}
      {/if}
    </fieldset>
  {/if}

  {#if !chooses}
    <div>
      <label class="label" for="sort">Sorted By (-s)</label>
      <select id="sort" class="input" bind:value={sortStrategy}>
        <option value="equity">equity — score plus leave value (the standard player)</option>
        <option value="score">score — raw score only</option>
      </select>
      <p class="mt-1 text-xs text-muted-foreground">
        {simming
          ? 'Which plays are simulated: the top Moves Generated by this.'
          : 'Which play is made: the top one by this.'}
      </p>
    </div>

    <fieldset class="space-y-3 rounded border p-3" data-testid="opening-book">
      <legend class="px-1 text-sm font-medium">Opening Book</legend>
      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" bind:checked={openingBook} />
        Opens with the Opening Book (-book1)
      </label>
      <p class="text-xs text-muted-foreground">
        On each game's first turn, with a full rack on an empty board, the player makes the best
        play of the opening book published for its lexicon instead of generating or simulating
        one; after that it plays as set below. Only lexica with a published book take it. The
        config pins the book's bytes, and contributors install it with
        <code>./download_data.sh --book</code> (CSW24's is 1.3&nbsp;GB). For games and game-pairs
        jobs on the board, letter distribution, bingo bonus and variant the book was made for;
        it needs MAGPIE {ROLLOUT_MIN_MAGPIE} or later.
      </p>
    </fieldset>

    <fieldset class="space-y-3 rounded border p-3">
      <legend class="px-1 text-sm font-medium">Endgame and Preendgame</legend>
      <p class="text-xs text-muted-foreground">
        For games and game-pairs jobs; an opening-rack job never reaches a small bag, and a
        leave job refuses a player that solves. No time limit applies: the depth and the
        schedule bound the work, so the player is as strong on a slow machine as a fast one.
      </p>
      <div class="grid grid-cols-2 gap-3">
        <label class="flex items-end gap-2 text-sm">
          <input type="checkbox" bind:checked={solveEndgame} />
          Uses Endgame
        </label>
        {#if solveEndgame}
          <div>
            <label class="label" for="eplies">Endgame Plies (-eplies1)</label>
            <input id="eplies" type="number" min="1" max="25" required class="input" bind:value={endgamePlies} />
          </div>
        {/if}
        <label class="flex items-end gap-2 text-sm" title={solveEndgame ? '' : 'The pre-endgame needs endgame solving'}>
          <input type="checkbox" bind:checked={runPeg} disabled={!solveEndgame} />
          Uses Preendgame
        </label>
        {#if runPeg}
          <div>
            <label class="label" for="pegbag">Preendgame Maximum Bag (-pegbag1)</label>
            <input id="pegbag" type="number" min="1" max="4" required class="input" bind:value={pegMaxBag} />
          </div>
        {/if}
      </div>
      {#if runPeg}
        <p class="text-xs text-muted-foreground">
          Cost grows steeply with the bag and the schedule: at a bag of 4 with the default
          schedule and nested lookahead, a single game can take minutes. Prefer a smaller
          games-per-task for jobs with this player.
        </p>
        <button type="button" class="text-sm text-muted-foreground underline" on:click={() => (showPegAdvanced = !showPegAdvanced)}>
          {showPegAdvanced ? 'Hide' : 'Show'} pre-endgame schedule
        </button>
        {#if showPegAdvanced}
          <div class="grid grid-cols-2 gap-3">
            <div>
              <label class="label" for="pegtopk">PEG Schedule (-pegtopk1)</label>
              <input id="pegtopk" class="input" bind:value={pegStageTopK} placeholder="32, 16, 8, 4, 2" />
            </div>
            <div>
              <label class="label" for="pegstride">PEG Stride (-pegstride1)</label>
              <input id="pegstride" type="number" min="1" class="input" bind:value={pegScenarioStride} placeholder="1" />
            </div>
            <div>
              <label class="label" for="pegopp">PEG Opponent (-pegpess1)</label>
              <select id="pegopp" class="input" bind:value={pegOppModel}>
                <option value="">MAGPIE default (rational)</option>
                <option value="rational">rational</option>
                <option value="pessimistic">pessimistic</option>
              </select>
            </div>
            <label class="flex items-end gap-2 text-sm">
              <input type="checkbox" bind:checked={pegNested} />
              Nested Lookahead (-pegnested1)
            </label>
            {#if pegNested}
              <div>
                <label class="label" for="pegncaps">Nested Caps (-pegncaps)</label>
                <input id="pegncaps" class="input" bind:value={pegNestedCandCaps} placeholder="8, 4, 2" />
              </div>
              <div>
                <label class="label" for="pegndepth">Nested Depth (-pegndepth)</label>
                <input id="pegndepth" type="number" min="1" max="4" class="input" bind:value={pegNestedMaxDepth} placeholder="1" />
              </div>
              <div>
                <label class="label" for="pegnstrides">Nested Strides, Bag 1–4 (-pegnstrides)</label>
                <input id="pegnstrides" class="input" bind:value={pegNestedStrides} placeholder="1, 1, 5, 7" />
              </div>
            {/if}
          </div>
        {/if}
      {/if}
    </fieldset>

  {/if}

  <div>
    <label class="label" for="movegens">Movegens per Move (-mb)</label>
    <input
      id="movegens"
      type="number"
      min="1"
      class="input"
      required={chooses}
      placeholder={chooses ? 'required' : 'no budget'}
      bind:value={movegensPerMove}
    />
    <p class="mt-1 text-xs text-muted-foreground">
      The move generations the player may spend choosing one move: its inference, simulation
      and solving together. When it is spent the player plays its best move so far, even short
      of the minimum iterations. Unlike a time limit it is the same work on any machine.
      {#if chooses}
        PlayChooser plans each move from it, so it must have one.
      {:else}
        Leave it empty for no budget. A static player that does not solve generates once a move, so a
        budget never binds for one.
      {/if}
    </p>
  </div>

  <button type="button" class="text-sm text-muted-foreground underline" on:click={() => (showAdvanced = !showAdvanced)}>
    {showAdvanced ? 'Hide' : 'Show'} advanced options
  </button>

  {#if showAdvanced}
    <div class="grid grid-cols-2 gap-3 rounded border p-3">
      <label class="flex items-end gap-2 text-sm">
        <input type="checkbox" bind:checked={useWordmap} />
        Wordmap (-w)
      </label>
      {#if !chooses}
        <div>
          <label class="label" for="minpi">Minimum Iterations per Play (-mi)</label>
          <input
            id="minpi"
            type="number"
            class="input"
            placeholder={simming && rlamcOn ? String(RLAMC_MIN_PLAY_ITERATIONS) : ''}
            bind:value={minPlayIterations}
          />
        </div>
        <div>
          <label class="label" for="threshold">Stopping Threshold Rule (-th)</label>
          <select id="threshold" class="input" bind:value={threshold}>
            <option value="">MAGPIE default</option>
            <option value="none">none</option>
            <option value="gk16">gk16</option>
          </select>
        </div>
        <div>
          <label class="label" for="samplingrule">Sampling Rule (-sa)</label>
          <select id="samplingrule" class="input" bind:value={samplingRule}>
            <option value="">MAGPIE default</option>
            <option value="round_robin">round_robin</option>
            <option value="top_two_ids">top_two_ids</option>
          </select>
        </div>
      {/if}
      <div>
        <label class="label" for="im">Inference Margin (-im)</label>
        <input id="im" type="number" step="any" class="input" bind:value={inferenceMargin} />
        {#if usesTemperatures}
          <p class="mt-1 text-xs text-muted-foreground">Ignored: the player has inference temperatures.</p>
        {/if}
      </div>
      <div>
        <label class="label" for="uwin">Win % Utility Weight (-uwin)</label>
        <input id="uwin" type="number" step="any" class="input" bind:value={utilityWWinpct} />
      </div>
      <div>
        <label class="label" for="uspread">Spread Utility Weight (-uspread)</label>
        <input id="uspread" type="number" step="any" class="input" bind:value={utilityWSpread} />
      </div>
      <div>
        <label class="label" for="uspreadscale">Spread Utility Scale (-uspreadscale)</label>
        <input id="uspreadscale" type="number" step="any" class="input" bind:value={utilitySpreadScale} />
      </div>
      <div>
        <label class="label" for="mmargin">Movegen Margin (-mmargin)</label>
        <input id="mmargin" type="number" step="any" class="input" bind:value={movegenMargin} />
        <p class="mt-1 text-xs text-muted-foreground">
          Used only by an opening-rack job with the equity recorder; games play with a margin of 0.
        </p>
      </div>
    </div>
  {/if}

  <!-- Announced: an error that appears after a submit is otherwise silent to a
       screen reader. -->
  {#if error}<p class="field-error" role="alert">{error}</p>{/if}
  <button class="btn-primary" disabled={busy}>{busy ? 'Creating…' : 'Create'}</button>
</form>
