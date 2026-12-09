-- RUNBOOK.md, "Archiving a job": give the disk back after an archive.
--
--   scripts/prod-psql.sh scripts/ops-sql/vacuum-archived.sql
--
-- An archive's deletes leave the tables' files their old size: autovacuum
-- makes the space reusable, not smaller, and the nightly dump still reads
-- every empty page. VACUUM FULL rewrites each table with only its live rows,
-- so it takes minutes once a large job is gone, and needs free disk the size
-- of what is left. It holds an exclusive lock on the table it is rewriting:
-- every read and write of that table waits. Run it with no opening-rack job
-- active, in a quiet moment.
--
-- No BEGIN: VACUUM cannot run in a transaction, so each statement commits on
-- its own, and a run stopped part way is finished by running it again.
-- lock_timeout makes a table some long query holds fail the run (ON_ERROR_STOP)
-- rather than queue every request behind the vacuum's lock.

\timing on
SET lock_timeout = '30s';

SELECT pg_size_pretty(pg_database_size(current_database())) AS database_before;

VACUUM (FULL, ANALYZE) position_analysis_plies;
VACUUM (FULL, ANALYZE) position_analysis_moves;
VACUUM (FULL, ANALYZE) position_analysis_inference;
VACUUM (FULL, ANALYZE) position_analysis_records;
VACUUM (FULL, ANALYZE) opening_rack_progress;
VACUUM (FULL, ANALYZE) opening_rack_requests;

SELECT pg_size_pretty(pg_database_size(current_database())) AS database_after;
SELECT relname AS "table", pg_size_pretty(pg_total_relation_size(relid)) AS size
  FROM pg_stat_user_tables
 ORDER BY pg_total_relation_size(relid) DESC
 LIMIT 8;
