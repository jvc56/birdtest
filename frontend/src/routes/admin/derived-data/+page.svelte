<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { api, type DerivedData } from '$lib/api';
  import { datetime, derivedKind as kind } from '$lib/format';
  import { fileStatus } from '$lib/status';
  import StatusPill from '$lib/components/StatusPill.svelte';
  import { BUSY_POLL_MS, IDLE_POLL_MS, createPoller } from '$lib/poller';

  let rows: DerivedData[] = [];
  let error = '';
  let busy = '';

  const inProgress = (rows: DerivedData[]) =>
    rows.some((r) => r.buildable && (r.state === 'pending' || r.state === 'building'));

  // Nothing pushes these rows, so the page reads them again for as long as it
  // is open: every few seconds while anything is queued or building, so a
  // build is seen to finish, and less often while idle, so a build queued
  // later shows up (it once stopped at idle, and never saw one).
  const poller = createPoller(
    {
      read: () => api.derivedData(),
      onValue: (read) => {
        rows = read;
        error = '';
      },
      onError: (e) => (error = e instanceof Error ? e.message : 'could not load derived data'),
      delay: (read, failure) => (failure || inProgress(read ?? []) ? BUSY_POLL_MS : IDLE_POLL_MS)
    },
    document
  );
  const load = () => poller.refresh();

  onMount(() => poller.start());
  onDestroy(() => poller.stop());

  // Two rows can share a role, a name and a builder (a lexicon re-released
  // under its name), so a row is keyed by the files it is built from too.
  const key = (row: DerivedData) =>
    [row.role, row.name, row.builder, row.kwg_id, row.klv_id ?? '', row.letterdist_id].join(' ');

  async function retry(row: DerivedData) {
    busy = key(row);
    try {
      await api.retryDerivedData(row);
      await load();
    } catch (e) {
      // Reloaded, since the refusal is most often a row someone else already
      // retried, and the page still showed it failed; the error kept after.
      const message = e instanceof Error ? e.message : 'could not retry that build';
      await load();
      error = message;
    } finally {
      busy = '';
    }
  }

  const mib = (bytes: number | null) =>
    bytes === null ? '—' : `${(bytes / 1024 / 1024).toFixed(0)} MiB`;

  // Rows a builder of this version takes: one queued for another is never
  // built here, so it neither waits nor can be retried, and counted in these
  // it held the banners up for good.
  $: waiting = rows.filter((r) => r.buildable && (r.state === 'pending' || r.state === 'building'));
  $: failed = rows.filter((r) => r.buildable && r.state === 'failed');
</script>

<h1 class="mb-2 text-2xl font-semibold">Derived data</h1>
<p class="mb-6 text-sm text-muted-foreground">
  Wordmaps and rack info tables are built on each contributor’s own machine
  and are far too large to ship — 179&nbsp;MB and 1.9&nbsp;GB for CSW24 — so the
  server builds a reference copy
  with its pinned MAGPIE and publishes the SHA-256 for workers to reproduce. A worker whose
  own build has different bytes declines the task with <code>derived_mismatch</code> rather
  than playing with a file nobody checked.
</p>
<p class="mb-6 text-sm text-muted-foreground">
  <strong>A job that needs one of these is not dispatched until it says “built”.</strong>
  That is the usual reason an active job is handing out no work. Builds run in a scheduled
  task (<code>birdtest-derived-builder</code>); a wordmap takes a couple of
  seconds and a rack info table one to three minutes. Once the job is handed out, each
  contributor builds its own copy the first time it gets a task that needs one, which costs it
  the same time, and for a rack info table about 2.4&nbsp;GB of memory while it builds.
  A “Word info table” row is from before MAGPIE retired that table: it is never built or
  retried, and no job waits for it.
</p>

{#if error}
  <p class="mb-4 text-destructive">{error}</p>
{/if}

{#if failed.length > 0}
  <div class="card mb-6 border-destructive p-4">
    <p class="font-medium text-destructive">
      {failed.length}
      {failed.length === 1 ? 'build has' : 'builds have'} given up.
    </p>
    <p class="mt-1 text-sm text-muted-foreground">
      A build is tried three times, 5 and 15 minutes apart, so a passing outage heals by
      itself; one that has given up failed for a reason that will not pass — a missing input
      or a broken binary. The commonest is a lexicon whose bytes are missing from the object
      store: re-import that tarball, which uploads them again, then retry.
    </p>
  </div>
{:else if waiting.length > 0}
  <p class="mb-6 text-sm">
    {waiting.length}
    {waiting.length === 1 ? 'file is' : 'files are'} still being built. Jobs that need them are
    waiting.
  </p>
{/if}

{#if rows.length === 0 && !error}
  <p class="text-muted-foreground">
    Nothing has been asked for yet. A build is queued when a job is created or activated whose
    players ask for a wordmap or a rack info table.
  </p>
{:else}
  <div class="card overflow-x-auto p-0">
    <table class="table">
      <thead>
        <tr>
          <th>File</th>
          <th>Name</th>
          <th>Builder</th>
          <th>State</th>
          <th class="text-right">Size</th>
          <th>SHA-256</th>
          <th>Requested</th>
          <th></th>
        </tr>
      </thead>
      <tbody>
        {#each rows as row (key(row))}
          {@const status = fileStatus(row.state)}
          <tr class:text-destructive={row.state === 'failed'}>
            <td>{kind(row.role)}</td>
            <td>
              <code>{row.name}</code>
              <p class="text-xs text-muted-foreground">{row.made_from}</p>
            </td>
            <td>
              <code>{row.builder}</code>
              {#if row.build_target}
                <span class="text-muted-foreground">/ {row.build_target}</span>
              {/if}
            </td>
            <td>
              <StatusPill tone={status.tone} icon={status.icon}>{status.word}</StatusPill>
              {#if row.attempts > 1}
                <span class="text-muted-foreground">({row.attempts} attempts)</span>
              {/if}
              {#if row.error}
                <p class="mt-1 text-xs text-muted-foreground">{row.error}</p>
              {/if}
            </td>
            <td class="text-right">{mib(row.bytes)}</td>
            <td><code class="text-xs">{row.sha256 ? row.sha256.slice(0, 12) : '—'}</code></td>
            <td>{datetime(row.requested_at)}</td>
            <td>
              {#if row.role === 'wit'}
                <span class="text-xs text-muted-foreground">retired</span>
              {:else if row.state === 'failed' && !row.buildable}
                <span class="text-xs text-muted-foreground">no builder of this version</span>
              {:else if row.state === 'failed'}
                <button
                  class="text-sm underline"
                  disabled={busy === key(row)}
                  on:click={() => retry(row)}
                >
                  Retry
                </button>
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}
