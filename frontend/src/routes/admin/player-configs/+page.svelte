<script lang="ts">
  import { onMount } from 'svelte';
  import { api, type InputData, type PlayerConfig } from '$lib/api';
  import { rolloutSummary } from '$lib/rolloutSearch';
  import { playerKind } from '$lib/playChooser';

  let configs: PlayerConfig[] = [];
  let files: InputData[] = [];
  let error = '';

  // Configs pin rows; the table shows the names those rows carry.
  $: byId = new Map(files.map((f) => [f.id, f]));
  $: byConfigId = new Map(configs.map((c) => [c.id, c]));

  function fileName(id: string | null): string {
    if (!id) return '—';
    const file = byId.get(id);
    return file ? `${file.name} (${file.tarball_date})` : '—';
  }

  async function load() {
    try {
      [configs, files] = await Promise.all([api.playerConfigs(), api.inputData()]);
    } catch (e) {
      error = `Could not load the players and input data: ${e instanceof Error ? e.message : String(e)}`;
    }
  }
  onMount(load);

  async function remove(config: PlayerConfig) {
    error = '';
    if (!confirm(`Delete "${config.name}"?`)) return;
    try {
      await api.deletePlayerConfig(config.id);
      await load();
    } catch (e) {
      error = (e as Error).message;
    }
  }
</script>

<div class="mb-4 flex items-center justify-between">
  <h1 class="text-2xl font-semibold">Players</h1>
  <a href="/admin/player-configs/new" class="btn-primary no-underline hover:no-underline">New</a>
</div>
<p class="mb-4 text-sm text-muted-foreground">
  Players are immutable once created — there is no edit endpoint. Deletion is only allowed while no
  job references them. A player pins exact file contents, so updating data means cloning the player
  onto the new rows rather than editing this one.
</p>
{#if error}<p class="mb-4 text-destructive">{error}</p>{/if}

<div class="card overflow-x-auto p-0">
  <table class="table">
    <thead>
      <tr>
        <th>Name</th><th>Recorder</th><th>Sort</th><th>Lexicon</th><th>Leaves</th>
        <th>Win%</th><th class="text-right">Iterations</th><th>Plays By</th><th>Rollouts</th><th></th>
      </tr>
    </thead>
    <tbody>
      {#each configs as config}
        <tr>
          <td><a href="/player-configs/{config.id}">{config.name}</a></td>
          <td>{config.recorder_type}</td>
          <td>{config.sort_strategy ?? '—'}</td>
          <td>{fileName(config.kwg_id)}</td>
          <td>{fileName(config.klv_id)}</td>
          <td>{fileName(config.winpct_id)}</td>
          <td class="text-right tabular-nums">{config.max_iterations ?? '—'}</td>
          <td class="whitespace-nowrap">{playerKind(config)}</td>
          <!-- The rollout finish, LAMC and RLAMC: every setting is on the player's page. -->
          <td>{config.num_plies > 0 ? rolloutSummary(config) || 'plain' : '—'}</td>
          <td class="text-right">
            <button class="btn-destructive" on:click={() => remove(config)}>Delete</button>
          </td>
        </tr>
        {#if config.cloned_from_id}
          <tr>
            <td colspan="10" class="text-xs text-muted-foreground">
              Cloned from {byConfigId.get(config.cloned_from_id)?.name ?? 'a deleted player'} —
              ratings restart on new data, because they are only comparable
              between players that ran on identical files.
            </td>
          </tr>
        {/if}
      {:else}
        <tr><td colspan="10" class="text-muted-foreground">No players yet.</td></tr>
      {/each}
    </tbody>
  </table>
</div>
