<script lang="ts">
  /**
   * The positions a games or pairs job captured (`capture_positions`), one at
   * a time on the job's board: a random one, or those where the player to
   * move held one rack, newest first. Anyone may search them, signed in or
   * not. Before the job has saved any, it asks again as the job's progress
   * moves, so the first one appears without a reload.
   *
   * A pairs job's position comes with its partner, the same turn of the
   * pair's other game: up to the turn a pair's games diverge they are one game
   * with the seats swapped, so the two are each player's answer to one
   * position. A job keeping only first divergences keeps exactly those. One
   * player's answer is shown at a time -- the board with that player's move
   * drawn on it, and that player's ranked moves -- and a toggle switches to
   * the other's.
   *
   * From any of them, four buttons step through its game, and Random game
   * opens one at its first saved turn. The first step fetches the whole game
   * -- both games of a pair -- and the rest need no request. A pair keeps
   * showing the game being stepped through, which may be the longer of the
   * two. A job keeping only first divergences has one turn a pair, so nothing
   * to step through.
   */
  import { onMount } from 'svelte';
  import { api, errorText, type BoardData, type SavedGames, type SavedPosition } from '$lib/api';
  import { parseCgp, seatToMove } from '$lib/cgp';
  import { holds, placeIn, stepForKey, stepFrom, turnAt, type Step } from '$lib/savedGame';
  import { PLAYED_COLORS } from './Board.svelte';
  import PositionPane from './PositionPane.svelte';

  export let jobId: string;
  /** The players' config names, player 1 first, when the page has them. */
  export let players: string[] = [];
  /** A game-pairs job's: each position is shown beside its partner. */
  export let paired = false;
  /** A pairs job that keeps only each pair's first divergence. */
  export let firstDivergence = false;
  /**
   * How many games or pairs the job has completed, from the page's live
   * stats. While nothing is shown, each rise is a chance that a position has
   * been saved since, so a random one is asked for again.
   */
  export let progress = 0;

  let board: BoardData | null = null;
  let position: SavedPosition | null = null;
  let loaded = false;
  let busy = false;
  let error = '';

  let rackQuery = '';
  // The rack search on screen, if any: the rack as typed, and as the server
  // spells it (the job's letter order, the blank last) when it found any; the
  // cursor of each position shown so far (the first is none), where in them
  // it is, and the cursor of the next one if there is one. Stepping through
  // the game found keeps it, so the next match is still one click away.
  let search: {
    rack: string;
    spelled: string | null;
    cursors: (string | undefined)[];
    at: number;
    next?: string;
  } | null = null;

  // The game last fetched whole, or a pair's two: what the steps move in.
  let game: SavedGames | null = null;

  // Counts the requests made: only the newest one's answer is shown. Enter in
  // the rack box asks while another request is still out.
  let asked = 0;

  /** Runs a request; `load` returns what to do with its answer if none was made since. */
  async function run(load: () => Promise<() => void>) {
    const mine = ++asked;
    busy = true;
    error = '';
    try {
      const show = await load();
      if (mine !== asked) return;
      show();
      loaded = true;
    } catch (e) {
      if (mine === asked) error = errorText(e);
    } finally {
      if (mine === asked) busy = false;
    }
  }

  /** Shows a position found anew: of a pair, its first game's side, or game `side`'s. */
  function showFound(found: SavedPosition | null, side: number | null = null) {
    position = found;
    shownGame = side;
  }

  const random = () =>
    run(async () => {
      const found = await api.randomPosition(jobId);
      return () => {
        showFound(found);
        search = null;
      };
    });

  /** The `at`th position of `rack`'s search, reached through `cursors`. */
  const searchAt = (rack: string, cursors: (string | undefined)[], at: number) =>
    run(async () => {
      const page = await api.jobPositions(jobId, rack, { per_page: 1, cursor: cursors[at] });
      return () => {
        const found = page.items[0] ?? null;
        // Of a pair, the side whose mover held the rack.
        showFound(found, found?.game_index ?? null);
        search = { rack, spelled: found?.rack ?? null, cursors, at, next: page.next_cursor };
      };
    });

  const randomGame = () =>
    run(async () => {
      const found = await api.randomGame(jobId);
      return () => {
        game = found;
        showFound(found && turnAt(found, found.games[0].game_index, 0, paired));
        search = null;
      };
    });

  /** Shows another turn of the game on screen, fetching the game the first time. */
  function step(to: Step) {
    const from = current;
    if (!from || !place || busy) return;
    if (to === 'start' || to === 'previous' ? place.atStart : place.atEnd) return;
    const go = (loadedGame: SavedGames) => {
      // The game on screen when the answer comes: a pair's toggle works meanwhile.
      const next = current && stepFrom(loadedGame, current, to, paired);
      if (!next) return;
      position = next;
      shownGame = next.game_index;
    };
    if (game && holds(game, from)) return go(game);
    run(async () => {
      const found = await api.savedGame(jobId, from.task_id, from.game_index);
      return () => {
        game = found;
        go(found);
      };
    });
  }

  function onKey(e: KeyboardEvent) {
    const to = steps && !busy ? stepForKey(e) : null;
    if (!to || !current) return;
    e.preventDefault();
    step(to);
  }

  function find() {
    const rack = rackQuery.trim();
    if (rack) searchAt(rack, [undefined], 0);
  }

  // The progress a random position was last asked for at. Nothing is asked
  // while a search is on screen: an empty search result is an answer, not a
  // wait.
  let askedAt = progress;
  $: if (loaded && !position && !search && !busy && progress > askedAt) {
    askedAt = progress;
    random();
  }

  onMount(() => {
    // The board is only drawn with its data; a position without it still
    // shows as text.
    api.jobBoard(jobId).then(
      (b) => (board = b),
      () => (board = null)
    );
    random();
  });

  // A pair's positions, its first game's first: the one found and its
  // partner, or the one alone when the other game has none at that turn.
  $: pair =
    paired && position
      ? [position, position.partner ?? null]
          .filter((p): p is SavedPosition => p !== null)
          .sort((a, b) => a.game_index - b.game_index)
      : [];

  // Each game's mover: the seat holding its rack, in player order (MAGPIE
  // writes a CGP's racks player 1's first, whoever started the game).
  $: movers = pair.map((p) => {
    const parsed = p.position ? parseCgp(p.position) : null;
    return parsed ? seatToMove(parsed, p.rack) : null;
  });
  const nameOf = (seat: 0 | 1 | null) => (seat === null ? '' : (players[seat] ?? `Player ${seat + 1}`));
  const colorOf = (seat: 0 | 1 | null) => PLAYED_COLORS[seat ?? 0];
  // Which of the pair's games is shown, by index: its first (null) for a
  // random position, the one holding the rack for a search, and the one being
  // stepped through after that.
  let shownGame: number | null = null;
  $: selected = Math.max(
    0,
    pair.findIndex((p) => p.game_index === shownGame)
  );
  $: shown = pair[selected];
  // The position on the board, and where in its game it is.
  $: current = paired ? (shown ?? null) : position;
  $: steps = !firstDivergence;
  $: place = current ? placeIn(game, current) : null;
