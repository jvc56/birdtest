#!/usr/bin/env bash
#
# Prove scripts/restore-job.sh (RUNBOOK.md §2.2) against a real Postgres: two
# jobs purged and one deleted in one database are copied back from a copy of
# it taken before, through its failure and re-run cases. Run it against the local
# docker compose stack:
#
#   docker compose up -d postgres
#   ./scripts/restore-job-check.sh
#
# or any Postgres 16 container, with PG_EXEC="docker exec -i <container>". It
# runs entirely inside the container, as the ops shell runs the script, and
# works in databases of its own, which it drops afterwards.
#
# The cases:
#   - it refuses to start before the scratch restore has finished, against a
#     scratch copy that is production itself, for a job production has active
#     or completed since, beside an export of the job made since,
#     for a job the scratch copy holds nothing of, and against a copy taken
#     after the purge from a job that went on running;
#   - a deleted job comes back whole: its jobs row (inactive), its config, and
#     the player configs and input data deleted with it, a PlayChooser
#     player's data tables among them;
#   - a copy from before migration 0003 is migrated first, with the very files
#     production ran and no other, so a job, its simming player and its rack
#     standings come back as the migrations made production's, and an archive
#     is undone from it; one with a migration production lacks is refused;
#   - an archive is not undone from a copy of the job unfinished, or of part
#     of it, or with other consensus settings; it is from one with a claim
#     still open that lapsed since, and §2.0 refuses an archived job;
#   - COPYBACK_DUMP_ONLY loads nothing;
#   - a row production holds under a restored row's key with other contents --
#     a generation re-seeded because §2.0 was skipped -- stops it, with that
#     batch not loaded and another job untouched;
#   - after §2.0, the same run finishes what the stopped one began;
#   - a job loaded in several batches comes back row for row, and loading it
#     again changes nothing;
#   - it holds the job's merge lock while it loads;
#   - position analyses come back through their parents' ids, and the
#     BIGSERIAL sequences are moved forward past the restored ids;
#   - an archived opening-rack job is refused without UNARCHIVE=1, and with
#     it from a copy taken after its archive freed it, and with it from an
#     earlier copy comes back row for row -- analyses, standings, requests --
#     still completed, its archive rows gone; purged after being archived, it is
#     not restored from a copy that archive had emptied.
set -Eeuo pipefail

EXEC="${PG_EXEC:-docker compose exec -T postgres}"
PGUSER_="${PGUSER_:-birdtest}"
PROD=restorejob_prod
SCRATCH=restorejob_scratch
LATE=restorejob_late
OLD=restorejob_old
PARTIAL=restorejob_partial
MIGRATIONS_IN=/tmp/restore-job-migrations
HERE="$(cd "$(dirname "$0")" && pwd)"

psql_() { ${EXEC} psql -U "${PGUSER_}" -X -q -v ON_ERROR_STOP=1 "$@"; }
val() { ${EXEC} psql -U "${PGUSER_}" -X -tA -v ON_ERROR_STOP=1 -d "$1" -c "$2"; }

cleanup() {
  local status=$?
  for db in "$PROD" "$SCRATCH" "$LATE" "$OLD" "$PARTIAL"; do
    psql_ -d postgres -c "DROP DATABASE IF EXISTS $db WITH (FORCE)" >/dev/null 2>&1 || true
  done
  ${EXEC} rm -rf $MIGRATIONS_IN /tmp/restore-job-check /tmp/restore-job-check.lock /tmp/restore-job-check.log >/dev/null 2>&1 || true
  if (( status == 0 )); then echo "restore-job check passed"; else echo "restore-job check FAILED" >&2; fi
  exit "$status"
}
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

# Runs restore-job.sh in the container for job $1, with any further
# VAR=value arguments in its environment; prints its output, returns its
# status.
restore() {
  local job=$1; shift
  ${EXEC} env \
    SCRATCH_URL="postgresql:///$SCRATCH?user=$PGUSER_" \
    DATABASE_URL="postgresql:///$PROD?user=$PGUSER_" \
    PG_RESTORE_LOG=/tmp/restore-job-check.log \
    MIGRATIONS_DIR=$MIGRATIONS_IN \
    WORK_DIR=/tmp/restore-job-check FREE_DUMP_DIR= BATCH_BYTES=16000 "$@" \
    bash -s -- "$job" < "$HERE/restore-job.sh" 2>&1
}

TABLES_OF_A_JOB=(tasks task_claims game_results position_analysis_records leave_rack_progress
                 leave_rack_staging leave_generation_progress leave_selection_cursors
                 leave_generation_artifacts)
# Every row of job $2 in database $1, per table, as one digest.
digest() {
  local db=$1 job=$2 out="" table
  for table in "${TABLES_OF_A_JOB[@]}"; do
    out+="$table:$(val "$db" "SELECT count(*) || '/' || coalesce(md5(string_agg(x::text, '|' ORDER BY x::text)), '-')
                             FROM $table x WHERE job_id = '$job'") "
  done
  out+="moves:$(val "$db" "SELECT count(*) || '/' || coalesce(md5(string_agg(m::text, '|' ORDER BY m::text)), '-')
                          FROM position_analysis_moves m JOIN position_analysis_records r ON r.id = m.record_id
                          WHERE r.job_id = '$job'") "
  out+="plies:$(val "$db" "SELECT count(*) || '/' || coalesce(md5(string_agg(p::text, '|' ORDER BY p::text)), '-')
                          FROM position_analysis_plies p JOIN position_analysis_moves m ON m.id = p.move_id
                          JOIN position_analysis_records r ON r.id = m.record_id WHERE r.job_id = '$job'") "
  out+="inference:$(val "$db" "SELECT count(*) || '/' || coalesce(md5(string_agg(i::text, '|' ORDER BY i::text)), '-')
                          FROM position_analysis_inference i JOIN position_analysis_records r ON r.id = i.record_id
                          WHERE r.job_id = '$job'")"
  echo "$out"
}

for db in "$PROD" "$SCRATCH" "$LATE" "$OLD" "$PARTIAL"; do
  psql_ -d postgres -c "DROP DATABASE IF EXISTS $db WITH (FORCE)" >/dev/null
