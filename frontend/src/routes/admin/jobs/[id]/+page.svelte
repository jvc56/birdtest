<script lang="ts">
  import { onMount } from 'svelte';
  import { page } from '$app/stores';
  import { goto } from '$app/navigation';
  import {
    api,
    ApiError,
    type ArchiveDetail,
    type ArtifactRebuild,
    type DataGap,
    type SkippedTable,
    type JobExport,
    type JobStats
  } from '$lib/api';
  import { subscribeToJob } from '$lib/sse';
  import { computeTime, exportSummary } from '$lib/format';
  import type { JobConfig } from '$lib/jobSettings';
  import JobHeader from '$lib/components/JobHeader.svelte';
  import JobStatusCard from '$lib/components/JobStatusCard.svelte';
  import JobProgressCard from '$lib/components/JobProgressCard.svelte';
  import DerivedDataStatus from '$lib/components/DerivedDataStatus.svelte';
  import JobSettings from '$lib/components/JobSettings.svelte';
  import ConsensusEditor from '$lib/components/ConsensusEditor.svelte';
  import MatchScore from '$lib/components/MatchScore.svelte';
  import MatchTestCard from '$lib/components/MatchTestCard.svelte';
  import WorkerTable from '$lib/components/WorkerTable.svelte';

  // The [id] route only matches when the param is present.
  const jobId = $page.params.id as string;

  // How this page's state is kept (redesigned in the audit's pass 17, after
  // three passes of patches to it):
  //
  // - `stats` comes from two sources, the REST read and the live stream,
  //   and neither carries an order. A REST read is applied only if it is the
  //   newest one started and no stream payload arrived while it was out: a
  //   read that landed late put back a status the stream had already moved
  //   past, and an inactive or completed job sends nothing to correct it.
  // - The job, its data gaps and its export are read apart, so a failure of
  //   one shows as that and not as an empty answer, and failed reads are
  //   tried again on the next live payload and every five seconds.
  let stats: JobStats | null = null;
  // Read until one read succeeds; the page shows without it, as the public
  // page does. Fixed once the job exists but for an opening-rack job's
  // consensus, which the Consensus card changes and then reads again.
  let config: JobConfig | null = null;
  // null until read: shown as "could not load", never as "none".
  let gaps: DataGap[] | null = null;
  let skipped: SkippedTable[] | null = null;
  const TABLE_NAMES: Record<SkippedTable['role'], string> = {
    wmp: 'Wordmap',
    wit: 'Word info table',
    rit: 'Rack info table'
  };
  let reloadGen = 0;
  let streamPayloads = 0;
  // Why the page's reads last failed, if they did; kept apart from `error`
  // (an action's) so a later successful read can clear it.
  let loadError = '';
  let exportError = '';
  // The job is gone (a 404): nothing to retry.
  let gone = false;
  let reloading = false;
  let retry: number | undefined;
  let busy = false;
  let error = '';
  let notice = '';
  // The job's task time limit as typed, following the job's own until it is
  // edited: a reload or a live payload with a new limit puts that in the box.
  let timeLimit = 3600;
  let timeLimitShown: number | null = null;
  $: if (stats && stats.job.max_task_seconds !== timeLimitShown) {
    timeLimitShown = stats.job.max_task_seconds;
    timeLimit = timeLimitShown;
  }
  $: timeLimitValid = Number.isInteger(timeLimit) && timeLimit >= 600 && timeLimit <= 86_400;

  function saveTimeLimit() {
    run(async () => {
      await api.updateTimeLimit(jobId, timeLimit);
      // The Job settings card shows it too.
      config = await api.jobConfig(jobId);
    }, 'Saved. Claims made from now on are given the new limit; those already made keep their deadlines.');
  }
  // The job's MAGPIE floor as typed, following the job's own until it is
  // edited, as the time limit does.
  let minMagpie = '';
  let minMagpieShown: string | null = null;
  $: if (stats && stats.job.min_magpie_version !== minMagpieShown) {
    minMagpieShown = stats.job.min_magpie_version;
    minMagpie = minMagpieShown;
  }
  // What the server reads strictly: `major.minor[.patch]`, digits only.
  $: minMagpieValid = /^\d+\.\d+(\.\d+)?$/.test(minMagpie.trim());

  function saveMinMagpie() {
    run(async () => {
      await api.updateMinMagpieVersion(jobId, minMagpie.trim());
      // The Job settings card shows it too.
      config = await api.jobConfig(jobId);
    }, 'Saved. Claims made from now on need this MAGPIE version or newer; those already made keep their tasks.');
  }
  let rebuild: ArtifactRebuild[] | null = null;
  let jobExport: JobExport | null = null;
  // An export started here that no read has shown yet: the button stays off
  // (its read failing left "Export results" up, and a second click a 409).
  let exportStarted = false;
  // Bumped by an export start: a reload's export read that began before it
  // is older than the start, and would put "Export results" back.
  let exportGen = 0;
  let exportPoll: number | undefined;
  // The job's archive and why it cannot be archived, if it cannot; null until
  // read. Polled while one is being built or freed.
  let archive: ArchiveDetail | null = null;
  let archiveError = '';
  let archivePoll: number | undefined;
  // Set when the page goes, so a request in flight then schedules nothing.
  let destroyed = false;

  // A 404 from anything -- a read, an action, the stream -- means the job was
  // deleted, here or elsewhere: say so, and offer nothing more. (Only a read
  // noticed before, so a job deleted by another admin kept every action.)
  function goneIf(e: unknown): boolean {
    if (e instanceof ApiError && e.status === 404) markGone();
    return gone;
  }

  // An action's 404 is asked about first: one could come from something the
  // action touched (an object the rebuild reads), not the job, and "gone"
  // disables every action until a reload.
  function goneIfConfirmed(e: unknown): boolean {
    if (!(e instanceof ApiError && e.status === 404)) return false;
    api.job(jobId).catch((read) => goneIf(read));
    return false;
  }

  function markGone() {
    gone = true;
    loadError = 'This job no longer exists.';
    notice = '';
    error = '';
    exportError = '';
    window.clearTimeout(retry);
    window.clearTimeout(exportPoll);
    window.clearTimeout(archivePoll);
  }

  async function reload() {
    const gen = ++reloadGen;
    const exportGenAtStart = exportGen;
    const payloadsAtStart = streamPayloads;
    reloading = true;
    window.clearTimeout(retry);
    if (config === null) {
      api
        .jobConfig(jobId)
        .then((value) => (config = value))
        .catch(() => {});
    }
    const [job, gapsRead, exportRead, skippedRead, archiveRead] = await Promise.allSettled([
      api.job(jobId),
      api.jobDataGaps(jobId),
      fetchExport(),
      api.jobSkippedTables(jobId),
      api.jobArchive(jobId)
    ]);
    if (gen !== reloadGen || destroyed) return;
    reloading = false;
    const failures: string[] = [];
    if (job.status === 'fulfilled') {
      if (streamPayloads === payloadsAtStart) stats = job.value;
    } else if (!goneIf(job.reason)) failures.push((job.reason as Error).message);
    if (gapsRead.status === 'fulfilled') gaps = gapsRead.value;
    else if (!gone) failures.push((gapsRead.reason as Error).message);
    if (skippedRead.status === 'fulfilled') skipped = skippedRead.value;
    else if (!gone) failures.push((skippedRead.reason as Error).message);
    if (exportRead.status === 'fulfilled') {
      if (exportGen === exportGenAtStart) applyExport(exportRead.value);
    } else if (!gone && exportGen === exportGenAtStart) exportError = `Could not check the export: ${(exportRead.reason as Error).message}`;
    if (archiveRead.status === 'fulfilled') applyArchive(archiveRead.value);
    else if (!gone) archiveError = `Could not check the archive: ${(archiveRead.reason as Error).message}`;
    if (gone) return;
    loadError = failures.length ? `Could not load all of this job: ${[...new Set(failures)].join('; ')}` : '';
    // And again in a few seconds: an inactive job sends no live payload.
    if (!gone && (failures.length || exportRead.status === 'rejected')) {
      retry = window.setTimeout(() => !reloading && reload(), 5000);
    }
  }

  // The export is built on a background task, so the page polls while one is
  // running. A job that has never been exported answers 404, which is not an
  // error worth showing.
  async function fetchExport(): Promise<JobExport | null> {
    try {
      return await api.jobExport(jobId);
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) return null;
      throw e;
    }
  }

  function applyExport(value: JobExport | null) {
    jobExport = value;
    exportStarted = false;
    exportError = '';
    if (value?.state === 'running') pollExport();
  }

  // One poll at a time; a failed one polls again (one that stopped left
  // "Building…" up after the export was ready).
  function pollExport() {
    window.clearTimeout(exportPoll);
    if (destroyed || gone) return;
    exportPoll = window.setTimeout(async () => {
      try {
        const value = await fetchExport();
        // An export being polled cannot vanish unless its job did: a 404 here
        // reads as "never exported" to fetchExport, so ask the job.
        if (value === null && jobExport !== null) api.job(jobId).catch((read) => goneIf(read));
        applyExport(value);
      } catch (e) {
        if (goneIf(e)) return;
        exportError = `Could not check the export: ${(e as Error).message}`;
        pollExport();
      }
    }, 3000);
  }

  async function startExport() {
    if (busy) return;
    busy = true;
    error = '';
    notice = '';
    try {
      await api.startExport(jobId);
      exportGen += 1;
      exportStarted = true;
    } catch (e) {
      if (!goneIfConfirmed(e)) error = (e as Error).message;
      busy = false;
      return;
    }
    // Started: a read that fails now is the export's to retry, not the
    // action's error (it left "Export results" up, and a second click a 409).
    try {
      applyExport(await fetchExport());
    } catch (e) {
      exportError = `Could not check the export: ${(e as Error).message}`;
      pollExport();
    } finally {
      busy = false;
    }
  }

  // An archive is built and freed on a background task: polled while it is.
  function applyArchive(value: ArchiveDetail) {
    archive = value;
    archiveError = '';
    const state = value.archive?.state;
    if (state === 'building' || state === 'serving' || state === 'freeing') pollArchive();
  }

  function pollArchive() {
    window.clearTimeout(archivePoll);
    if (destroyed || gone) return;
    archivePoll = window.setTimeout(async () => {
      try {
        const before = archive?.archive?.state;
        applyArchive(await api.jobArchive(jobId));
        // The header's chip and the actions follow the archive's state.
        if (archive?.archive?.state !== before) reload();
      } catch (e) {
        if (goneIf(e)) return;
        archiveError = `Could not check the archive: ${(e as Error).message}`;
        pollArchive();
      }
    }, 3000);
  }

  function gigabytes(bytes: number): string {
    return bytes >= 1024 ** 3 ? `${(bytes / 1024 ** 3).toFixed(1)} GB` : megabytes(bytes);
  }

  function startArchive() {
    if (busy || !stats) return;
    const racks = stats.opening_racks?.racks_analyzed ?? 0;
    const freed = archive?.estimated_bytes_freed;
    if (
      !confirm(
        `Archive this job? Its ${racks.toLocaleString()} analysed racks' analyses` +
          (freed ? ` (about ${gigabytes(freed)} of the database)` : '') +
          ', its rack standings and its tasks\' requests are deleted from the database once a copy ' +
          'of its final export and a rack search are in the artifact store and checked. ' +
          'What stays: the download, the rack search and random rack, its tasks, contributors and counters. ' +
          'It is frozen from then on: no consensus change, export or reactivation. ' +
          'This cannot be undone from the site (RUNBOOK: restoring the rows from a nightly dump).'
      )
    )
      return;
    run(async () => {
      await api.startArchive(jobId);
    }, 'Archiving: the export is copied and the rack search written and checked first; nothing is deleted until then.');
  }

  $: archiveState = archive?.archive?.state ?? null;
  $: archiving = archiveState === 'building' || archiveState === 'serving' || archiveState === 'freeing';
  // Archived, or being archived: what would change the job is refused.
  $: frozen = archiving || archiveState === 'archived';

  $: exportView = stats
    ? exportSummary(jobExport, stats.job)
    : { label: null, note: null, button: 'Export results' };

  function megabytes(bytes: number | null): string {
    return bytes === null ? '—' : `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  onMount(() => {
    reload();
    const unsubscribe = subscribeToJob<JobStats>(
      jobId,
      (value) => {
        streamPayloads += 1;
        stats = value;
        if ((loadError || exportError) && !reloading && !gone) reload();
      },
      (status) => status === 404 && markGone()
    );
    return () => {
      destroyed = true;
      window.clearTimeout(exportPoll);
      window.clearTimeout(archivePoll);
      window.clearTimeout(retry);
      unsubscribe();
    };
  });

  // One action at a time: a double click sent two purges, or rebuilt every
  // generation twice.
  async function run(action: () => Promise<unknown>, message: string) {
    if (busy) return;
    busy = true;
    error = '';
    notice = '';
    try {
      await action();
      notice = message;
      await reload();
    } catch (e) {
      if (!goneIfConfirmed(e)) error = (e as Error).message;
    } finally {
      busy = false;
    }
  }

  // Leave-generation KLVs are derivable from the results they were built from,
  // so a lost object is repairable without a restore. Rebuilding also answers
  // whether each object still holds the bytes recorded when the generation
  // closed. See PLAN.md, "Artifacts: back up, or rebuild?".
  async function rebuildArtifacts(force = false) {
    if (busy) return;
    // Forcing replaces every generation's object with what the database
    // rebuilds now -- including ones that differ. A closed generation's rows
    // do not move (a late result is credited, not folded), so a difference
    // means the object or the rows were damaged or replaced, and the object
    // may be the KLV workers played.
    if (
      force &&
      !confirm(
        'Rewrite every generation\'s KLV from the database? Every object is replaced, ' +
          'matching or not, and after a MAGPIE builder change they all differ. ' +
          'The replaced versions stay in the bucket as noncurrent versions. ' +
          'The job must be deactivated first.'
      )
    ) {
      return;
    }
    busy = true;
    error = '';
    notice = '';
    rebuild = null;
    try {
      rebuild = await api.rebuildArtifacts(jobId, force);
      const missing = rebuild.filter((r) => r.rewritten).length;
      // A generation written by a different builder is expected to differ:
      // MAGPIE builds these now, so an upgrade legitimately changes the bytes.
      // Counting it as drift would make every upgrade read as data loss.
      const drifted = rebuild.filter((r) => !r.matches && r.same_builder).length;
      const rebuilt = rebuild.filter((r) => !r.same_builder).length;
      // Left for an admin: workers refuse these until one is resolved.
      const foreign = rebuild.filter((r) => !r.object_accounted_for && !r.rewritten).length;
      notice =
        `Checked ${rebuild.length} generations: ${missing} rewritten, ` +
        `${drifted} differing from the recorded hash` +
        (rebuilt > 0 ? `, ${rebuilt} built by a different MAGPIE builder` : '') +
        (foreign > 0
          ? `; ${foreign} holding bytes nothing here accounts for, which workers refuse — restore the right object version or force a rebuild.`
          : '.');
    } catch (e) {
      if (!goneIfConfirmed(e)) error = (e as Error).message;
    } finally {
      busy = false;
    }
  }

  // Both are one click away from Activate and neither can be taken back: a
  // purge deletes every task, claim and result the job holds, and a completed
  // job can never be reactivated. Delete already asked; these did not.
  function purge() {
    if (busy) return;
    if (
      !confirm(
        'Purge this job? Every task, claim and result it holds is deleted and the job starts over, inactive at 0% until you give it an allocation.' +
          (archiveState === 'archived' ? ' Its archive -- the download and the rack search -- is deleted too.' : '') +
          ' This cannot be undone.'
      )
    )
      return;
    // Every job comes back inactive at 0%, as a created one is. Said as
    // "starts over", an admin who had purged a completed job watched it do
    // nothing.
    run(
      () => api.purgeJob(jobId),
      'Results purged. The job is inactive at 0%: give it an allocation on the Allocation page to start over from its first task.'
    );
  }

  function forceComplete() {
    if (busy) return;
    if (
      !confirm(
        'Force-complete this job? It stops dispatching and its allocation goes to 0%: a completed job cannot be reactivated (only a purge, which deletes its results, starts it over).'
      )
    )
      return;
    run(() => api.completeJob(jobId), 'Job force-completed.');
  }

  // Accepted leave results are staged and merged into the per-rack totals in
  // batches; this merges now, for an admin who wants the rack figures current.
  async function mergeProgress() {
    if (busy) return;
    busy = true;
    error = '';
    notice = '';
    try {
      const merged = await api.mergeLeaveProgress(jobId);
      await reload();
      notice =
        `Merged ${merged.folds_merged.toLocaleString()} staged results into ` +
        `${merged.racks_updated.toLocaleString()} racks.`;
    } catch (e) {
      if (!goneIfConfirmed(e)) error = (e as Error).message;
    } finally {
      busy = false;
    }
  }

  async function remove() {
    if (busy) return;
    if (
      !confirm(
        'Delete this job and every task and result it holds?' +
          (archiveState === 'archived' ? ' Its archive -- the download and the rack search -- is deleted too.' : '') +
          ' This cannot be undone.'
      )
    )
      return;
    busy = true;
    error = '';
    notice = '';
    try {
      await api.deleteJob(jobId);
      goto('/jobs');
    } catch (e) {
      if (!goneIfConfirmed(e)) error = (e as Error).message;
    } finally {
      busy = false;
    }
  }
</script>

{#if error}<p class="mb-4 text-destructive">{error}</p>{/if}
{#if loadError}<p class="mb-4 text-destructive">{loadError}</p>{/if}
{#if exportError}<p class="mb-4 text-destructive">{exportError}</p>{/if}
{#if archiveError}<p class="mb-4 text-destructive">{archiveError}</p>{/if}
{#if notice}<p class="mb-4 text-success">{notice}</p>{/if}

{#if !stats}
  {#if !gone}<p class="text-muted-foreground">Loading…</p>{/if}
{:else}
  <div class="space-y-6">
    <JobHeader job={stats.job} {config}>
      <a href="/jobs/{jobId}" class="text-sm">public view</a>
    </JobHeader>
    <JobStatusCard {stats} />
    <JobProgressCard {stats} />
    <DerivedDataStatus {jobId} />

    <div class="card space-y-4">
      <h2 class="text-lg font-medium">Controls</h2>
      <p class="text-xs text-muted-foreground">
        An allocation is a share of claims, not of worker time: a job whose tasks take longer holds
        more of the fleet than its share.
      </p>
      <p class="text-sm" data-testid="job-allocation">
        Allocation: <span class="tabular-nums font-medium">{stats.job.allocation}%</span> of claims
        {#if stats.job.status === 'completed'}
          (completed jobs hold 0%)
        {:else if stats.job.allocation === 0}
          (inactive: offered to nobody)
        {/if}
        · <a href="/admin/allocation">change it on the Allocation page</a>
      </p>
      <form class="flex flex-wrap items-end gap-3" on:submit|preventDefault={saveTimeLimit} data-testid="job-time-limit">
        <div>
          <label class="label" for="time-limit">Task Time Limit (Seconds)</label>
          <input
            id="time-limit"
            type="number"
            min="600"
            max="86400"
            step="1"
            required
            class="input w-40"
            bind:value={timeLimit}
          />
        </div>
        <button
          class="btn-secondary"
          disabled={busy || gone || !timeLimitValid || timeLimit === stats.job.max_task_seconds}
        >
          Save
        </button>
        <p class="basis-full text-xs text-muted-foreground">
          {#if timeLimitValid}{computeTime(timeLimit)}.{:else}<span class="field-error"
              >A whole number of seconds from 600 to 86,400 (ten minutes to a day).</span
            >{/if}
          A worker stops one of this job's tasks that runs this long and hands it back.
          {stats.job.time_limit_declines.toLocaleString()} of its tasks have hit the limit so far. A change
          applies to the claims made from now on; those already made keep their deadlines.
        </p>
      </form>
      <form class="flex flex-wrap items-end gap-3" on:submit|preventDefault={saveMinMagpie} data-testid="job-min-magpie">
        <div>
          <label class="label" for="min-magpie">Oldest MAGPIE</label>
          <input
            id="min-magpie"
            type="text"
            inputmode="decimal"
            autocomplete="off"
            spellcheck="false"
            required
            class="input w-40"
            bind:value={minMagpie}
          />
        </div>
        <button
          class="btn-secondary"
          disabled={busy || gone || !minMagpieValid || minMagpie.trim() === stats.job.min_magpie_version}
        >
          Save
        </button>
        <p class="basis-full text-xs text-muted-foreground">
          {#if !minMagpieValid}<span class="field-error">A version such as 0.1.5.</span>{/if}
          Workers older than this are not given this job's tasks. A change applies to the claims made from now on;
          those already made keep their tasks. It never changes the job's status, and a version below the fleet's
          own minimum has no effect.
        </p>
      </form>
      <div class="flex flex-wrap items-end gap-3">
        <!-- A completed job is final: the server refuses a second completion (409). -->
        <button
          class="btn-secondary"
          disabled={busy || gone || stats.job.status === 'completed'}
          on:click={forceComplete}
        >
          Force complete
        </button>
        <button
          class="btn-secondary"
          disabled={busy || gone || archiving}
          title={archiving ? 'Purge it once its archive is done, or has failed' : undefined}
          on:click={purge}>Purge results</button
        >
        {#if stats.job.job_type === 'leave_generation'}
          <button class="btn-secondary" disabled={busy || gone} on:click={() => rebuildArtifacts()}>Check artifacts</button>
          <button class="btn-destructive" disabled={busy || gone} on:click={() => rebuildArtifacts(true)}>Force rebuild</button>
          <button
            class="btn-secondary"
            title="Fold staged results into the rack totals now, rather than at the next half-hourly merge"
            disabled={busy || gone}
            on:click={mergeProgress}
          >
            Merge progress now
          </button>
        {/if}
        <button
          class="btn-destructive"
          disabled={busy || gone || archiving}
          title={archiving ? 'Delete it once its archive is done, or has failed' : undefined}
          on:click={remove}>Delete job</button
        >
      </div>
      <p class="text-xs text-muted-foreground">
        The allocation is the job's on/off switch: above 0% it is active, and at 0% it is inactive
        and offered to nobody. The active jobs may allocate at most 100% between them, so shares are
        set together on the Allocation page.
      </p>

      {#if rebuild}
        <div class="overflow-x-auto">
          <table class="table">
            <thead>
              <tr>
                <th>Generation</th>
                <th>Object</th>
                <th>Hash</th>
                <th>Served</th>
                <th>Action</th>
              </tr>
            </thead>
            <tbody>
              {#each rebuild as row}
                <tr>
                  <td class="tabular-nums">{row.generation}</td>
                  <td class={row.object_present ? '' : 'text-destructive'}>
                    {row.object_present ? 'present' : 'missing'}
                  </td>
                  <td
                    class={row.matches || !row.same_builder ? '' : 'text-destructive'}
                    title={row.stored_sha256}
                  >
                    {#if !row.same_builder}
                      built by {row.stored_builder}, rebuilt by {row.rebuilt_builder}
                    {:else}
                      {row.matches ? 'matches' : 'differs from the recorded hash'}
                    {/if}
                  </td>
                  <td
                    class="font-mono text-xs {row.object_accounted_for || row.rewritten
                      ? ''
                      : 'text-destructive'}"
                    title={row.object_sha256 ?? 'missing'}
                  >
                    {row.served_sha256.slice(0, 12)}{#if !row.object_accounted_for && !row.rewritten}
                      <span class="font-sans">— the object holds {row.object_sha256?.slice(0, 12)}, which nothing accounts for</span>{/if}
                  </td>
                  <td>{row.rewritten ? 'rewritten' : 'left alone'}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
        <p class="text-xs text-muted-foreground">
          A missing object is rebuilt from the job's rack progress. A differing hash is not: a closed
          generation's rows do not change, so a difference means the object or the rows were damaged
          or replaced (a restore from another point, a hand edit). Find out which before forcing a
          rebuild, which would replace the KLV workers actually played with.
        </p>
        <p class="text-xs text-muted-foreground">
          A generation built by a different MAGPIE builder is expected to differ and is not
          drift. MAGPIE builds these KLVs, so an upgrade can legitimately change the bytes for
          the same leave values; only two artifacts from the <em>same</em> builder disagreeing
          is evidence of anything.
        </p>
      {/if}
    </div>

    <div class="card space-y-3">
      <h2 class="text-lg font-medium">Export</h2>
      <p class="text-xs text-muted-foreground">
        The job's whole corpus as one gzipped NDJSON file, built on a background task and
        downloaded straight from the artifact store. An opening-rack line is a rack with its
        ranked moves; a games job that captured positions gets those as a second file. A job
        still taking results exports a snapshot as of when it was read; a completed job's final
        export is refused while its last claims are still in flight.
      </p>
      <div class="flex flex-wrap items-center gap-3">
        <button
          class="btn-secondary"
          on:click={startExport}
          disabled={busy || gone || frozen || exportStarted || jobExport?.state === 'running'}
          title={frozen ? 'An archived job is not exported again: its archive keeps the final export' : undefined}
        >
          {exportView.button}
        </button>
        {#if jobExport}
          <span class="text-sm">
            {#if jobExport.state === 'running'}
              Building…
            {:else if jobExport.state === 'ready'}
              {#if exportView.label}
                <span class:text-warning={!jobExport.is_final}>{exportView.label}</span> ·
              {/if}
              {(jobExport.row_count ?? 0).toLocaleString()} rows ·
              {megabytes(jobExport.bytes)}
              {#if jobExport.download_url}
                · <a href={jobExport.download_url}>download</a>
              {/if}
              {#if jobExport.sha256}
                · <span class="whitespace-nowrap">SHA-256 of the .gz</span>
                <code class="break-all text-xs">{jobExport.sha256}</code>
              {/if}
              {#if jobExport.positions_row_count !== null}
                · {jobExport.positions_row_count.toLocaleString()} captured positions ·
                {megabytes(jobExport.positions_bytes)}
                {#if jobExport.positions_download_url}
                  · <a href={jobExport.positions_download_url}>download positions</a>
                {/if}
                {#if jobExport.positions_sha256}
                  · <span class="whitespace-nowrap">SHA-256 of the .gz</span>
                  <code class="break-all text-xs">{jobExport.positions_sha256}</code>
                {/if}
              {/if}
              {#if jobExport.download_url}(links valid for up to an hour){/if}
            {:else if jobExport.state === 'expired'}
              Expired: the store keeps an export for thirty days. Export again to rebuild it.
            {:else}
              <span class="text-destructive">Failed: {jobExport.error ?? 'unknown error'}</span>
            {/if}
          </span>
        {/if}
      </div>
      {#if exportView.note}
        <p class="text-xs text-muted-foreground">{exportView.note}</p>
      {/if}
    </div>


    {#if stats.job.job_type === 'opening_rack'}
      <div class="card space-y-3" data-testid="job-archive">
        <h2 class="text-lg font-medium">Archive</h2>
        <p class="text-xs text-muted-foreground">
          A completed job's analyses moved out of the database into the artifact store: a copy of its
          final export, kept for good, and a rack search read a block at a time. The rack search, random
          rack and the download work as before; the job's analyses, rack standings and task requests are
          deleted, its tasks, contributors and counters kept. Nothing is deleted until the archive is
          written and checked, and an archived job is never changed again.
        </p>
        {#if archive === null}
          <p class="text-sm text-muted-foreground">{archiveError ? 'Could not load the archive.' : 'Loading…'}</p>
        {:else}
          {@const row = archive.archive}
          {#if row === null || row.state === 'failed'}
            <div class="flex flex-wrap items-center gap-3">
              <button
                class="btn-secondary"
                disabled={busy || gone || archive.refusal !== null}
                title={archive.refusal ?? undefined}
                on:click={startArchive}
              >
                {row?.state === 'failed' ? 'Archive again' : 'Archive'}
              </button>
              {#if archive.refusal}
                <span class="text-sm text-muted-foreground">Not now: {archive.refusal}.</span>
              {:else if archive.estimated_bytes_freed}
                <span class="text-sm text-muted-foreground"
                  >Frees about {gigabytes(archive.estimated_bytes_freed)} of analyses.</span
                >
              {/if}
            </div>
            {#if row?.state === 'failed'}
              <p class="text-sm text-destructive">
                The last archive failed, and left the job as it was: {row.error ?? 'unknown error'}
              </p>
            {/if}
          {:else}
            <p class="text-sm" data-testid="job-archive-state">
              {#if row.state === 'building'}
                Building: copying the final export and writing the rack search, then checking both. Nothing
                is deleted yet…
              {:else if row.state === 'serving' || row.state === 'freeing'}
                Searches read the archive. Deleting the job's rows from the database
                {#if row.freed_through}(through rack <span class="font-mono">{row.freed_through}</span>){/if}…
                <!-- On a serving or freeing archive `error` only ever says why
                     the rebuild of the analysis tables is waiting
                     (archive::wait_for_rebuild). -->
                {#if row.error}
                  <span class="block text-muted-foreground" data-testid="job-archive-waiting"
                    >Not yet: {row.error}.</span
                  >
                {/if}
              {:else}
                Archived {row.completed_at ? new Date(row.completed_at).toLocaleString() : ''}.
              {/if}
            </p>
            {#if row.search_racks !== null}
              <p class="text-sm">
                {row.search_racks.toLocaleString()} racks in {(row.search_blocks ?? 0).toLocaleString()} blocks ·
                rack search {megabytes(row.search_bytes)} · download {megabytes(row.results_bytes)}
                {#if archive.download_url}
                  · <a href={archive.download_url}>download</a> (link valid for up to an hour)
                {/if}
                {#if row.results_sha256}
                  · <span class="whitespace-nowrap">SHA-256 of the .gz</span>
                  <code class="break-all text-xs">{row.results_sha256}</code>
                {/if}
              </p>
            {/if}
          {/if}
        {/if}
      </div>
    {/if}

    {#if config?.opening_racks}
      <ConsensusEditor
        {jobId}
        {config}
        disabled={busy || gone || frozen}
        on:saved={() => {
          // The settings changed: read them again with the job. In place, so
          // the card -- and the notice it shows -- stays up meanwhile.
          api
            .jobConfig(jobId)
            .then((value) => (config = value))
            .catch(() => {});
          reload();
        }}
      />
    {/if}
    {#if stats.games}
      <MatchScore games={stats.games} players={config?.players.map((p) => p.name) ?? []} />
    {/if}
    <MatchTestCard {stats} players={config?.players.map((p) => p.name) ?? []} />

    <div class="card">
      <h2 class="mb-1 text-lg font-medium">Data gaps</h2>
      <p class="mb-3 text-sm text-muted-foreground">
        Files workers reported they could not match when they declined this job. A job pinned to
        data nobody has yet gets nothing done and says nothing about it; this is what turns that
        absence into a statement. The fix is an admin decision — wait for the MAGPIE release that
        installs the data, or pin the job to the older rows.
      </p>
      {#if gaps === null}
        <p class="text-sm text-muted-foreground">
          {loadError ? 'Could not load the data gaps.' : 'Loading…'}
        </p>
      {:else if gaps.length}
        <table class="table">
          <thead>
            <tr>
              <th>File</th><th>Expected digest</th>
              <th class="text-right">Workers</th><th class="text-right">Declines</th>
            </tr>
          </thead>
          <tbody>
            {#each gaps as gap}
              <tr>
                <td>{gap.role} {gap.name}</td>
                <td class="font-mono text-xs">{gap.expected.slice(0, 12)}</td>
                <td class="text-right tabular-nums">{gap.workers}</td>
                <td class="text-right tabular-nums">{gap.declines}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {:else}
        <p class="text-sm text-muted-foreground">No worker has declined this job.</p>
      {/if}
    </div>

    <div class="card" data-testid="skipped-tables">
      <h2 class="mb-1 text-lg font-medium">Tables skipped</h2>
      <p class="mb-3 text-sm text-muted-foreground">
        Wordmaps are a best attempt (and so were the retired word and rack info tables, which
        older workers still report): a contributor short of
        disk or memory runs a task without the ones that do not fit. That is slower, and its games
        are as valid (a static player plays the same moves). Tasks here run slow, and may reach the
        job's time limit, for that reason alone.
      </p>
      {#if skipped === null}
        <p class="text-sm text-muted-foreground">
          {loadError ? 'Could not load the skipped tables.' : 'Loading…'}
        </p>
      {:else if skipped.length}
        <table class="table">
          <thead>
            <tr><th>Table</th><th class="text-right">Workers</th><th class="text-right">Tasks</th></tr>
          </thead>
          <tbody>
            {#each skipped as table}
              <tr>
                <td>{TABLE_NAMES[table.role]}</td>
                <td class="text-right tabular-nums">{table.workers.toLocaleString()}</td>
                <td class="text-right tabular-nums">{table.tasks.toLocaleString()}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {:else}
        <p class="text-sm text-muted-foreground">Every task ran with every table its players use.</p>
      {/if}
    </div>

    <div class="card">
      <h2 class="mb-3 text-lg font-medium">Contributors</h2>
      <WorkerTable workers={stats.workers} totals={stats} />
    </div>

    <!-- The settings last, as on the public page. -->
    {#if config}
      <JobSettings {config} />
    {/if}
  </div>
{/if}
