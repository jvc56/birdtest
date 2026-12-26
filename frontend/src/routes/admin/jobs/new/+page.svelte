<script lang="ts">
  import { onMount } from 'svelte';
  import { goto } from '$app/navigation';
  import { api, errorText, type InputData, type JobType, type PlayerConfig } from '$lib/api';
  import { blankFields, computeTime, jobTypeLabel, leavePlayerConflict, parseTargetRackCounts, targetsText, unchosenText } from '$lib/format';
  import {
    CANDIDATES_MIN_MAGPIE,
    consensusFields,
    consensusProblem as checkConsensus,
    fewestToSettle,
    ordinal,
    versionAtLeast
  } from '$lib/consensus';
  import { confidenceProblem as checkConfidence } from '$lib/matchTest';
  import { matchups as matchupsOf, matchupsAllowed, matchupSummary } from '$lib/roundRobin';
  import {
    MAX_AUTOPLAY_STATIC_BAG,
    ROLLOUT_MIN_MAGPIE
  } from '$lib/rolloutSearch';
  import {
    belowNeeded,
    gamesOnlyConflict,
    isStatic,
    moveFloor,
    neededMagpie,
    playerKind,
    staticOpeningConflict,
    type RaisedFloor
  } from '$lib/playChooser';

  let configs: PlayerConfig[] = [];
  let files: InputData[] = [];
  let error = '';
  // Whether `error` is the last submit's: only that is cleared by an edit, not
  // a failure to load the form's choices.
  let fromSubmit = false;
  let busy = false;

  let jobType: JobType = 'game_pairs';
  // Shown first wherever jobs are listed, and as the job page's title.
  let title = '';
  // Pre-filled from the server-wide floor rather than left blank: a default
  // nobody sees is how every new job quietly inherits a floor that is too low.
  let minMagpieVersion = '';
  let serverFloor = '';
  let variant = 'classic';
  let letterdistId = '';
  let layoutId = '';
  // Run-wide rules every request states. MAGPIE's defaults, which the server
  // writes in when the form leaves them as they are.
  let bingoBonus = 50;
  let simCutoff = 0.005;
  // The longest one of the job's tasks may run: an hour unless changed, here
  // or later on the job's Manage page. Ten minutes to a day, as the server
  // holds it.
  const MIN_TASK_SECONDS = 600;
  const MAX_TASK_SECONDS = 86_400;
  let maxTaskSeconds = 3600;
  $: taskLimitValid =
    Number.isInteger(maxTaskSeconds) && maxTaskSeconds >= MIN_TASK_SECONDS && maxTaskSeconds <= MAX_TASK_SECONDS;

  $: letterdists = files.filter((f) => f.role === 'letterdist');
  $: layouts = files.filter((f) => f.role === 'layout');

  function label(file: InputData): string {
    return `${file.name} (${file.tarball_date}, ${file.sha256.slice(0, 8)})`;
  }

  // Per-type fields. Only the ones the selected type uses are submitted.
  let playerConfigId = '';
  // A games or pairs job's players, ticked: one is a self-play job, more a
  // round robin of a job per pairing. Seated in the order they were ticked,
  // so the admin decides who is player 1 -- the checklist's own order is
  // newest first, which says nothing about the match -- and the preview
  // shows the seating before anything is created.
  let ticked: string[] = [];
  $: players = ticked
    .map((id) => configs.find((config) => config.id === id))
    .filter((config): config is PlayerConfig => config !== undefined);
  function tick(id: string, on: boolean) {
    ticked = on ? [...ticked.filter((t) => t !== id), id] : ticked.filter((t) => t !== id);
  }
  $: matchups = matchupsOf(players, title, (config) => config.name);
  $: roundRobin = jobType === 'games' || jobType === 'game_pairs';
  let batchSize = 1;
  // Off by default: without a test the job plays its games and stops, and the
  // test's settings are not sent (the server refuses them without the flag).
  let testEnabled = false;
  let minUnits = 1000;
  let maxUnits = 40000;
  let confidencePct = 95;
  // Keep every position the games analyse, searchable on the job's page.
  // What a games or pairs job's counts are of, for its labels.
  $: units = jobType === 'games' ? 'Games' : 'Pairs';
  let capturePositions = false;
  // Game pairs, with positions saved: only each pair's first divergence.
  let captureFirstDivergence = false;
  // How MAGPIE spends a task's threads, which matters only when a player
  // simulates: intra-game parallelism (`igp`), all of them on one game's
  // simulation, is the default.
  let threadingMode: 'igp' | 'pgp' = 'igp';
  // A games or pairs job's static opening (-apstaticbag): until the bag holds
  // this many tiles or fewer, both players play the top static-equity play.
  // 0 is never.
  let autoplayStaticBag = 0;
  let numIterations = 10000;
  // One occurrence target per generation, as MAGPIE's `leavegen` takes them:
  // the list's length is how many generations the job runs.
  let targetRackCounts = '500';
  $: targets = parseTargetRackCounts(targetRackCounts);
  let racksPerTask = 50;
  // An opening-rack task's racks, the server's default until changed. Not the
  // leave job's racksPerTask: the two defaults differ by ten times.
  let racksPerBatch = 500;
  // An opening-rack job's consensus: one analysis per rack unless asked.
  let maxResults = 1;
  let topMoves = 10;
  let winMargin = 2;

  const types: JobType[] = ['opening_rack', 'games', 'game_pairs', 'leave_generation'];

  // The two combinations job creation refuses, surfaced before the submit
  // rather than as the error that comes back from it. `-r best` is
  // MOVE_RECORD_BEST, so a static player's movegen keeps one play and the rest
  // of the ranking never exists (a simmer ranks every play up to num_plays
  // whatever its recorder). And no player reports more plays than num_plays,
  // which sizes the move list.
  $: selectedConfig = configs.find((config) => config.id === playerConfigId);
  $: selectedStatic = selectedConfig ? isStatic(selectedConfig) : false;
  $: consensusProblem =
    jobType !== 'opening_rack' || selectedStatic
      ? null
      : (checkConsensus({
          max_results_per_rack: maxResults,
          reissue_top_moves: topMoves,
          win_margin: winMargin
        }) ??
        (maxResults > 1 && /^\d+\.\d+(\.\d+)?$/.test(minMagpieVersion.trim()) &&
        !versionAtLeast(minMagpieVersion, CANDIDATES_MIN_MAGPIE)
          ? `Analysing a rack more than once needs MAGPIE ${CANDIDATES_MIN_MAGPIE} or later: set Oldest MAGPIE to at least that.`
          : null));
  $: settleAt = ordinal(
    fewestToSettle({ max_results_per_rack: maxResults, reissue_top_moves: topMoves, win_margin: winMargin })
  );
  // A job analysing a rack more than once sends its later analyses' moves,
  // which only MAGPIE 0.1.5 and later read: raising the most passes past one
  // raises the job's floor to match, once, when it is older. Keyed on the
  // most alone, so what the admin types in the floor afterwards stands: the
  // floor is read inside the function, where it is no dependency, and set here,
  // where the checks that read it are seen to come after.
  function floorFor(max: number): string {
    return max > 1 && minMagpieVersion && !versionAtLeast(minMagpieVersion, CANDIDATES_MIN_MAGPIE)
      ? CANDIDATES_MIN_MAGPIE
      : minMagpieVersion;
  }
  $: if (jobType === 'opening_rack' && !selectedStatic) minMagpieVersion = floorFor(maxResults);
  // A job that plays any of MAGPIE 0.2.0's rollout settings -- a player's
  // rollout finish, LAMC or RLAMC, or a static opening -- or 0.3.0's
  // PlayChooser, steering or data tables needs that build: an older one plays
  // without them. Its floor is raised to match when it is older, once per
  // change of what needs it, so a floor typed afterwards stands (and the
  // server refuses one too old).
  $: needed =
    jobType === 'leave_generation'
      ? null
      : neededMagpie(
          roundRobin ? players : selectedConfig ? [selectedConfig] : [],
          roundRobin ? autoplayStaticBag || 0 : 0
        );
  let raisedFor: string | null = null;
  let raised: RaisedFloor | null = null;
  $: if ((needed?.reason ?? null) !== raisedFor) {
    raisedFor = needed?.reason ?? null;
    ({ floor: minMagpieVersion, raised } = moveFloor(minMagpieVersion, raised, needed));
    // Which can be below what analysing a rack more than once needs.
    if (jobType === 'opening_rack' && !selectedStatic) minMagpieVersion = floorFor(maxResults);
  }
  $: neededProblem =
    needed && /^\d+\.\d+(\.\d+)?$/.test(minMagpieVersion.trim()) && belowNeeded(minMagpieVersion, needed)
      ? `This job plays ${needed.reason}, which needs MAGPIE ${needed.version} or later: set Oldest MAGPIE to at least that.`
      : null;
  // PlayChooser puts all of a task's threads on one move, so its jobs are igp.
  $: chooser = roundRobin ? players.find((config) => config.play_chooser) : undefined;
  $: threadingProblem =
    chooser && threadingMode === 'pgp'
      ? `${chooser.name} plays with PlayChooser, which needs intra-game parallelism.`
      : null;
  $: staticOpeningProblem = roundRobin ? staticOpeningConflict(players, autoplayStaticBag || 0) : null;
  $: confidenceProblem =
    (jobType === 'games' || jobType === 'game_pairs') && testEnabled
      ? checkConfidence(confidencePct)
      : null;
  // PlayChooser and the data tables play games alone, for either job of one player.
  $: gamesOnly = roundRobin || !selectedConfig ? null : gamesOnlyConflict(selectedConfig);
  $: openingRackConflict =
    jobType !== 'opening_rack' || !selectedConfig || gamesOnly
      ? null
      : selectedConfig.recorder_type === 'best' &&
          selectedConfig.num_plays_recorded > 1 &&
          selectedStatic
        ? `${selectedConfig.name} is static and records only the best move, so this job would store one play per rack rather than the ${selectedConfig.num_plays_recorded} it asks for.`
        : selectedConfig.num_plays < selectedConfig.num_plays_recorded
          ? `${selectedConfig.name} generates ${selectedConfig.num_plays} plays, so this job would store at most that many per rack rather than the ${selectedConfig.num_plays_recorded} it asks for.`
          : null;
  // A leave job's player plays statically on equity.
  $: leaveConflict =
    jobType !== 'leave_generation' || !selectedConfig || gamesOnly ? null : leavePlayerConflict(selectedConfig);

  onMount(async () => {
    try {
      await loadChoices();
    } catch (e) {
      error = `Could not load the players and input data: ${e instanceof Error ? e.message : String(e)}`;
    }
  });

  async function loadChoices() {
    [configs, files] = await Promise.all([api.playerConfigs(), api.inputData()]);
    if (configs.length) playerConfigId = configs[0].id;
    // The letter distribution and board are left for the admin to choose: the
    // first of each was whichever was imported first, and a job made on it
    // unnoticed played with the wrong bag or board.
    serverFloor = (await api.clientVersion()).min_magpie_version;
    minMagpieVersion = serverFloor;
  }

  function body(): Record<string, unknown> {
    const common = {
      title: title.trim(),
      job_type: jobType,
      variant,
      letterdist_id: letterdistId,
      layout_id: layoutId,
      bingo_bonus: bingoBonus,
      max_task_seconds: maxTaskSeconds,
      // A leave job's bot never simulates, so it states no cutoff: the server
      // refuses one.
      ...(jobType === 'leave_generation' ? {} : { sim_cutoff: simCutoff }),
      ...(minMagpieVersion ? { min_magpie_version: minMagpieVersion } : {})
    };
    const test = testEnabled
      ? { test_enabled: true, confidence_pct: confidencePct }
      : { test_enabled: false };
    switch (jobType) {
      case 'opening_rack':
        return {
          ...common,
          player_config_id: playerConfigId,
          racks_per_batch: racksPerBatch,
          // A static player's analyses always agree, so it gets one per rack.
          ...(selectedStatic
            ? { max_results_per_rack: 1 }
            : consensusFields({
                max_results_per_rack: maxResults,
                reissue_top_moves: topMoves,
                win_margin: winMargin
              }))
        };
      case 'games':
        return {
          ...common,
          player_config_ids: players.map((config) => config.id),
          games_per_batch: batchSize, max_games: maxUnits, ...test,
          ...(testEnabled ? { min_games: minUnits } : {}),
          capture_positions: capturePositions,
          threading_mode: threadingMode,
          autoplay_static_bag: autoplayStaticBag
        };
      case 'game_pairs':
        return {
          ...common,
          player_config_ids: players.map((config) => config.id),
          pairs_per_batch: batchSize, max_pairs: maxUnits, ...test,
          ...(testEnabled ? { min_pairs: minUnits } : {}),
          capture_positions: capturePositions,
          capture_first_divergence: capturePositions && captureFirstDivergence,
          threading_mode: threadingMode,
          autoplay_static_bag: autoplayStaticBag
        };
      case 'leave_generation':
        return {
          ...common,
          player_config_id: playerConfigId,
          num_iterations: numIterations,
          target_rack_counts: 'targets' in targets ? targets.targets : [],
          racks_per_task: racksPerTask
        };
    }
  }

  async function submit() {
    error = '';
    // A cleared number box binds as null, and the server's answer to a null
    // setting names the whole request ("data did not match any variant"),
    // not the field.
    // The browser holds a form whose required select is on its empty choice;
    // this names it should one get past, rather than sending an empty id.
    const unchosen = unchosenText({
      'a letter distribution': letterdistId,
      'a board layout': layoutId
    });
    if (unchosen) {
      error = unchosen;
      fromSubmit = true;
      return;
    }
    if (jobType === 'leave_generation' && 'error' in targets) {
      error = `Targets per generation: ${targets.error}`;
      fromSubmit = true;
      return;
    }
    if (consensusProblem) {
      error = `Analyses per rack: ${consensusProblem}`;
      fromSubmit = true;
      return;
    }
    if (confidenceProblem) {
      error = `Confidence %: ${confidenceProblem}`;
      fromSubmit = true;
      return;
    }
    if (gamesOnly) {
      error = `Player: ${gamesOnly}`;
      fromSubmit = true;
      return;
    }
    if (threadingProblem) {
      error = `Threading: ${threadingProblem}`;
      fromSubmit = true;
      return;
    }
    if (staticOpeningProblem) {
      error = `Static opening: ${staticOpeningProblem}`;
      fromSubmit = true;
      return;
    }
    if (neededProblem) {
      error = `Oldest MAGPIE: ${neededProblem}`;
      fromSubmit = true;
      return;
    }
    if (roundRobin && !matchupsAllowed(players.length)) {
      error = `Players: ${matchupSummary(players.length)}`;
      fromSubmit = true;
      return;
    }
    const request = body();
    const blank = blankFields(request);
    if (blank.length) {
      error = `Fill in every setting: ${blank.join(', ')} is empty.`;
      fromSubmit = true;
      return;
    }
    busy = true;
    try {
      const created = await api.createJob(request);
      // A games or pairs request may have made many jobs, and every one is
      // inactive at 0%: the allocation page is where they start, all of them
      // in view. Any other job's own page is where to go next.
      if (roundRobin) {
        goto(`/admin/allocation?new=${created.jobs.map((job) => job.id).join(',')}`);
      } else {
        goto(`/admin/jobs/${created.jobs[0].id}`);
      }
    } catch (e) {
      error = errorText(e);
      fromSubmit = true;
    } finally {
      busy = false;
    }
  }
