# Archiving opening-rack jobs

**Goal:** let an admin archive a completed opening-rack job. Archiving frees the job's analysis data in Postgres and keeps two things working: the results download and the rack search on the job's page. Then move production to a smaller RDS instance.
**Status:** built (phases 1–8) on the `archive-plan` branch, 2026-12-09, with decisions 1, 2 and 4 as recommended, and deployed. `fa99891d` was archived on 2026-12-10, its rows freed by a table rebuild by hand. Since then `archive::free` rebuilds the tables itself for a large job ("As built"). RUNBOOK.md, "Archiving a job", is the operator's procedure. See "As built" for where the code departs from the design below.
**Evidence date:** 2026-12-08, from production (`scripts/prod-sql.sh`, read-only catalog and count queries) and the code at `414c12b`.

## As built

Where the implementation differs from the design below, and why:

- **Keys carry an attempt.** Objects live at `archives/<job>/<attempt>/{results,search}.ndjson.gz`, and `job_archives` has an `attempt` UUID. Every write the background task makes is guarded on it. Without it, a build that outlived its row (failed by a restart, then started again) could switch the new attempt or delete its objects.
- **The task role could not delete objects.** The plan assumed it could. `infra/ecs.tf` now grants `s3:DeleteObject` on `exports/*` and `archives/*` only. A failed attempt, a purge and a delete remove their objects with it.
- **The read switch is its own query** (`archive::served`), on the rack search, random rack, feed and stream paths only. It is not a `LEFT JOIN` in `load_job`, which every job read would pay for.
- **Random rack reads up to 4 random blocks** (one per rack asked for, at most 4), so a page of samples isn't all neighbours. Each block is one ranged GET, and the 32-block cache serves repeats.
- **Requests are freed by task seed,** in batches of 2,000 tasks, with the cursor held in memory. A resumed free rescans from the start, which costs one index probe per already-empty batch. `freed_through` is the cursor of the records and standings, the part that takes hours.
- **Verify samples 2,000 random racks plus up to 2,000 with several analyses,** from reservoirs filled during the build, rather than 2,000 in all.
- **The admin detail estimates the space freed** (`estimated_bytes_freed`: the `position_analysis_*` tables' size times the job's share of their records), and the confirm dialog shows it.
- **Undo is `restore-job.sh` with `UNARCHIVE=1`.** It refuses unless production has the job `archived` and the scratch copy is from before freeing. It loads the rows, then removes the archive rows in one transaction. Without the flag, the script refuses an archived job.
- **`scripts/ops-sql/vacuum-archived.sql`** is rollout step 6.
- **No e2e test.** The flow is covered by `backend/tests/archive.rs` (I-ARCHIVE-1 to 10) and `artifacts.rs` (I-ART-6) against real Postgres and MinIO. The frontend's new pieces are checked by `svelte-check` and a unit test of the status chip.
- **A large job is freed by rebuilding the tables, not rack by rack** (added after `fa99891d`'s archive, below). When the archived job holds at least half of `position_analysis_records` and at least `ARCHIVE_REBUILD_MIN_RECORDS` (50,000) records, `archive::free` copies every other job's records, moves, plies and inference into temporary tables, truncates the four tables and puts the copies back, all in one transaction. The job's share comes from `pg_stats` (its `job_id` frequency) times `pg_class.reltuples`, or from an exact count when the statistics don't have it. The rebuild runs only while no job is active: until then the archive stays `freeing` with every row present, serving from the archive, and `error` says why. The sweep tries again every 10 minutes. Standings and requests are still freed by the batch loops afterwards. Below the threshold nothing changed.

### `fa99891d`, 2026-12-09/10

The first archive on production showed why. Building took 4 hours and 15 minutes (20:33 to 00:47 UTC), and the switch and verify were clean. Then freeing rack by rack, as designed above, failed on `db.t3.micro`:

- **It was far too slow.** A batch reaches its rows through indexes. The rows lie in the order they were written, with the job's racks spread over its whole run, so nearly every row deleted costs a page read of its own. About 1,200 read IOPS (100 MB/s) deleted about 250 racks a minute while the instance's EBS burst lasted, which would take more than 9 days for 3.2M racks.
- **It took the site down.** It drained the instance's EBS byte balance in about 40 minutes (01:26 UTC). Read latency went from 1.7 ms to about 100 ms, and `/api/jobs` and job pages returned 503s.
- **RDS restarted the instance.** At 03:00 the nightly `pg_dump` started reading the same tables. At 04:36, with the dump, the free loop and an ops copy all running on 1 GB of RAM and swap in use, RDS restarted the instance; the Postgres log shows a clean shutdown. That night's dump was lost, and the free loop died with its connection, so freeing stalled until the backend restarted.

The rows were freed by hand instead, with the steps `rebuild_tables` now takes. The copy of the 6% to keep (other jobs' 403,372 records, 4.0M moves and 8.1M plies) took about 6 minutes once the burst balance had refilled; the records part had taken 21 minutes earlier, beside the dump. The truncate and putting the rows back took 13 minutes under the exclusive lock. Restarting the backend let the batch loops clear the standings (3.19M rows) in 27 minutes, and the job was `archived` at 07:06 UTC. The database went from 27 GB to 2.2 GB, with `VACUUM FULL` needed only on `opening_rack_progress` and `opening_rack_requests`.

## The numbers

The production database is 27 GB. One job holds almost all of it.

| Table | Size | Rows | What it holds |
|---|---|---|---|
| `position_analysis_plies` | 12 GB | 142M | Per-ply sim stats for every stored move |
| `position_analysis_moves` | 11 GB | 70M | The top 10 moves of every analysis |
| `position_analysis_records` | 2.3 GB | 6.8M | One row per analysis of a rack |
| `opening_rack_progress` | 734 MB | 3.6M | One row per rack: its standing toward consensus |
| `opening_rack_requests` | 659 MB | 700k | Each task's racks, and the reissue candidates |
| `task_claims` | 391 MB | 715k | Who did each task |
| `tasks` | 132 MB | 712k | |
| Everything else | Under 1 MB | | |

The jobs that hold this data:

| Job | Status | Records | Final export |
|---|---|---|---|
| `fa99891d` "CSW24 Opening Racks" | completed, all 3,199,724 racks settled | 6,735,009 | 3,037 MB, built 2026-12-03 |
| `460bbe2e` "NWL23 Opening Racks" | inactive, 403,150 of 3,199,724 racks analysed | 403,150 | none |
| six "CSW24 Move List Size" game jobs | captured positions | 222 in all | n/a |

Archiving `fa99891d` frees about **25 GB of the 27 GB**: about 94% of each `position_analysis_*` table, about 3.2M of the 3.6M `opening_rack_progress` rows, and most of `opening_rack_requests`. About 2 GB stays, most of it NWL23's partial run.

**Deadline: 2027-01-01.** The bucket deletes everything under `exports/` 30 days after it's written (`infra/s3.tf`, `expire-job-exports`). The backend stops offering an export after 29 days (`exports::EXPORT_LIFETIME_DAYS`). `fa99891d`'s final export therefore disappears from the site on 2027-01-01 and from S3 a day later. After that date, archiving needs a fresh export first; that's possible only while the rows are still in Postgres.

## What an archived job keeps and loses

| Kept | Where |
|---|---|
| The results download (the final export, byte for byte) | Copied to a new `archives/` prefix in S3 that never expires |
| The rack search (`/api/jobs/:id/results?rack=`) and "random rack" (`/rack-samples`), with the same JSON as today | A new search file in S3 that is sorted by rack and read by byte range, with a small block index in Postgres |
| The job row, its counters (`racks_analyzed`, `racks_settled`, `movegens` and so on), config, player config, export rows | Postgres, unchanged |
| `tasks` and `task_claims` | Postgres, unchanged (see decision 1) |

| Freed | Size for `fa99891d` |
|---|---|
| `position_analysis_records`, `_moves`, `_plies`, `_inference` rows | About 24 GB |
| `opening_rack_progress` rows | About 650 MB |
| `opening_rack_requests` rows | About 600 MB |

What stops working for an archived job:
- The unfiltered results feed (`/api/jobs/:id/results` without `?rack=`). No page reads it; it will answer `410 Gone` with a pointer to the download.
- Consensus edits, reactivation and new exports. An archived job is frozen.

## Decisions for you

1. **Keep `tasks` and `task_claims`. Recommended: keep.** They're about 0.5 GB for `fa99891d`. The job page's contributor list and each contributor's per-job-type totals (`/api/workers/*/movegens`) read them. Freeing them would mean adding a per-job contributor snapshot table and changing those reads, for 2% of the savings. You asked to free everything except the download and the search, so I'm flagging this as a deliberate exception. Freeing them can be a follow-up.
2. **Where the search data lives. Recommended: S3, with a block index in Postgres.**
   - **Option A, S3:** Postgres keeps an index of roughly 40,000 rows (a few MB). Each search does one indexed probe plus one ranged S3 GET of about 100 KB, which adds about 30 to 80 ms.
   - **Option B, a compact table in Postgres:** one row per rack, holding a compressed blob of what the search returns. It's simpler (no ranged reads, and backups and restores cover it) but keeps about 2 to 3 GB per archived job in Postgres and in every nightly dump.

   A goes further toward the instance goal. B is a reasonable fallback if ranged reads prove awkward.
3. **Instance target. Recommended: `db.t4g.small` (2 GB RAM).** It's about $24/month cheaper than `db.t4g.medium`; `db.t4g.micro` saves about $36/month. These are approximate on-demand prices for us-east-1; check them before deciding. Leftover data after archiving is about 2 GB, which fits small comfortably and micro barely. The trouble came on 11-17 on a 1 GB instance holding 15 GB of data. See "What this doesn't fix".
4. **No unarchive feature.** The undo path is `scripts/restore-job.sh` from a nightly dump taken before the archive; dumps are kept 365 days. The script must learn to clear the archive rows (phase 5).

## Design

### State

New migration `0007_job_archives.sql`, additive. (0004 is held by the `drop-consensus-pct` branch, and 0005 and 0006 are taken.)

```sql
CREATE TABLE job_archives (
    job_id          UUID PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    -- building: reading the job and writing the objects; nothing is freed or switched
    -- serving:  verified; searches and downloads read the archive; rows still present
    -- freeing:  deleting the job's rows in batches; resumable
    -- archived: done
    -- failed:   building or verifying failed; the job is untouched and may be retried
    state           TEXT NOT NULL CHECK (state IN ('building','serving','freeing','archived','failed')),
    export_id       UUID REFERENCES job_exports(id) ON DELETE SET NULL,  -- the export it copied
    results_key     TEXT,  results_bytes BIGINT, results_sha256 TEXT, results_row_count BIGINT,
    search_key      TEXT,  search_bytes  BIGINT, search_sha256  TEXT,
    search_racks    BIGINT, search_blocks INT,
    census          TEXT,   -- job_census at the start: what is being freed
    freed_through   TEXT,   -- keyset cursor of the batched delete (a rack)
    error           TEXT,
    requested_by    UUID REFERENCES users(id) ON DELETE SET NULL,
    requested_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    serving_at      TIMESTAMPTZ,
    completed_at    TIMESTAMPTZ
);

CREATE TABLE job_archive_blocks (
    job_id       UUID NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    block        INT  NOT NULL,      -- 0..search_blocks-1, for a random pick
    first_rack   TEXT NOT NULL,      -- canonical spelling, as records store it
    byte_offset  BIGINT NOT NULL,
    byte_length  INT  NOT NULL,
    PRIMARY KEY (job_id, block)
);
CREATE UNIQUE INDEX job_archive_blocks_rack_idx ON job_archive_blocks (job_id, first_rack);
```

A job counts as archived for reads once its row is `serving`, `freeing` or `archived`. One `LEFT JOIN` on the job load (`load_job`) is enough; there is no new column on `jobs`.

### The search file

- **Key:** `archives/<job_id>/search.ndjson.gz`.
- **Format:** gzip members joined end to end. Each member holds whole racks, as NDJSON lines `{"rack": "...", "items": [...]}`, about 256 KB before compression. A rack never spans two members.
- **Lines:** each `items` is exactly the array `rack_lookup` returns today: `analysis`, `rank`, `move`, `score`, `equity`, `iterations`, `win_percentage`, and `plies` for plies 0 and 1, with the same `RACK_LOOKUP_MOVES / analyses` cap per analysis. Building it reuses the lookup's SQL, so the archived answer matches the live one by construction, and verification checks that.
- **Size:** an estimated 1.5 to 2 GB compressed for `fa99891d`. The 3 GB export holds all five plies and more fields.
- **Readable as a whole:** a concatenated gzip stream is still a valid `.gz`, so `zcat` reads the file end to end. That's a bonus, not a requirement.

How reads use it:
- **Search:** spell the rack canonically (`RackIndex::spelling`), then run `SELECT block, byte_offset, byte_length FROM job_archive_blocks WHERE job_id = $1 AND first_rack <= $2 ORDER BY first_rack DESC LIMIT 1`. Fetch that byte range, gunzip it, and find the line. A rack not found returns an empty page, as today.
- **Random rack:** pick a random `block` below `search_blocks`, fetch it, and pick a random line from it. That's one GET.
- **Cache:** a small in-process LRU of decoded blocks (about 32) makes repeated lookups and "random rack" cheap. This is optional.

### The results download

- `CopyObject` (server-side) copies the final export to `archives/<job_id>/results.ndjson.gz`. Objects over 5 GB need `UploadPartCopy`; build that path too, because `fa99891d`'s 3 GB already uses most of that limit.
- The archive keeps its own `results_key`. The `job_exports` rows are left alone and expire as before.
- The admin results stream (`job_results_stream`) and the admin page's download take an archived job to `results_key` (presigned, `DOWNLOAD_URL_TTL`), ahead of `exports::newest_ready`.

### Building, verifying, switching, freeing

The archive runs as a background task, shaped like an export (`exports::run`): a spawned task, a `job_archives` row the page polls, and a slot from the same build semaphore (`EXPORT_BUILDS`).

1. **Preconditions,** checked at request time and again under the job's row lock:
   - the job is an opening-rack job and `completed`;
   - no claim is open (`refuse_unsettled`, which reclaims lapsed claims first);
   - a final export is ready and less than `EXPORT_LIFETIME_DAYS` old;
   - there's no archive row, or only a `failed` one;
   - no purge, delete or consensus edit is running (`dispatch_holds`).

   On success, insert the row as `building`, write `census` from `job_census`, and audit `job.archive.started`.
2. **Copy** the export to `results_key`. Check its size and sha256 against the `job_exports` row.
3. **Build** the search file. Read the job in rack order through `position_analysis_records_job_rack_idx (job_id, rack)`, in keyset pages of a few thousand racks, so no connection is held for the whole read. Stream the members into a multipart upload (the existing `MultipartUpload`; 5 MB parts hold many members) and record each member's offset and length. Insert the blocks at the end, in one transaction.
4. **Verify,** and stop with `failed` if any check fails:
   - the search file's rack count equals `COUNT(DISTINCT rack)` of the job's records, and equals `jobs.racks_analyzed`;
   - for a sample of 2,000 racks (random, plus every rack among them with more than one analysis), the archived lookup is the same JSON as the live `rack_lookup`;
   - the results copy's sha256 matches.

   On failure: delete the `archives/<job_id>/` objects and the block rows. The job is untouched and can be retried.
5. **Switch.** Set the row to `serving`. From this commit on, every read of the job uses the archive, and nothing has been deleted yet. Audit `job.archive.serving`.
6. **Free.** Set the row to `freeing` and delete in keyset batches by rack. Each batch is its own transaction:
   - delete the plies, moves and inference of those racks' records, then the records themselves (explicit deletes in child-to-parent order rather than per-row cascades);
   - delete the job's `opening_rack_progress` rows, in batches by rack;
   - delete its `opening_rack_requests` rows, in batches through `tasks_seed_unique_idx`.

   Save `freed_through` after each batch. Pause between batches (a setting, default 200 ms) to cap I/O. On startup, and at the next archive sweep, a `freeing` row resumes from its cursor, because the deletes are idempotent. A `building` row left by a restart is failed, as `exports::fail_orphaned` does for exports.
7. **Done.** Set `archived` and `completed_at`, and audit `job.archived` with the census.

Plain `VACUUM` (autovacuum) makes the freed space reusable but doesn't shrink the files. See rollout step 6.

### Guards elsewhere

| Path | Change |
|---|---|
| Allocation and activation (`admin.rs`) | Refuse an archived job, or one being archived |
| Consensus edit | Refuse; it restates racks from `opening_rack_progress` |
| New export | Refuse; the archive is the download |
| Purge | Refuse while `building`, `serving` or `freeing`. When `archived` or `failed`, allow it, delete the archive rows and remove the `archives/<job_id>/` objects after commit (as `exports::remove_objects` does), and say so in the confirm dialog |
| Delete job | Same as purge: refused mid-archive; objects removed after commit |
| `job_census` | Add the archive state and sizes |
| `job_results` with no `?rack=` | `410` "archived; download the results" |
| `jobstats::opening_rack_stats` | No change: `MIN(results)` of unsettled rows is NULL either way, and the counters live on `jobs` |
| `scripts/restore-job.sh`, `restore-job-check.sh` | Restoring an archived job's rows from a dump also deletes its `job_archives` and `job_archive_blocks` rows. The `archives/` objects can stay. |
| Rollback | An image from before this release doesn't know about archives. After any job is archived, it would show an empty search and allow reactivating the job. Don't roll back past this release after archiving; the RUNBOOK note says so. |

### Infra

- `archives/` gets no expiry rule, so it falls under the existing `expire-noncurrent-versions` rule only.
- Add a replication rule for `archives/` to the DR bucket. Today `aws_s3_bucket_replication_configuration.artifacts` replicates only `leaves/` and `inputs/`. Without the rule, losing the region would lose the only copy of an archived job's results once the 365-day dumps age out.
- The task role already has read, write and delete on the bucket. Check that `s3:GetObject` with a range and `CopyObject` within the bucket need nothing new.

### Admin page and public page

- **Admin job page,** for an opening-rack job: an **Archive** button, enabled only when the preconditions hold, with a tooltip saying which one fails.
  - The confirm dialog shows the census, the estimated space freed, that it can't be undone from the site, and what stays.
  - Progress while building, verifying and freeing.
  - Once archived: the date, a link to the download, and the actions disabled.
- **Public job page:** an "Archived" chip next to the status. The rack lookup and "random rack" UI is unchanged.

## Phases

1. **Migration 0007,** plus `backend/tests/common` `MIGRATIONS` (now 6 entries).
2. **Artifact store:**
   - `get_range(key, offset, len)` (S3 `Range` header; MinIO supports it);
   - `copy(src, dst)`, with a multipart-copy path above 5 GB.
3. **`backend/src/archive.rs`:**
   - the block encoder and decoder;
   - build, verify, switch and free;
   - resume and fail-orphaned on startup;
   - the admin routes `POST /api/admin/jobs/:id/archive` and `GET .../archive` (state and progress).
4. **Read paths:** `rack_lookup`, `rack_samples`, the feed, `job_results_stream`, and the admin export list and download.
5. **Guards:** the table above, plus the restore scripts.
6. **Frontend:** the admin button, dialog and progress; the public chip; the types in `api.ts`.
7. **Infra:** the replication rule for `archives/`.
8. **Docs:** a RUNBOOK section "Archiving a job" covering preconditions, how to watch it, how to undo it from a dump, the rollback note and the VACUUM FULL step; PLAN.md data model.

## Tests

- **Unit:**
  - block round trip; a rack never split across blocks; a lookup at a block's first rack, last rack, and between blocks; a rack before the first block;
  - an empty job refused; a concatenated-gzip file readable as one stream.
- **Integration** (throwaway Postgres and MinIO, per the local verification recipe):
  - archive a small consensus job, some racks with several analyses: before and after, the lookups are identical JSON and `rack-samples` returns analysed racks;
  - every `position_analysis_*`, `opening_rack_progress` and `opening_rack_requests` row of the job is gone, and other jobs' rows are untouched;
  - the download serves the copied bytes (matching sha256);
  - preconditions: running job, open claim, no final export, expired export, already archived;
  - guards: activation, consensus edit and export refused; purge and delete remove the objects;
  - a crash mid-freeing resumes from the cursor; a failure during verify leaves the job untouched and retryable.
- **e2e:** the admin archives a seeded job; the public page's lookup still answers.

## Rollout

| Step | Who | What |
|---|---|---|
| 1 | Claude | Build phases 1–8 on a branch and open a PR with tests green locally (cargo `-j 2`; no `cargo fmt`) |
| 2 | You | Review and merge; run `scripts/deploy.sh` |
| 3 | Claude | Apply the infra change (replication rule) with your OK; it's a plain S3 change and needs no downtime |
| 4 | You or Claude | Archive `fa99891d` from its admin page, **before 2027-01-01**. Building reads the whole job once, like the export build. Freeing runs in the background, probably for hours; watch `EBSByteBalance%` and ReadLatency |
| 5 | Claude | Check: lookups and random racks on the public page, the download link, row counts of 0 for the job, the audit rows |
| 6 | You approve a short break | `VACUUM FULL` (or `pg_repack`) on the five tables, so the files shrink from about 27 GB to about 2 GB. Only the live rows are rewritten, so it takes minutes, but it locks each table; do it with workers drained. Run it through `scripts/prod-psql.sh`, not `prod-sql.sh`, because VACUUM can't run inside its single transaction |
| 7 | You approve | Set `db_instance_class = "db.t4g.small"` in `infra/prod.tfvars` and apply with `db_apply_immediately=true`. **Expect several minutes of downtime**; RDS calls even dynamic changes "recovery" here (see the 11-17 incident) |
| 8 | Claude | Watch FreeableMemory, `EBSByteBalance%`, ReadLatency and job page times for a day; update memory and `infra` defaults notes |

The allocated RDS storage stays at whatever autoscaling grew it to. RDS can't shrink a volume, and at about $0.115/GB-month it isn't worth rebuilding the instance. The nightly `pg_dump` drops from 27 GB to about 2 GB once step 6 is done. Before step 6 it still reads every page, because a sequential scan reads empty pages too.

## What this doesn't fix

- **A running opening-rack job still lives in Postgres.** Its reissues read the first analyses' top moves, and consensus reads `opening_rack_progress`. NWL23 is 13% done; if it resumes, it grows the database by about 1 GB a day, back to about 25 GB at completion, before it can be archived. `db.t4g.small` is right for "for now", while NWL23 is paused or early. Plan to size back up, or to watch the metrics above, when it runs in earnest.
- **Possible follow-ups, not in this plan:**
  - store only the plies a job needs (the search shows 2 of the 5 kept);
  - archive settled racks of a running job;
  - free `tasks` and `task_claims` behind a contributor snapshot (decision 1).
