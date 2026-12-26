-- 2026-12-25: PlayChooser players, steered inferences and the three small
-- data tables MAGPIE's strongest player reads (MAGPIE 0.3.0; contract in
-- `play_chooser.rs`).
--
-- MAGPIE's PlayChooser decides for itself how to search each move -- how many
-- plays, how deep, whether to infer, which solver -- from what it may spend on
-- it. Here that is `movegens_per_move`, the same work on any machine. So a
-- player config can now be a third kind beside a simmer and a static player:
-- no plies of its own, but with a win% model, utility weights and an
-- inference margin, which PlayChooser reads, and a budget, which it requires.
--
-- `inference_steer` is a simmer's: whether short simulations sharpen its
-- inferences (-isteer). The tables are a simmer's or a PlayChooser player's:
-- position adjustments (`.pat`), inference temperatures (`_inftemp.csv`) and
-- pre-endgame leave adjustments (`_pegadjust.csv`), each pinned like any file.
--
-- Additive, so the image before it still runs on the schema it leaves: it
-- never reads the new columns, and everything it writes is still allowed (a
-- simmer it creates has a null `inference_steer`, which is off). What it must
-- not do is run a job whose players use any of this, since it would send them
-- without it (RUNBOOK, "Rolling back past 0008").

-- The new roles. Their bytes go to the object store, as a win% model's do;
-- `content` stays for the roles the server itself reads.
ALTER TABLE input_data
    DROP CONSTRAINT input_data_role_check,
    ADD CONSTRAINT input_data_role_check
        CHECK (role IN ('kwg','klv','winpct','letterdist','layout','pat','inftemp','pegadjust'));

ALTER TABLE player_configs
    ADD COLUMN play_chooser    JSONB,
    ADD COLUMN inference_steer JSONB,
    ADD COLUMN pat_id          UUID REFERENCES input_data(id),
    ADD COLUMN inftemp_id      UUID REFERENCES input_data(id),
    ADD COLUMN pegadjust_id    UUID REFERENCES input_data(id);

-- The importer filed every `strategy/*.csv` as a win% model, these two tables
-- with them. One that a player config names as its win% model keeps the role
-- it is used in: nothing here changes what an existing player plays.
UPDATE input_data d
SET role = CASE WHEN d.path LIKE '%\_inftemp.csv' THEN 'inftemp' ELSE 'pegadjust' END
WHERE d.role = 'winpct'
  AND (d.path LIKE '%\_inftemp.csv' OR d.path LIKE '%\_pegadjust.csv')
  AND NOT EXISTS (SELECT 1 FROM player_configs pc WHERE pc.winpct_id = d.id);
-- And in an import staged before this and not yet confirmed.
UPDATE input_data_import_rows
SET role = CASE WHEN path LIKE '%\_inftemp.csv' THEN 'inftemp' ELSE 'pegadjust' END
WHERE role = 'winpct'
  AND (path LIKE '%\_inftemp.csv' OR path LIKE '%\_pegadjust.csv');

-- What every simmer so far has played with: no inference had a temperature,
-- and steering needs one.
UPDATE player_configs SET inference_steer = '{"enabled": false}' WHERE num_plies > 0;

-- The three kinds of player. The first and last arms are the constraint as it
-- was; the middle one is PlayChooser's.
ALTER TABLE player_configs
    DROP CONSTRAINT player_configs_simulation_settings,
    ADD CONSTRAINT player_configs_simulation_settings CHECK (
        (play_chooser IS NULL AND num_plies > 0
            AND winpct_id IS NOT NULL AND max_iterations IS NOT NULL
            AND stopping_pct IS NOT NULL AND use_inference IS NOT NULL
            AND time_limit_secs IS NOT NULL AND min_play_iterations IS NOT NULL
            AND threshold IS NOT NULL AND sampling_rule IS NOT NULL
            AND inference_margin IS NOT NULL AND utility_w_winpct IS NOT NULL
            AND utility_w_spread IS NOT NULL AND utility_spread_scale IS NOT NULL)
        OR
        (play_chooser IS NOT NULL AND num_plies = 0
            AND movegens_per_move IS NOT NULL
            AND winpct_id IS NOT NULL AND inference_margin IS NOT NULL
            AND utility_w_winpct IS NOT NULL AND utility_w_spread IS NOT NULL
            AND utility_spread_scale IS NOT NULL
            AND max_iterations IS NULL AND stopping_pct IS NULL
            AND use_inference IS NULL AND time_limit_secs IS NULL
            AND min_play_iterations IS NULL AND threshold IS NULL
            AND sampling_rule IS NULL
            AND endgame_plies = 0 AND opening_book IS NULL)
        OR
        (play_chooser IS NULL AND num_plies = 0
            AND winpct_id IS NULL AND max_iterations IS NULL
            AND stopping_pct IS NULL AND use_inference IS NULL
            AND time_limit_secs IS NULL AND min_play_iterations IS NULL
            AND threshold IS NULL AND sampling_rule IS NULL
            AND inference_margin IS NULL AND utility_w_winpct IS NULL
            AND utility_w_spread IS NULL AND utility_spread_scale IS NULL)
    ),
    -- An object with the book to use where a contributor has it, or null.
    -- PlayChooser's own switches can join it as keys, without a migration.
    ADD CONSTRAINT player_configs_play_chooser_shape CHECK (
        play_chooser IS NULL
        OR (jsonb_typeof(play_chooser) = 'object'
            AND COALESCE(jsonb_typeof(play_chooser->'book'), '') IN ('string', 'null'))
    ),
    -- A simmer's only, and on only with temperatures to steer by. Its bounds
    -- are the server's to check (play_chooser.rs).
    ADD CONSTRAINT player_configs_inference_steer_shape CHECK (
        inference_steer IS NULL
        OR (num_plies > 0 AND inference_steer = '{"enabled": false}')
        OR (num_plies > 0 AND use_inference AND inftemp_id IS NOT NULL
            AND COALESCE(inference_steer->'enabled' = 'true', false)
            AND COALESCE(jsonb_typeof(inference_steer->'racks'), '') = 'number'
            AND COALESCE(jsonb_typeof(inference_steer->'rollouts'), '') = 'number'
            AND COALESCE(jsonb_typeof(inference_steer->'max_bag'), '') = 'number')
    ),
    -- The tables: nothing reads them for a static player, and temperatures
    -- only for one that infers.
    ADD CONSTRAINT player_configs_data_tables CHECK (
        play_chooser IS NOT NULL
        OR (num_plies > 0 AND (inftemp_id IS NULL OR use_inference))
        OR (pat_id IS NULL AND inftemp_id IS NULL AND pegadjust_id IS NULL)
    );