</script>

<svelte:window on:keydown={onKey} />

<!-- Less padding on a phone, where every pixel of it is taken from the board. -->
<div class="card space-y-4 p-3 sm:p-5">
  <div class="space-y-1">
    <h2 class="text-lg font-medium">Saved positions</h2>
    <p class="text-sm text-muted-foreground">
      {#if paired && firstDivergence}
        This job records, from each game pair, the turn where its two games first diverged. Game
        pairs that were played identically are not recorded.
      {:else if paired}
        This job keeps the position analysed on every turn of every game: the board, both racks, and
        the moves the player to move ranked. A pair's two games are shown at one turn, one player's
        move at a time.
      {:else}
        This job keeps the position analysed on every turn of every game: the board, both racks, and
        the moves the player to move ranked.
      {/if}
    </p>
  </div>

  <!-- One line where it fits; on a phone the search drops to a line of its
       own, its box taking what Search leaves. -->
  <div class="flex flex-wrap gap-2">
    <button class="btn-primary" disabled={busy} on:click={random}>Random position</button>
    {#if steps}
      <button class="btn-secondary" disabled={busy} on:click={randomGame}>Random game</button>
    {/if}
    <div class="flex min-w-[14rem] flex-1 gap-2 sm:max-w-sm">
      <label class="sr-only" for="position-rack">Rack</label>
      <input
        id="position-rack"
        class="input min-w-0 flex-1"
        bind:value={rackQuery}
        placeholder="Rack, e.g. AEINRS?"
        on:keydown={(e) => e.key === 'Enter' && find()}
      />
      <button class="btn-secondary" disabled={busy} on:click={find}>Search</button>
    </div>
  </div>

  {#if error}<p class="field-error" role="alert">{error}</p>{/if}

  {#if loaded && !position}
    <p class="text-sm text-muted-foreground">
      {search ? `No saved position has the rack ${search.rack.toUpperCase()}.` : 'No positions saved yet: one appears here as soon as the job has saved one.'}
    </p>
  {/if}

  {#if search && position}
    <div class="flex flex-wrap items-center gap-2 text-sm" data-testid="rack-search">
      <span class="text-muted-foreground">
        <!-- The rack searched for, not the one on screen: the game found may
             have been stepped through since. -->
        Position {search.at + 1} with the rack <span class="font-mono">{search.spelled}</span>, newest first
      </span>
      {#if search.at > 0}
        <button
          class="btn-secondary"
          disabled={busy}
          on:click={() => search && searchAt(search.rack, search.cursors, search.at - 1)}>Previous match</button
        >
      {/if}
      {#if search.next}
        <button
          class="btn-secondary"
          disabled={busy}
          on:click={() =>
            search &&
            searchAt(search.rack, [...search.cursors.slice(0, search.at + 1), search.next], search.at + 1)}
          >Next match</button
        >
      {/if}
    </div>
  {/if}

  {#if steps && current && place}
    <!-- Not `disabled`, which takes the keyboard's focus off a button: one that
         goes to the end, or waits for the game, would lose the reader's place.
         `step` does nothing while busy or past either end. -->
    <div class="flex items-center gap-2" role="group" aria-label="Step through the game" data-testid="game-steps">
      <button
        class="btn-secondary px-3"
        aria-label="Go to start"
        title="Go to start"
        aria-disabled={busy || place.atStart}
        on:click={() => step('start')}>⏮︎</button
      >
      <button
        class="btn-secondary px-3"
        aria-label="Previous turn"
        title="Previous turn (left arrow)"
        aria-disabled={busy || place.atStart}
        on:click={() => step('previous')}>◀︎</button
      >
      <!-- Wide enough for "Turn 24 of 26", so the buttons stay put as it changes. -->
      <span class="min-w-[7rem] text-center text-sm tabular-nums" aria-live="polite" data-testid="game-turn"
        >Turn {current.turn_number + 1}{#if place.lastTurn}{` of ${place.lastTurn}`}{/if}</span
      >
      <button
        class="btn-secondary px-3"
        aria-label="Next turn"
        title="Next turn (right arrow)"
        aria-disabled={busy || place.atEnd}
        on:click={() => step('next')}>▶︎</button
      >
      <button
        class="btn-secondary px-3"
        aria-label="Go to end"
        title="Go to end"
        aria-disabled={busy || place.atEnd}
        on:click={() => step('end')}>⏭︎</button
      >
    </div>
  {/if}

  {#if position && paired && shown}
    <div class="space-y-3" data-testid="saved-pair">
      <p class="text-sm">
        Turn {position.turn_number + 1} of a game pair{#if firstDivergence}, where the players first
          chose differently{/if}
      </p>
      {#if pair.length > 1}
        <!-- Two segments of one control, each a player's name and colour: as
             two buttons, each long name took a line of its own on a phone.
             There the segments are equal halves of the width, a name wrapping
             inside its own; wider, each is as wide as its name. -->
        <div class="flex items-center gap-2 text-sm">
          <span class="hidden text-muted-foreground sm:inline">Showing:</span>
          <div
            class="grid min-w-0 flex-1 grid-cols-2 gap-1 rounded-md border border-border p-1 sm:flex sm:flex-none"
            role="group"
            aria-label="Whose move is shown"
          >
            {#each pair as game, i (game.game_index)}
              <button
                type="button"
                class="flex min-w-0 items-center justify-center gap-1.5 rounded px-2 py-1.5 font-medium leading-tight transition-colors {selected ===
                i
                  ? 'bg-primary text-primary-foreground'
                  : 'text-muted-foreground hover:bg-muted hover:text-foreground'}"
                aria-pressed={selected === i}
                data-testid="pair-toggle"
                on:click={() => (shownGame = game.game_index)}
              >
                <span class="inline-block h-2.5 w-2.5 shrink-0 rounded-full" style="background: {colorOf(movers[i])}"
                ></span><span class="min-w-0 [overflow-wrap:anywhere]"
                  >{nameOf(movers[i]) || `Game ${(game.game_index % 2) + 1}`}<span class="hidden sm:inline"
                    >'s move</span
                  ></span
                >
              </button>
            {/each}
          </div>
        </div>
      {:else}
        <p class="text-sm text-muted-foreground">
          The pair's other game has no position at this turn: it had ended, its move came
          from an opening book, or its result is not in.
        </p>
      {/if}
      {#key shown.game_index}
        <PositionPane
          position={shown}
          {board}
          {players}
          heading={`Game ${(shown.game_index % 2) + 1} of the pair`}
        />
      {/key}
    </div>
  {:else if position}
    <PositionPane
      {position}
      {board}
      {players}
      place={`Game ${position.game_index + 1}, turn ${position.turn_number + 1}`}
    />
  {/if}
</div>