done
psql_ -d postgres -c "CREATE DATABASE $PROD" >/dev/null
# The migrations into the container, where the ops shell has them.
copy_migrations() {
  ${EXEC} sh -c "rm -rf $MIGRATIONS_IN && mkdir $MIGRATIONS_IN"
  local file
  for file in "$HERE"/../backend/migrations/*.sql; do
    ${EXEC} sh -c "cat > $MIGRATIONS_IN/$(basename "$file")" < "$file"
  done
}
# Runs the migrations before $2 (all of them without) on database $1 and
# records them as the backend does.
migrate() {
  local db=$1 before=${2:-9999} file name
  { echo "CREATE TABLE _sqlx_migrations (version BIGINT PRIMARY KEY, description TEXT NOT NULL,
            installed_on TIMESTAMPTZ NOT NULL DEFAULT now(), success BOOLEAN NOT NULL,
            checksum BYTEA NOT NULL, execution_time BIGINT NOT NULL);"
    for file in "$HERE"/../backend/migrations/*.sql; do
      name=$(basename "$file")
      if [[ "$name" < "$before" ]]; then
        cat "$file"
        echo "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
              VALUES ($((10#${name%%_*})), 'check', true, decode('$(sha384sum < "$file" | cut -d' ' -f1)', 'hex'), 1);"
      fi
    done
  } | psql_ -d "$db" >/dev/null
}
copy_migrations
migrate "$PROD"

# Four jobs: a games job with 500 tasks (five batches of a hundred), a leave
# job in its tail, a third that is never purged, and a fourth, with a player
# config of its own, that is deleted.
psql_ -d "$PROD" <<'SQL'
BEGIN;
INSERT INTO users (username, email, password_hash, is_admin)
VALUES ('restorer', 'restorer@example.invalid', 'x', true);
INSERT INTO input_data (path, role, name, sha256, bytes, tarball_date, content)
VALUES ('letterdistributions/check.csv', 'letterdist', 'check', repeat('a', 64), 3, '20260101', '\x00ff00'::bytea),
       ('layouts/check.txt', 'layout', 'check', repeat('b', 64), 3, '20260101', '\x010203'::bytea);
INSERT INTO jobs (id, job_type, status, allocation, variant,
                  letterdist_id, layout_id, created_by, bingo_bonus, sim_cutoff)
SELECT j.id::uuid, j.kind::job_type, 'inactive', 0, 'classic',
       (SELECT id FROM input_data WHERE role = 'letterdist'),
       (SELECT id FROM input_data WHERE role = 'layout'),
       (SELECT id FROM users), 50, 0.1
FROM (VALUES ('00000000-0000-0000-0000-00000000000a', 'games'),
             ('00000000-0000-0000-0000-00000000000b', 'leave_generation'),
             ('00000000-0000-0000-0000-00000000000c', 'games')) j(id, kind);
INSERT INTO tasks (job_id, seed, state, accepted_count)
SELECT j::uuid, s, 'completed', 1
FROM unnest(ARRAY['00000000-0000-0000-0000-00000000000a', '00000000-0000-0000-0000-00000000000c']) j,
     generate_series(1, 500) s;
INSERT INTO task_claims (task_id, job_id, claim_token, state, claimed_by_user_id, completed_at)
SELECT t.id, t.job_id, gen_random_uuid(), 'completed', (SELECT id FROM users), now() FROM tasks t;
INSERT INTO game_results (task_claim_id, task_id, job_id, games, wins, losses, ties,
                          p1_score_mean, p1_score_sd, p2_score_mean, p2_score_sd)
SELECT c.id, c.task_id, c.job_id, 10, 6, 4, 0, 412.5, 55.25, 398.0, 61.5 FROM task_claims c;
INSERT INTO position_analysis_records (task_claim_id, task_id, job_id, rack, num_moves, analysis)
SELECT c.id, c.task_id, c.job_id, 'AEINRST', 2, 'sim' FROM task_claims c WHERE c.job_id = '00000000-0000-0000-0000-00000000000a' LIMIT 20;
INSERT INTO position_analysis_moves (record_id, rank, move, score, equity)
SELECT r.id, k, 'H8 RETAINS', 70 + k, 40.5 + k FROM position_analysis_records r, generate_series(1, 3) k;
INSERT INTO position_analysis_plies (move_id, ply, bingo_percentage, average_score)
SELECT m.id, p, 12.5, 30.25 FROM position_analysis_moves m, generate_series(1, 2) p;
INSERT INTO position_analysis_inference (record_id, num_leaves, total_draws, average_equity, leaves)
SELECT r.id, 40, 900, 12.5, '[{"leave": "EIR", "draws": 120, "equity": 18.25}]'::jsonb
FROM position_analysis_records r;
INSERT INTO leave_rack_progress (job_id, generation, rack, occurrence_count)
SELECT '00000000-0000-0000-0000-00000000000b', 1, 'R' || lpad(i::text, 5, '0'), i % 7
FROM generate_series(1, 250) i;
INSERT INTO leave_generation_progress (job_id, generation) VALUES ('00000000-0000-0000-0000-00000000000b', 1);
INSERT INTO leave_selection_cursors (job_id, generation, cursor_rack)
VALUES ('00000000-0000-0000-0000-00000000000b', 1, NULL);
INSERT INTO leave_generation_artifacts (job_id, generation, artifact_key, sha256, builder)
VALUES ('00000000-0000-0000-0000-00000000000b', 0, 'leaves/check/generation-0.klv2', repeat('0', 64), 'klv-1');
INSERT INTO leave_rack_staging (job_id, generation, task_id, racks, counts, equity_sums)
SELECT '00000000-0000-0000-0000-00000000000b', 1, gen_random_uuid(), ARRAY['R00001'], ARRAY[3::bigint], ARRAY[1.5]
FROM generate_series(1, 3);
INSERT INTO input_data (id, path, role, name, sha256, bytes, tarball_date)
VALUES ('00000000-0000-0000-0000-0000000000e1', 'lexica/CHECK.kwg', 'kwg', 'CHECK', repeat('e', 64), 3, '20260101'),
       ('00000000-0000-0000-0000-0000000000e2', 'lexica/CHECK.klv2', 'klv', 'CHECK', repeat('f', 64), 3, '20260101'),
       ('00000000-0000-0000-0000-0000000000e3', 'strategy/winpct_check.csv', 'winpct', 'winpct_check', repeat('3', 64), 3, '20260101'),
       ('00000000-0000-0000-0000-0000000000e4', 'strategy/CHECK.pat', 'pat', 'CHECK', repeat('4', 64), 3, '20260101'),
       ('00000000-0000-0000-0000-0000000000e5', 'strategy/CHECK_inftemp.csv', 'inftemp', 'CHECK_inftemp', repeat('5', 64), 3, '20260101'),
       ('00000000-0000-0000-0000-0000000000e6', 'strategy/CHECK_pegadjust.csv', 'pegadjust', 'CHECK_pegadjust', repeat('6', 64), 3, '20260101');
INSERT INTO player_configs (id, name, recorder_type, sort_strategy, kwg_id, klv_id, num_plies, num_plays,
                            num_plies_recorded, num_plays_recorded, use_wordmap, use_rit, use_wit, movegen_margin, created_by)
VALUES ('00000000-0000-0000-0000-0000000000f1', 'check-static', 'best', 'equity',
        '00000000-0000-0000-0000-0000000000e1', '00000000-0000-0000-0000-0000000000e2', 0, 100, 2, 10,
        false, false, false, 5, (SELECT id FROM users));
INSERT INTO player_configs (id, name, recorder_type, sort_strategy, kwg_id, klv_id, num_plies, num_plays,
                            num_plies_recorded, num_plays_recorded, use_wordmap, use_rit, use_wit, movegen_margin, created_by,
                            play_chooser, movegens_per_move, winpct_id, inference_margin, utility_w_winpct,
                            utility_w_spread, utility_spread_scale, pat_id, inftemp_id, pegadjust_id)
VALUES ('00000000-0000-0000-0000-0000000000f3', 'check-chooser', 'best', 'equity',
        '00000000-0000-0000-0000-0000000000e1', '00000000-0000-0000-0000-0000000000e2', 0, 100, 2, 5,
        false, false, false, 5, (SELECT id FROM users),
        '{"book": null}', 200000, '00000000-0000-0000-0000-0000000000e3', 5, 1, 0.5, 100,
        '00000000-0000-0000-0000-0000000000e4', '00000000-0000-0000-0000-0000000000e5',
        '00000000-0000-0000-0000-0000000000e6');
INSERT INTO jobs (id, job_type, status, allocation, variant,
                  letterdist_id, layout_id, created_by, bingo_bonus, sim_cutoff)
SELECT '00000000-0000-0000-0000-00000000000d', 'games', 'active', 100, 'classic',
       (SELECT id FROM input_data WHERE role = 'letterdist'), (SELECT id FROM input_data WHERE role = 'layout'),
       (SELECT id FROM users), 50, 0.1;
INSERT INTO job_game_config (job_id, player1_config_id, player2_config_id, games_per_batch,
                             test_enabled, min_games, max_games)
VALUES ('00000000-0000-0000-0000-00000000000d', '00000000-0000-0000-0000-0000000000f1',
        '00000000-0000-0000-0000-0000000000f3', 10, true, 100, 1000);
-- A rating pool whose newest run has seen its evidence: a restore must leave it
-- to refit.
INSERT INTO player_configs (id, name, recorder_type, sort_strategy, kwg_id, klv_id, num_plies, num_plays,
                            num_plies_recorded, num_plays_recorded, use_wordmap, use_rit, use_wit, movegen_margin, created_by)
VALUES ('00000000-0000-0000-0000-0000000000f2', 'check-anchor', 'best', 'equity',
        '00000000-0000-0000-0000-0000000000e1', '00000000-0000-0000-0000-0000000000e1', 0, 100, 2, 10,
        false, false, false, 5, (SELECT id FROM users));
INSERT INTO rating_pools (id, name, variant, letterdist_id, layout_id, anchor_player_config_id)
SELECT '00000000-0000-0000-0000-0000000000a1', 'check-pool', 'classic',
       (SELECT id FROM input_data WHERE role = 'letterdist'), (SELECT id FROM input_data WHERE role = 'layout'),
       '00000000-0000-0000-0000-0000000000f2';
INSERT INTO rating_runs (pool_id, trigger, iterations, converged, pairs_used, jobs_used, evidence_games)
VALUES ('00000000-0000-0000-0000-0000000000a1', 'sweep', 10, true, 1, 1, 0);
INSERT INTO tasks (job_id, seed, state, accepted_count)
SELECT '00000000-0000-0000-0000-00000000000d', s, 'completed', 1 FROM generate_series(1, 50) s;
INSERT INTO task_claims (task_id, job_id, claim_token, state, claimed_by_user_id, completed_at)
SELECT t.id, t.job_id, gen_random_uuid(), 'completed', (SELECT id FROM users), now()
FROM tasks t WHERE t.job_id = '00000000-0000-0000-0000-00000000000d';
-- A completed opening-rack job, which production will archive: thirty tasks
-- of one rack each, the rack's analysis, its standing and its request.
INSERT INTO jobs (id, job_type, status, allocation, variant,
                  letterdist_id, layout_id, created_by, bingo_bonus, sim_cutoff, racks_analyzed)
SELECT '00000000-0000-0000-0000-00000000000e', 'opening_rack', 'completed', 0, 'classic',
       (SELECT id FROM input_data WHERE role = 'letterdist'), (SELECT id FROM input_data WHERE role = 'layout'),
       (SELECT id FROM users), 50, 0.1, 30;
INSERT INTO job_opening_rack_config (job_id, player_config_id, total_racks)
VALUES ('00000000-0000-0000-0000-00000000000e', '00000000-0000-0000-0000-0000000000f2', 30);
INSERT INTO tasks (job_id, seed, state, accepted_count)
SELECT '00000000-0000-0000-0000-00000000000e', s, 'completed', 1 FROM generate_series(0, 29) s;
INSERT INTO task_claims (task_id, job_id, claim_token, state, claimed_by_user_id, completed_at)
SELECT t.id, t.job_id, gen_random_uuid(), 'completed', (SELECT id FROM users), now()
FROM tasks t WHERE t.job_id = '00000000-0000-0000-0000-00000000000e';
INSERT INTO opening_rack_requests (task_id, variant, letter_distribution, board_layout, rack_start,
                                   rack_count, player_config_id)
SELECT t.id, 'classic', 'check', 'check', t.seed, 1, '00000000-0000-0000-0000-0000000000f2'
FROM tasks t WHERE t.job_id = '00000000-0000-0000-0000-00000000000e';
INSERT INTO position_analysis_records (task_claim_id, task_id, job_id, rack, num_moves, analysis)
SELECT c.id, c.task_id, c.job_id, 'E' || lpad(t.seed::text, 6, '0'), 2, 'sim'
FROM task_claims c JOIN tasks t ON t.id = c.task_id WHERE c.job_id = '00000000-0000-0000-0000-00000000000e';
INSERT INTO position_analysis_moves (record_id, rank, move, score, equity)
SELECT r.id, k, '8H ZAX', 50 - k, 30.5 - k FROM position_analysis_records r, generate_series(1, 2) k
WHERE r.job_id = '00000000-0000-0000-0000-00000000000e';
INSERT INTO position_analysis_plies (move_id, ply, bingo_percentage, average_score)
SELECT m.id, p, 9.5, 28.75 FROM position_analysis_moves m
JOIN position_analysis_records r ON r.id = m.record_id, generate_series(0, 1) p
WHERE r.job_id = '00000000-0000-0000-0000-00000000000e';
INSERT INTO opening_rack_progress (job_id, rack, results, top_move, top_count, settled, without_consensus)
SELECT job_id, rack, 1, '8H ZAX', 1, true, false FROM position_analysis_records
WHERE job_id = '00000000-0000-0000-0000-00000000000e';
COMMIT;
SQL

GAMES=00000000-0000-0000-0000-00000000000a
LEAVE=00000000-0000-0000-0000-00000000000b
OTHER=00000000-0000-0000-0000-00000000000c
DELETED=00000000-0000-0000-0000-00000000000d
ARCHIVED=00000000-0000-0000-0000-00000000000e
# An archived job's standings and requests, which `digest` does not cover.
standings() {
  val "$1" "SELECT (SELECT count(*) || '/' || md5(string_agg(p::text, '|' ORDER BY p::text))
                    FROM opening_rack_progress p WHERE job_id = '$ARCHIVED')
                || ' ' ||
                (SELECT count(*) || '/' || md5(string_agg(q::text, '|' ORDER BY q::text))
                    FROM opening_rack_requests q JOIN tasks t ON t.id = q.task_id WHERE t.job_id = '$ARCHIVED')"
}
psql_ -d postgres -c "CREATE DATABASE $SCRATCH TEMPLATE $PROD" >/dev/null
want_games=$(digest "$SCRATCH" "$GAMES")
want_leave=$(digest "$SCRATCH" "$LEAVE")
want_other=$(digest "$PROD" "$OTHER")
want_deleted=$(digest "$SCRATCH" "$DELETED")
want_archived="$(digest "$SCRATCH" "$ARCHIVED") $(standings "$SCRATCH")"
want_deleted_job=$(val "$SCRATCH" "SELECT j::text FROM (SELECT id, job_type, letterdist_id, layout_id, created_by FROM jobs WHERE id = '$DELETED') j")

# The purge, for both jobs, and a sequence behind the ids it removed.
psql_ -d "$PROD" <<SQL
BEGIN;
DELETE FROM tasks WHERE job_id IN ('$GAMES', '$LEAVE');
DELETE FROM leave_rack_progress WHERE job_id = '$LEAVE';
DELETE FROM leave_rack_staging WHERE job_id = '$LEAVE';
DELETE FROM leave_generation_progress WHERE job_id = '$LEAVE';
DELETE FROM leave_selection_cursors WHERE job_id = '$LEAVE';
DELETE FROM leave_generation_artifacts WHERE job_id = '$LEAVE';
SELECT setval('leave_rack_staging_id_seq', 1);
SELECT setval('position_analysis_records_id_seq', 1);
SELECT setval('position_analysis_moves_id_seq', 1);
INSERT INTO audit_log (action, target_type, target_id, job_id)
VALUES ('job.purged', 'job', '$GAMES', '$GAMES'), ('job.purged', 'job', '$LEAVE', '$LEAVE'),
       ('job.deleted', 'job', '$DELETED', NULL);
DELETE FROM jobs WHERE id = '$DELETED';
DELETE FROM player_configs WHERE id IN ('00000000-0000-0000-0000-0000000000f1', '00000000-0000-0000-0000-0000000000f3');
DELETE FROM input_data WHERE name = 'CHECK' AND role IN ('klv', 'pat')
                          OR name IN ('winpct_check', 'CHECK_inftemp', 'CHECK_pegadjust');
-- The archive, as archive.rs leaves one: its rows, and the job's analyses,
-- standings and requests freed.
INSERT INTO job_archives (job_id, state, attempt, results_key, search_key, search_blocks, search_racks,
                          census, completed_at)
VALUES ('$ARCHIVED', 'archived', gen_random_uuid(), 'archives/e/results.ndjson.gz',
        'archives/e/search.ndjson.gz', 1, 30,
        'tasks=30 claims=30 game_results=0 leave_records=0 positions=30 rack_standings=30 rack_progress=0 staged_results=0 artifacts=0', now());
INSERT INTO job_archive_blocks (job_id, block, first_rack, byte_offset, byte_length)
VALUES ('$ARCHIVED', 0, 'E000000', 0, 100);
DELETE FROM position_analysis_records WHERE job_id = '$ARCHIVED';
DELETE FROM opening_rack_progress WHERE job_id = '$ARCHIVED';
DELETE FROM opening_rack_requests WHERE task_id IN (SELECT id FROM tasks WHERE job_id = '$ARCHIVED');
COMMIT;
SQL
# A copy taken after the purge: of a job that went on dispatching, and of a
# leave job whose purge wrote its generation-0 artifact back and nothing else.
psql_ -d postgres -c "CREATE DATABASE $LATE TEMPLATE $PROD" >/dev/null
val "$LATE" "INSERT INTO tasks (job_id, seed, state) VALUES ('$GAMES', 9001, 'available')" >/dev/null
val "$LATE" "INSERT INTO leave_generation_artifacts (job_id, generation, artifact_key, sha256, builder)
             VALUES ('$LEAVE', 0, 'leaves/check/generation-0.klv2', repeat('0', 64), 'klv-1')" >/dev/null
empty=$(digest "$PROD" "$GAMES")

echo "-- refuses before the scratch restore has finished"
${EXEC} rm -f /tmp/restore-job-check.log
if out=$(restore "$GAMES"); then fail "ran with no restore log: $out"; fi
[[ "$out" == *"has not finished"* ]] || fail "no reason given: $out"
${EXEC} sh -c 'printf "restoring\npg_restore exit 0\n" > /tmp/restore-job-check.log'

echo "-- refuses production as its scratch copy, an active or since-completed job, and a job it holds nothing of"
if out=$(restore "$GAMES" SCRATCH_URL="postgresql:///$PROD?user=$PGUSER_"); then fail "restored from production: $out"; fi
[[ "$out" == *"SCRATCH_URL is production itself"* ]] || fail "not told why: $out"
val "$PROD" "UPDATE jobs SET status = 'active', allocation = 100 WHERE id = '$GAMES'" >/dev/null
if out=$(restore "$GAMES"); then fail "restored into an active job: $out"; fi
[[ "$out" == *"the job is active in production"* ]] || fail "not told why: $out"
val "$PROD" "UPDATE jobs SET status = 'completed', allocation = 0 WHERE id = '$GAMES'" >/dev/null
if out=$(restore "$GAMES"); then fail "restored into a job completed since the purge: $out"; fi
[[ "$out" == *"is completed in production"* ]] || fail "not told why: $out"
val "$PROD" "UPDATE jobs SET status = 'inactive' WHERE id = '$GAMES'" >/dev/null
val "$PROD" "INSERT INTO job_exports (job_id, state) VALUES ('$GAMES', 'running')" >/dev/null
if out=$(restore "$GAMES"); then fail "restored beside an export made since the purge: $out"; fi
[[ "$out" == *"holds an export of the job"* ]] || fail "not told why: $out"
val "$PROD" "DELETE FROM job_exports WHERE job_id = '$GAMES'" >/dev/null
if out=$(restore 00000000-0000-0000-0000-0000000000ff); then fail "restored nothing and said so: $out"; fi
[[ "$out" == *"holds no job"* ]] || fail "not told why: $out"
for purged in "$GAMES" "$LEAVE"; do
  if out=$(restore "$purged" SCRATCH_URL="postgresql:///$LATE?user=$PGUSER_"); then fail "restored from a copy taken after the purge: $out"; fi
  [[ "$out" == *"it was taken after the mistake"* ]] || fail "not told why: $out"
done

echo "-- dump only loads nothing"
out=$(restore "$GAMES" COPYBACK_DUMP_ONLY=1) || fail "dump only failed: $out"
[[ "$(digest "$PROD" "$GAMES")" == "$empty" ]] || fail "dump only loaded rows"

echo "-- a row re-seeded since the purge stops the run"
val "$PROD" "INSERT INTO leave_rack_progress (job_id, generation, rack, occurrence_count)
             VALUES ('$LEAVE', 1, 'R00100', 0)" >/dev/null
if out=$(restore "$LEAVE"); then fail "loaded over a re-seeded row: $out"; fi
[[ "$out" == *"are not in leave_rack_progress as dumped"* ]] || fail "not told why: $out"
[[ "$(val "$PROD" "SELECT count(*) FROM leave_rack_progress WHERE job_id = '$LEAVE'")" == 1 ]] \
  || fail "the stopped batch was loaded"
[[ "$(digest "$PROD" "$OTHER")" == "$want_other" ]] || fail "another job was touched"

echo "-- after §2.0 the same run finishes, holding the job's merge lock while it loads"
val "$PROD" "DELETE FROM leave_rack_progress WHERE job_id = '$LEAVE'" >/dev/null
# Batches smaller than a line: each is one line, not a line broken in two.
restore "$LEAVE" BATCH_BYTES=20 > /tmp/restore-job-check.out &
running=$!
held=
for _ in $(seq 100); do
  if [[ "$(val "$PROD" "SELECT count(*) FROM leave_rack_progress WHERE job_id = '$LEAVE'")" -gt 0 ]]; then
    held=$(val "$PROD" "SELECT NOT pg_try_advisory_lock(3, hashtext('$LEAVE'))")
    break
  fi
  sleep 0.1
done
wait "$running" || fail "the re-run failed: $(cat /tmp/restore-job-check.out)"
out=$(cat /tmp/restore-job-check.out); rm -f /tmp/restore-job-check.out
[[ "$held" == t ]] || fail "a merge could have run mid-load (held: '$held')"
[[ "$(digest "$PROD" "$LEAVE")" == "$want_leave" ]] || fail "the leave job came back different: $out"

echo "-- five batches come back row for row, and again changes nothing"
out=$(restore "$GAMES") || fail "the restore failed: $out"
[[ "$out" == *"tasks: 500 rows, 500 loaded now"* ]] || fail "unexpected summary: $out"
[[ "$(digest "$PROD" "$GAMES")" == "$want_games" ]] || fail "the games job came back different"
out=$(restore "$GAMES") || fail "running it again failed: $out"
[[ "$out" == *"tasks: 500 rows, 0 loaded now, 500 already there as dumped"* ]] || fail "unexpected re-run: $out"
[[ "$(digest "$PROD" "$GAMES")" == "$want_games" ]] || fail "running it again changed the job"
[[ "$(digest "$PROD" "$OTHER")" == "$want_other" ]] || fail "another job was touched"

echo "-- a deleted job comes back whole, inactive, and a stopped one resumes"
# The first run stops once the jobs row is in: the config is refused.
val "$PROD" "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \$\$
             BEGIN RAISE EXCEPTION 'refused'; END \$\$;
             CREATE TRIGGER refuse BEFORE INSERT ON job_game_config FOR EACH ROW EXECUTE FUNCTION refuse()" >/dev/null
if out=$(restore "$DELETED"); then fail "the refused config did not stop the run: $out"; fi
[[ "$(val "$PROD" "SELECT count(*) FROM jobs WHERE id = '$DELETED'")" == 1 ]] || fail "the jobs row was not in before the stop"
val "$PROD" "DROP TRIGGER refuse ON job_game_config; DROP FUNCTION refuse()" >/dev/null
out=$(restore "$DELETED") || fail "the deleted job's restore failed: $(tail -5 <<<"$out")"
[[ "$(digest "$PROD" "$DELETED")" == "$want_deleted" ]] || fail "the deleted job's rows came back different: $out"
[[ "$(val "$PROD" "SELECT j::text FROM (SELECT id, job_type, letterdist_id, layout_id, created_by FROM jobs WHERE id = '$DELETED') j")" == "$want_deleted_job" ]] \
  || fail "its jobs row came back different"
# Inactive at 0%, as the schema holds an inactive job, whatever share it had.
[[ "$(val "$PROD" "SELECT status || ' ' || allocation FROM jobs WHERE id = '$DELETED'")" == "inactive 0" ]] \
  || fail "it came back dispatching"
[[ "$(val "$PROD" "SELECT count(*) FROM job_game_config c JOIN player_configs p ON p.id = c.player1_config_id
                    JOIN input_data k ON k.id = p.klv_id WHERE c.job_id = '$DELETED'")" == 1 ]] \
  || fail "its config, player config or input data did not come back"
[[ "$(val "$PROD" "SELECT w.name || ' ' || t.name || ' ' || i.name || ' ' || g.name || ' ' || p.play_chooser::text
                    FROM job_game_config c JOIN player_configs p ON p.id = c.player2_config_id
                    JOIN input_data w ON w.id = p.winpct_id JOIN input_data t ON t.id = p.pat_id
                    JOIN input_data i ON i.id = p.inftemp_id JOIN input_data g ON g.id = p.pegadjust_id
                    WHERE c.job_id = '$DELETED'")" == 'winpct_check CHECK CHECK_inftemp CHECK_pegadjust {"book": null}' ]] \
  || fail "its PlayChooser player or that player's data tables did not come back"

echo "-- every rating pool is left to refit on the restored rows"
[[ "$(val "$PROD" "SELECT count(*) FROM rating_runs WHERE evidence_games IS NOT NULL")" == 0 ]] \
  || fail "a pool's newest run still counts its evidence as seen"

echo "-- the sequences are past the restored ids"
for table in leave_rack_staging position_analysis_records position_analysis_moves; do
  [[ "$(val "$PROD" "SELECT last_value >= (SELECT max(id) FROM $table) FROM ${table}_id_seq")" == t ]] \
    || fail "${table}_id_seq is behind its table"
done

echo "-- a copy older than the schema is migrated first: a deleted job comes back as production had it"
psql_ -d postgres -c "CREATE DATABASE $OLD" >/dev/null
migrate "$OLD" 0003
OLDER=00000000-0000-0000-0000-000000000011
OLDER_RACKS=00000000-0000-0000-0000-000000000012
psql_ -d "$OLD" <<SQL
BEGIN;
INSERT INTO input_data (id, path, role, name, sha256, bytes, tarball_date, content)
VALUES ('00000000-0000-0000-0000-000000000021', 'letterdistributions/older.csv', 'letterdist', 'older', repeat('1', 64), 3, '20260101', '\x00ff00'::bytea),
       ('00000000-0000-0000-0000-000000000022', 'layouts/older.txt', 'layout', 'older', repeat('2', 64), 3, '20260101', '\x010203'::bytea);
INSERT INTO input_data (id, path, role, name, sha256, bytes, tarball_date)
VALUES ('00000000-0000-0000-0000-000000000023', 'lexica/OLDER.kwg', 'kwg', 'OLDER', repeat('7', 64), 3, '20260101'),
       ('00000000-0000-0000-0000-000000000024', 'lexica/OLDER.klv2', 'klv', 'OLDER', repeat('8', 64), 3, '20260101'),
       ('00000000-0000-0000-0000-000000000025', 'strategy/winpct_older.csv', 'winpct', 'winpct_older', repeat('9', 64), 3, '20260101');
INSERT INTO player_configs (id, name, recorder_type, sort_strategy, kwg_id, klv_id, winpct_id, num_plies, num_plays,
                            num_plies_recorded, num_plays_recorded, use_wordmap, use_rit, use_wit, movegen_margin,
                            max_iterations, stopping_pct, use_inference, time_limit_secs, min_play_iterations, threshold,
                            sampling_rule, inference_margin, utility_w_winpct, utility_w_spread, utility_spread_scale)
VALUES ('00000000-0000-0000-0000-000000000026', 'older-simmer', 'best', 'equity',
        '00000000-0000-0000-0000-000000000023', '00000000-0000-0000-0000-000000000024',
        '00000000-0000-0000-0000-000000000025', 2, 15, 2, 10, false, false, false, 5,
        1000, 99, false, 0, 50, 'gk16', 'top_two', 5, 1, 0.5, 100);
INSERT INTO jobs (id, job_type, status, allocation, variant, letterdist_id, layout_id, bingo_bonus, sim_cutoff)
SELECT j.id::uuid, j.kind::job_type, 'completed', 0, 'classic', '00000000-0000-0000-0000-000000000021',
       '00000000-0000-0000-0000-000000000022', 50, 0.1
FROM (VALUES ('$OLDER', 'games'), ('$OLDER_RACKS', 'opening_rack')) j(id, kind);
INSERT INTO job_game_config (job_id, player1_config_id, player2_config_id, games_per_batch, test_enabled, min_games, max_games)
VALUES ('$OLDER', '00000000-0000-0000-0000-000000000026', '00000000-0000-0000-0000-000000000026', 10, true, 100, 1000);
INSERT INTO tasks (job_id, seed, state, accepted_count) SELECT '$OLDER', s, 'completed', 1 FROM generate_series(1, 5) s;
INSERT INTO anonymous_workers (uuid) VALUES ('00000000-0000-0000-0000-000000000027');
-- Ids no other job here has: this copy is not one of production, as a real one is.
SELECT setval('position_analysis_records_id_seq', 1000000), setval('position_analysis_moves_id_seq', 1000000);
-- One rack analysed three times, two of them for one move, in a job whose
-- minimum was above the one 0003 set every job's to.
INSERT INTO job_opening_rack_config (job_id, player_config_id, total_racks, min_results_per_rack, max_results_per_rack)
VALUES ('$OLDER_RACKS', '00000000-0000-0000-0000-000000000026', 1, 2, 3);
INSERT INTO tasks (job_id, seed, state, accepted_count) SELECT '$OLDER_RACKS', s, 'completed', 1 FROM generate_series(1, 3) s;
INSERT INTO task_claims (task_id, job_id, claim_token, state, claimed_by_anon_uuid, completed_at)
SELECT id, job_id, gen_random_uuid(), 'completed', '00000000-0000-0000-0000-000000000027', now() FROM tasks WHERE job_id = '$OLDER_RACKS';
INSERT INTO position_analysis_records (task_claim_id, task_id, job_id, rack, num_moves, analysis)
SELECT c.id, c.task_id, c.job_id, 'AEINRST', 1, 'sim' FROM task_claims c WHERE c.job_id = '$OLDER_RACKS';
INSERT INTO position_analysis_moves (record_id, rank, move, score, equity)
SELECT r.id, 1, CASE WHEN t.seed = 3 THEN '8D NASTIER' ELSE '8D RETAINS' END, 66, 66.5
FROM position_analysis_records r JOIN tasks t ON t.id = r.task_id WHERE r.job_id = '$OLDER_RACKS';
INSERT INTO opening_rack_progress (job_id, rack, results, top_move, top_count, settled, without_consensus)
VALUES ('$OLDER_RACKS', 'AEINRST', 3, '8D RETAINS', 2, true, false);
COMMIT;
SQL
val "$PROD" "INSERT INTO anonymous_workers (uuid) VALUES ('00000000-0000-0000-0000-000000000027')" >/dev/null
OLD_URL="postgresql:///$OLD?user=$PGUSER_"
if out=$(restore "$OLDER" SCRATCH_URL="$OLD_URL" MIGRATIONS_DIR=/nowhere); then fail "restored an older copy as it was: $out"; fi
[[ "$out" == *"from before migration 3, and /nowhere does not have it"* ]] || fail "not told why: $out"
${EXEC} sh -c "echo '-- edited' >> $MIGRATIONS_IN/0008_play_chooser.sql"
if out=$(restore "$OLDER" SCRATCH_URL="$OLD_URL"); then fail "ran a migration production did not: $out"; fi
[[ "$out" == *"is not the migration production ran"* ]] || fail "not told why: $out"
[[ "$(val "$OLD" "SELECT max(version) FROM _sqlx_migrations")" == 2 ]] || fail "ran some of the migrations before finding one wrong"
copy_migrations
out=$(restore "$OLDER" SCRATCH_URL="$OLD_URL") || fail "the restore from an older copy failed: $(tail -5 <<<"$out")"
[[ "$out" == *"up to production's schema: 0003_"*"up to production's schema: 0008_"* ]] || fail "not told what it ran: $out"
[[ "$(digest "$PROD" "$OLDER")" == "$(digest "$OLD" "$OLDER")" ]] || fail "the older copy's rows came back different: $out"
off='{"enabled": false}'
[[ "$(val "$PROD" "SELECT count(*) FROM job_game_config c JOIN player_configs p ON p.id = c.player1_config_id
                    WHERE c.job_id = '$OLDER' AND NOT p.sim_finish AND p.lamc = '$off' AND p.rlamc = '$off'
                      AND p.inference_steer = '$off' AND p.pat_id IS NULL")" == 1 ]] \
  || fail "its simming player lacks what the migrations gave every simmer"
out=$(restore "$OLDER" SCRATCH_URL="$OLD_URL") || fail "loading an older copy again failed: $(tail -5 <<<"$out")"
[[ "$out" == *"tasks: 5 rows, 0 loaded now, 5 already there as dumped"* ]] || fail "loading an older copy again changed something: $out"
out=$(restore "$OLDER_RACKS" SCRATCH_URL="$OLD_URL") || fail "the older opening-rack job's restore failed: $(tail -5 <<<"$out")"
older_racks() {
  val "$PROD" "SELECT c.min_results_per_rack || ' ' || p.top_count || '-' || p.runner_up_count
               FROM job_opening_rack_config c JOIN opening_rack_progress p USING (job_id) WHERE job_id = '$OLDER_RACKS'"
}
[[ "$(older_racks)" == "1 2-1" ]] || fail "its standings are not what 0003 made production's: $(older_racks)"

echo "-- an archive is undone from a copy older than archives, but not from one of the job unfinished"
want_racks=$(digest "$OLD" "$OLDER_RACKS")
psql_ -d "$PROD" <<SQL
UPDATE jobs SET status = 'completed' WHERE id = '$OLDER_RACKS';
INSERT INTO job_archives (job_id, state, attempt, results_key, search_key, search_blocks, census)
VALUES ('$OLDER_RACKS', 'archived', gen_random_uuid(), 'a', 'b', 1, 'tasks=3 claims=3 positions=3 rack_standings=1 artifacts=0');
DELETE FROM position_analysis_records WHERE job_id = '$OLDER_RACKS';
DELETE FROM opening_rack_progress WHERE job_id = '$OLDER_RACKS';
SQL
psql_ -d postgres -c "CREATE DATABASE $PARTIAL TEMPLATE $OLD" >/dev/null
psql_ -d "$PARTIAL" -c "UPDATE jobs SET status = 'inactive' WHERE id = '$OLDER_RACKS'" >/dev/null
PARTIAL_URL="postgresql:///$PARTIAL?user=$PGUSER_"
if out=$(restore "$OLDER_RACKS" UNARCHIVE=1 SCRATCH_URL="$PARTIAL_URL"); then fail "unarchived from a copy of the job unfinished: $out"; fi
[[ "$out" == *"is 'inactive' in the scratch copy, not completed"* ]] || fail "not told why: $out"
psql_ -d "$PARTIAL" -c "UPDATE jobs SET status = 'completed' WHERE id = '$OLDER_RACKS'; DELETE FROM tasks WHERE job_id = '$OLDER_RACKS' AND seed = 3" >/dev/null
if out=$(restore "$OLDER_RACKS" UNARCHIVE=1 SCRATCH_URL="$PARTIAL_URL"); then fail "unarchived from a copy of part of the job: $out"; fi
[[ "$out" == *"does not hold all that was archived"* ]] || fail "not told why: $out"
[[ "$(val "$PROD" "SELECT count(*) FROM job_archives WHERE job_id = '$OLDER_RACKS'")" == 1 ]] || fail "a refused run removed the archive"
out=$(restore "$OLDER_RACKS" UNARCHIVE=1 SCRATCH_URL="$OLD_URL") || fail "the unarchive from an older copy failed: $(tail -5 <<<"$out")"
[[ "$out" == *"restored and unarchived"* ]] || fail "unexpected summary: $out"
[[ "$(digest "$PROD" "$OLDER_RACKS")" == "$want_racks" && "$(older_racks)" == "1 2-1" ]] || fail "its rows came back different: $out"

echo "-- a copy with a migration production has not run is refused"
val "$PARTIAL" "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (9999, 'x', true, '\x00', 0)" >/dev/null
if out=$(restore "$OLDER" SCRATCH_URL="$PARTIAL_URL"); then fail "restored from a newer schema: $out"; fi
[[ "$out" == *"has migration 9999, which production has not run"* ]] || fail "not told why: $out"

echo "-- an archived job comes back only with UNARCHIVE=1, from a copy taken before it was freed"
if out=$(restore "$ARCHIVED"); then fail "restored an archived job's rows under its archive: $out"; fi
[[ "$out" == *"is archived in production"* ]] || fail "not told why: $out"
if out=$(restore "$GAMES" UNARCHIVE=1); then fail "unarchived a job with no archive: $out"; fi
[[ "$out" == *"UNARCHIVE=1 is for an archived job"* ]] || fail "not told why: $out"
if out=$(restore "$ARCHIVED" UNARCHIVE=1 SCRATCH_URL="postgresql:///$LATE?user=$PGUSER_"); then
  fail "unarchived from a copy taken after the archive freed the job: $out"
fi
[[ "$out" == *"taken after the archive began freeing"* ]] || fail "not told why: $out"
# A dump from before the job's final export: it holds a dead worker's claim
# open, which the export lapsed in production.
val "$SCRATCH" "WITH t AS (UPDATE tasks SET state = 'claimed', accepted_count = 0, active_claim_count = 1
                           WHERE job_id = '$ARCHIVED' AND seed = 0 RETURNING id)
                UPDATE task_claims c SET state = 'claimed', completed_at = NULL FROM t WHERE c.task_id = t.id" >/dev/null
val "$SCRATCH" "UPDATE job_opening_rack_config SET consensus_pct = 90 WHERE job_id = '$ARCHIVED'" >/dev/null
if out=$(restore "$ARCHIVED" UNARCHIVE=1); then fail "unarchived over other consensus settings: $out"; fi
[[ "$out" == *"not in job_opening_rack_config as dumped"*"Do not run RUNBOOK §2.0"* ]] || fail "not told why: $out"
val "$SCRATCH" "UPDATE job_opening_rack_config SET consensus_pct = 100 WHERE job_id = '$ARCHIVED'" >/dev/null
if out=$(psql_ -d "$PROD" -v job="$ARCHIVED" -f - < "$HERE/ops-sql/clear-job.sql" 2>&1); then fail "cleared an archived job: $out"; fi
[[ "$out" == *"the job is archived, not purged"* ]] || fail "not told why: $out"
out=$(restore "$ARCHIVED" UNARCHIVE=1) || fail "the unarchive failed: $(tail -5 <<<"$out")"
[[ "$out" == *"restored and unarchived"* ]] || fail "unexpected summary: $out"
[[ "$(digest "$PROD" "$ARCHIVED") $(standings "$PROD")" == "$want_archived" ]] \
  || fail "the archived job's rows came back different: $out"
[[ "$(val "$PROD" "SELECT (SELECT count(*) FROM job_archives WHERE job_id = '$ARCHIVED')
                          + (SELECT count(*) FROM job_archive_blocks WHERE job_id = '$ARCHIVED')")" == 0 ]] \
  || fail "its archive rows are still there, so its reads still use the archive"
[[ "$(val "$PROD" "SELECT status || ' ' || racks_analyzed FROM jobs WHERE id = '$ARCHIVED'")" == "completed 30" ]] \
  || fail "the job is not completed with its counters"
[[ "$(val "$PROD" "SELECT count(*) FROM audit_log WHERE job_id = '$ARCHIVED' AND action = 'job.unarchived'")" == 1 ]] \
  || fail "no audit row says it was unarchived"

echo "-- a job purged once archived does not come back from a copy its archive had already emptied"
val "$PROD" "UPDATE jobs SET status = 'inactive' WHERE id = '$ARCHIVED'" >/dev/null
if out=$(restore "$ARCHIVED" SCRATCH_URL="postgresql:///$LATE?user=$PGUSER_"); then fail "restored from a copy without its analyses: $out"; fi
[[ "$out" == *"archive is 'archived' in the scratch copy"* ]] || fail "not told why: $out"
[[ "$(digest "$PROD" "$OTHER")" == "$want_other" ]] || fail "another job was touched"