</script>

<h1 class="mb-2 text-2xl font-semibold">Create a job</h1>
<p class="mb-6 text-sm text-muted-foreground">
  Jobs are created inactive at 0%. You give them an allocation on the Allocation page, which
  activates them, so you can review the whole active set first. A games or game-pairs job with
  several players ticked is a round robin: one job per pairing.
</p>

<!-- Any edit clears the last server error: a submit the browser blocks never
     reaches submit(), which is where it was cleared, so it lingered. -->
<form class="card max-w-2xl space-y-4" on:submit|preventDefault={submit} on:input={() => { if (fromSubmit) { error = ''; fromSubmit = false; } }}>
  <div>
    <label class="label" for="title">Job Title</label>
    <input
      id="title"
      class="input"
      bind:value={title}
      required
      maxlength="100"
      placeholder="e.g. Does inference pay at 4 plies?"
    />
  </div>
  <div>
    <label class="label" for="type">Job Type</label>
    <select
      id="type"
      class="input"
      bind:value={jobType}
      on:change={() => {
        // A games batch is even (see the field below).
        if (jobType === 'games' && batchSize % 2 !== 0) batchSize += 1;
      }}
    >
      {#each types as type}<option value={type}>{jobTypeLabel(type)}</option>{/each}
    </select>
  </div>

  <div class="grid grid-cols-2 gap-3">
    <div>
      <label class="label" for="magpie">Oldest MAGPIE</label>
      <input id="magpie" class="input" bind:value={minMagpieVersion} placeholder="1.4.0" />
      <p class="mt-1 text-xs text-muted-foreground">
        Server-wide floor: {serverFloor || '—'}. Workers below this are never offered the job;
        raise it per job when the work needs a newer MAGPIE.
        {#if needed}This job plays {needed.reason}, which needs {needed.version} or later.{/if}
      </p>
      {#if neededProblem}<p class="field-error">{neededProblem}</p>{/if}
    </div>
    <div>
      <label class="label" for="max-task-seconds">Task Time Limit (Seconds)</label>
      <input
        id="max-task-seconds"
        type="number"
        min={MIN_TASK_SECONDS}
        max={MAX_TASK_SECONDS}
        step="1"
        required
        class="input"
        bind:value={maxTaskSeconds}
      />
      <p class="mt-1 text-xs text-muted-foreground">
        {#if taskLimitValid}
          {computeTime(maxTaskSeconds)}.
        {:else}
          <span class="field-error"
            >A whole number of seconds from {MIN_TASK_SECONDS} to {MAX_TASK_SECONDS.toLocaleString()} (ten
            minutes to a day).</span
          >
        {/if}
        A worker stops a task that runs this long and hands it back, and a claim that runs a minute
        past it is taken back whether or not its worker still answers. Three tasks in a row that hit
        it with none completed between set the job aside, since its batch is too big for the limit.
        Ten minutes at the least: a worker's first task of a job may spend a few of them building
        data it cannot stop part-way. It can be changed on the job's page later.
      </p>
    </div>
  </div>

  <div class="grid grid-cols-3 gap-3">
    <div>
      <label class="label" for="variant">Variant</label>
      <select id="variant" class="input" bind:value={variant}>
        <option value="classic">classic</option>
        <option value="wordsmog">wordsmog</option>
      </select>
    </div>
    <div>
      <label class="label" for="ld">Letter Distribution</label>
      <select id="ld" class="input" bind:value={letterdistId} required>
        <option value="" disabled selected>Choose…</option>
        {#each letterdists as file}<option value={file.id}>{label(file)}</option>{/each}
      </select>
    </div>
    <div>
      <label class="label" for="layout">Board</label>
      <select id="layout" class="input" bind:value={layoutId} required>
        <option value="" disabled selected>Choose…</option>
        {#each layouts as file}<option value={file.id}>{label(file)}</option>{/each}
      </select>
    </div>
  </div>
  <p class="text-xs text-muted-foreground">
    One distribution and one board per job: MAGPIE takes a single bag and board for the whole game.
    Each player brings its own lexicon and leaves.
  </p>

  <div class="grid grid-cols-2 gap-3">
    <div>
      <label class="label" for="bingo">Bingo Bonus (-bb)</label>
      <input id="bingo" type="number" min="0" max="500" step="1" required class="input" bind:value={bingoBonus} />
    </div>
    {#if jobType !== 'leave_generation'}
      <div>
        <label class="label" for="cutoff">Sim Cutoff (-cutoff)</label>
        <input id="cutoff" type="number" min="0" max="100" step="any" required class="input" bind:value={simCutoff} />
        <p class="mt-1 text-xs text-muted-foreground">
          How close to 0% or 100% two plays' win percentages must be for a simulation to treat
          them as equal and rank them by equity instead.{#if chooser}{' '}PlayChooser players don't use
            this.{/if}
        </p>
      </div>
    {/if}
  </div>

  {#if jobType === 'opening_rack' || jobType === 'leave_generation'}
    <!-- One player, in both cases: an opening-rack job's analyses every rack,
         a leave job's plays both seats of every game. -->
    <div>
      <label class="label" for="pc">Player</label>
      <select id="pc" class="input" bind:value={playerConfigId} required>
        {#each configs as config}
          <option value={config.id}>
            {#if jobType === 'opening_rack'}
              {config.name} — recorder {config.recorder_type}, {config.num_plays_recorded} play{config.num_plays_recorded === 1
                ? ''
                : 's'} recorded
            {:else}
              {config.name} — {playerKind(config)}, by
              {config.sort_strategy}{config.use_wordmap ? ', wordmap' : ''}
            {/if}
          </option>
        {/each}
      </select>
      {#if gamesOnly}<p class="field-error">{gamesOnly}</p>{/if}
    </div>
  {/if}

  {#if jobType === 'opening_rack'}
    {#if openingRackConflict}
      <p class="field-error">
        {openingRackConflict} Pick a static player whose recorder is <strong>all</strong>
        and that generates at least as many plays as it records, a simulating one that
        does, or one that records a single play.
      </p>
    {/if}
    <div>
      <label class="label" for="rpb">Racks Per Task</label>
      <input id="rpb" type="number" min="1" max="10000" required class="input" bind:value={racksPerBatch} />
      <p class="mt-1 text-xs text-muted-foreground">
        How many racks a contributor analyses before it reports back. Fewer make each task
        shorter; more cost less overhead per rack.
      </p>
    </div>
    <fieldset class="space-y-2" data-testid="consensus">
      <legend class="label">Analyses Per Rack</legend>
      {#if selectedStatic}
        <p class="text-xs text-muted-foreground">
          One: {selectedConfig?.name} is static, so every analysis of a rack ranks it the same
          way and there is no consensus to seek. Pick a simulating player to analyse each rack
          until its analyses agree.
        </p>
      {:else}
        <div class="grid grid-cols-1 gap-3 sm:grid-cols-3">
          <div>
            <label class="label" for="maxres">Max Passes Per Rack</label>
            <input id="maxres" type="number" min="1" max="100" class="input" bind:value={maxResults} />
          </div>
          <div>
            <label class="label" for="winmargin">Win By</label>
            <input
              id="winmargin"
              type="number"
              min="1"
              max="100"
              class="input"
              bind:value={winMargin}
              disabled={maxResults <= 1}
            />
          </div>
          <div>
            <label class="label" for="topmoves">Reanalyse Top Moves</label>
            <input
              id="topmoves"
              type="number"
              min="2"
              max="100"
              class="input"
              bind:value={topMoves}
              disabled={maxResults <= 1}
            />
          </div>
        </div>
        {#if consensusProblem}<p class="field-error">{consensusProblem}</p>{/if}
        <p class="text-xs text-muted-foreground">
          {#if maxResults <= 1}
            One analysis per rack. Raise <strong>Max Passes Per Rack</strong> to analyse a rack again
            until one move wins.
          {:else}
            Each rack is analysed once over every play, then again — by other workers where there are
            any — over only the first analysis's top {topMoves} moves, until one move has been ranked
            first {winMargin} more time{winMargin === 1 ? '' : 's'} than any other (the first analysis
            counts, so no rack settles before its {settleAt}),
            or until it has been analysed {maxResults} times, when it is settled without a consensus.
            Later analyses need MAGPIE {CANDIDATES_MIN_MAGPIE} or later. The job is done once every rack
            is settled. Its player should record at least the top {topMoves} moves: a rack's later
            analyses can rank only the moves its first stored.
          {/if}
        </p>
      {/if}
    </fieldset>
    <p class="text-xs text-muted-foreground">
      The recorder is shown because it decides whether a static player can rank anything at
      all: <strong>best</strong> keeps only the top move, so every rack would come back with one
      analysis however many plays it is set to record. A simulating player ranks every
      play up to its number of plays, whatever its recorder. Tasks address <em>ranges</em> of the
      rack space and are generated as workers claim them, so creating the job writes no rows
      however large the space is.
    </p>
  {:else if jobType === 'games' || jobType === 'game_pairs'}
    <fieldset class="space-y-2" data-testid="players">
      <legend class="label">Players</legend>
      <p class="text-xs text-muted-foreground">
        Tick one player for a self-play job, or several for a round robin: a job for every
        pairing, player 1 the one ticked first.
      </p>
      <ul class="grid gap-1 sm:grid-cols-2">
        {#each configs as config (config.id)}
          <li class="flex min-w-0 items-baseline gap-2">
            <label class="flex min-w-0 items-center gap-2">
              <input
                type="checkbox"
                checked={ticked.includes(config.id)}
                on:change={(e) => tick(config.id, e.currentTarget.checked)}
              />
              <span class="truncate" title={config.name}>{config.name}</span>
            </label>
            <span class="shrink-0 text-xs text-muted-foreground">
              {playerKind(config)}
            </span>
          </li>
        {/each}
      </ul>
      <div data-testid="matchups" aria-live="polite">
        <p class="text-sm font-medium" class:field-error={!matchupsAllowed(players.length)}>
          {matchupSummary(players.length)}
        </p>
        {#if matchupsAllowed(players.length)}
          <ul class="mt-1 list-disc pl-5 text-sm text-muted-foreground">
            {#each matchups as matchup}<li>{matchup.name || `${matchup.player1.name} (self-play)`}</li>{/each}
          </ul>
        {/if}
      </div>
    </fieldset>
    <div class="grid {testEnabled ? 'grid-cols-3' : 'grid-cols-2'} gap-3">
      <div>
        <label class="label" for="batch">
          {units} Per Task
        </label>
        <input
          id="batch"
          type="number"
          min={jobType === 'games' ? 2 : 1}
          max={(jobType === 'games' ? 10000 : 5000) / (capturePositions ? 10 : 1)}
          step={jobType === 'games' ? 2 : 1}
          class="input"
          bind:value={batchSize}
        />
        {#if jobType === 'games'}
          <p class="mt-1 text-xs text-muted-foreground">
            Even: MAGPIE gives player 1 the first move in a task's first game and alternates, so
            an odd batch hands player 1 the first move more often.
          </p>
        {/if}
      </div>
      {#if testEnabled}
        <div>
          <label class="label" for="min">Minimum {units}</label>
          <input id="min" type="number" min="1" max={maxUnits} class="input" bind:value={minUnits} />
        </div>
      {/if}
      <div>
        <label class="label" for="max">
          {testEnabled ? `Maximum ${units}` : `${units} To Play`}
        </label>
        <input id="max" type="number" min="1" class="input" bind:value={maxUnits} />
      </div>
    </div>
    <div>
      <label class="flex items-center gap-2">
        <input type="checkbox" bind:checked={testEnabled} />
        <span class="label mb-0">Significance Test</span>
      </label>
      <p class="mt-1 text-xs text-muted-foreground">
        {#if testEnabled}
          The job stops as soon as one player is shown to be better at the confidence below (once
          the minimum is played), or at its maximum if neither is. The test keeps an interval
          around player 1's score that stays valid however often it is checked.
        {:else}
          Without a test the job plays every {jobType === 'games' ? 'game' : 'pair'} it is set
          to, and its result is the match score.
        {/if}
      </p>
    </div>
    {#if testEnabled}
      <div class="grid grid-cols-2 gap-3">
        <!-- No `min` or `max`: the server takes anything strictly between 50 and 100, which
             no inclusive bound can say (`min="50.1"` blocked 50.05); `confidenceProblem` says
             what it must be. -->
        <div>
          <label class="label" for="confidence">Confidence %</label>
          <input
            id="confidence"
            type="number"
            step="any"
            class="input"
            bind:value={confidencePct}
          />
          {#if confidenceProblem}<p class="field-error">{confidenceProblem}</p>{/if}
          <p class="mt-1 text-xs text-muted-foreground">
            The chance of naming a winner between two equal players is at most about
            {Math.round((100 - confidencePct) * 100) / 100}%. Higher takes more {units.toLowerCase()}
            to decide.
          </p>
        </div>
      </div>
    {/if}
    <div>
      <label class="flex items-center gap-2">
        <input type="checkbox" bind:checked={capturePositions} />
        <span class="label mb-0">Position Recorder</span>
      </label>
      <p class="mt-1 text-xs text-muted-foreground">
        Keeps the position analysed on every turn of every game, with its ranked moves, for
        anyone to search on the job's page. It roughly doubles the rows a job produces,
        and a batch is at most {jobType === 'games' ? '1,000 games' : '500 pairs'} while saving.
        A static player ranks its plays on every turn, up to the number it records, which slows
        its games; a simming or PlayChooser player's ranking costs nothing extra.
      </p>
      {#if jobType === 'game_pairs' && capturePositions}
        <label class="mt-2 flex items-center gap-2">
          <input type="checkbox" bind:checked={captureFirstDivergence} />
          <span class="label mb-0">Only Where Each Pair First Diverges</span>
        </label>
        <p class="mt-1 text-xs text-muted-foreground">
          A pair's two games are one game with the seats swapped until the players choose
          different moves. Keeps just that turn: the position, once from each game, with each
          player's ranking. A pair played identically keeps nothing.
        </p>
      {/if}
    </div>
    <div>
      <label class="label" for="threading">Threading</label>
      <select id="threading" class="input" bind:value={threadingMode}>
        <option value="igp">Intra-game parallelism (all threads on one game)</option>
        <option value="pgp">Per-game parallelism (one game per thread)</option>
      </select>
      <p class="mt-1 text-xs text-muted-foreground">
        Intra-game parallelism gives all of a task's threads to one game's simulation, which makes a
        simulation bounded by iterations reproducible; per-game parallelism plays games in parallel,
        a thread each. It only matters when a player simulates. A PlayChooser player needs
        intra-game parallelism.
      </p>
      {#if threadingProblem}<p class="field-error">{threadingProblem}</p>{/if}
    </div>
    <div>
      <label class="label" for="staticbag">Static Opening Until Bag (-apstaticbag)</label>
      <input
        id="staticbag"
        type="number"
        min="0"
        max={MAX_AUTOPLAY_STATIC_BAG}
        step="1"
        required
        class="input"
        bind:value={autoplayStaticBag}
      />
      <p class="mt-1 text-xs text-muted-foreground">
        Until the bag holds this many tiles or fewer, both players play the top play by static
        equity, so {jobType === 'game_pairs' ? "a pair's two games reach" : 'every game reaches'} a
        late position before the players' own choices matter. 0 is never. Above 0 the job needs
        MAGPIE {ROLLOUT_MIN_MAGPIE} or later.
      </p>
      {#if staticOpeningProblem}<p class="field-error">{staticOpeningProblem}</p>{/if}
    </div>
  {:else}
    {#if leaveConflict}
      <p class="field-error">{leaveConflict} Pick a static player that sorts on equity.</p>
    {/if}
    <p class="text-xs text-muted-foreground">
      The bot plays both seats as this player, with its lexicon and its wordmap setting. Its
      leaves are not used: generation 1 plays with a zeroed KLV the server builds, and every later
      generation plays with the KLV built from the one before.
    </p>
    <div class="grid grid-cols-2 gap-3">
      <div>
        <label class="label" for="iters">Games Per Task</label>
        <input id="iters" type="number" min="1" class="input" bind:value={numIterations} />
      </div>
      <div>
        <label class="label" for="rpt">Racks Per Task</label>
        <input id="rpt" type="number" min="1" max="10000" class="input" bind:value={racksPerTask} />
      </div>
    </div>
    <div>
      <label class="label" for="targets">Target Per Rack, Per Generation</label>
      <input
        id="targets"
        class="input"
        inputmode="numeric"
        placeholder="100, 200, 500, 1000"
        bind:value={targetRackCounts}
      />
      <p class="mt-1 text-xs text-muted-foreground">
        {#if 'error' in targets}
          <span class="field-error">{targets.error}</span>
        {:else}
          {targets.targets.length}
          {targets.targets.length === 1 ? 'generation' : 'generations'}:
          <span class="tabular-nums text-foreground">{targetsText(targets.targets)}</span>. Each
          closes once every rack has occurred its own target number of times, as in MAGPIE's
          <code>leavegen 100,200,500,…</code>. Separate targets with commas or spaces, and write
          no thousands separators.
        {/if}
      </p>
    </div>
  {/if}

  <!-- Announced: an error that appears after a submit is otherwise silent to a
       screen reader. -->
  {#if error}<p class="field-error" role="alert">{error}</p>{/if}
  <button class="btn-primary" disabled={busy}>
    {busy ? 'Creating…' : roundRobin && matchups.length > 1 ? `Create ${matchups.length} jobs` : 'Create job'}
  </button>
</form>
