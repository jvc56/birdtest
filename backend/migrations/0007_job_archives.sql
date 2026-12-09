-- 2026-12-09: archiving a completed opening-rack job (ARCHIVE_PLAN.md;
-- `archive.rs`).
--
-- An archive moves a completed opening-rack job's analyses out of Postgres
-- and keeps the two things the site reads them for: the results download (a
-- copy of the job's final export under `archives/<job>/`, which no lifecycle
-- rule expires) and the rack search (a file sorted by rack under the same
-- prefix, gzip members read by byte range, indexed by the blocks below). Then
-- it deletes the job's `position_analysis_*`, `opening_rack_progress` and
-- `opening_rack_requests` rows. The job row, its counters, its configuration,
-- its tasks and claims and its export rows stay.
--
-- Numbered 0007 because 0004 is claimed by PR #38 (`0004_drop_consensus_pct`),
-- and 0005 and 0006 are taken. sqlx applies any migration it has not applied,
-- in version order; the tables here touch nothing 0004 does.
--
-- Additive. The image before it runs on this schema and never reads these
-- tables, which is the one danger: an archived job, to that image, is a
-- completed job with no analyses. Do not roll back past this release once a
-- job has been archived (RUNBOOK, "Archiving a job").

-- One row per job archived or being archived. The job counts as archived for
-- reads from `serving` on: from then the rack search and the download read the
-- archive, and nothing has been deleted yet.
CREATE TABLE job_archives (
    job_id          UUID PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    -- building: copying the export and writing the search file; nothing is
    --           freed or switched, and a failure leaves the job as it was
    -- serving:  verified; reads use the archive; every row is still present
    -- freeing:  deleting the job's rows in batches, resumable from
    --           `freed_through`
    -- archived: done
    -- failed:   building or verifying failed; the job is untouched, and the
    --           archive may be started again
    state           TEXT NOT NULL
                    CHECK (state IN ('building', 'serving', 'freeing', 'archived', 'failed')),
    -- This attempt's: its objects' keys carry it, and every write its
    -- background task makes is guarded on it, so a build that outlived its
    -- row (reaped by a restart, then started again) can neither switch the
    -- new attempt nor remove its objects.
    attempt         UUID NOT NULL,
    -- The final export it copied. Its row is left alone and expires as any
    -- export does; the copy below is the archive's own.
    export_id       UUID REFERENCES job_exports(id) ON DELETE SET NULL,
    -- `archives/<job>/<attempt>/results.ndjson.gz`: the export, byte for byte.
    results_key       TEXT,
    results_bytes     BIGINT,
    results_sha256    TEXT,
    results_row_count BIGINT,
    -- `archives/<job>/<attempt>/search.ndjson.gz`: every analysed rack's lookup, in
    -- rack order, as concatenated gzip members (one per block).
    search_key      TEXT,
    search_bytes    BIGINT,
    search_sha256   TEXT,
    search_racks    BIGINT,
    search_blocks   INT,
    -- What the job held when the archive started (`job_census`): what is
    -- being freed, for the audit and for a restore.
    census          TEXT,
    -- The last rack whose analyses and standing are deleted, in the
    -- database's order: the keyset cursor a resumed free starts after. NULL
    -- until the first batch commits.
    freed_through   TEXT,
    error           TEXT,
    requested_by    UUID REFERENCES users(id) ON DELETE SET NULL,
    requested_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    serving_at      TIMESTAMPTZ,
    completed_at    TIMESTAMPTZ,
    -- Every state past building has both objects.
    CONSTRAINT job_archives_objects CHECK (
        state IN ('building', 'failed')
        OR (results_key IS NOT NULL AND search_key IS NOT NULL AND search_blocks IS NOT NULL)
    )
);

-- The search file's blocks: each a gzip member of whole racks, the first of
-- them, and where it sits in the file. A search is the block whose first rack
-- is the greatest at or before the rack sought (the unique index below, read
-- backwards), then one ranged GET of it. `block` numbers them from 0 in file
-- order, so a random rack is a random block below `search_blocks`.
CREATE TABLE job_archive_blocks (
    job_id       UUID NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    block        INT  NOT NULL CHECK (block >= 0),
    -- As the job's records spell it (`RackIndex::spelling`).
    first_rack   TEXT NOT NULL,
    byte_offset  BIGINT NOT NULL CHECK (byte_offset >= 0),
    byte_length  INT  NOT NULL CHECK (byte_length > 0),
    PRIMARY KEY (job_id, block)
);
CREATE UNIQUE INDEX job_archive_blocks_rack_idx ON job_archive_blocks (job_id, first_rack);
