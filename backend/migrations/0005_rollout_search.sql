-- 2026-12-05: how a simming player's rollouts choose their plays, and a
-- games or pairs job's static opening (MAGPIE 0.2.0; contract in
-- `rollout_search.rs`).
--
-- MAGPIE main added the rollout finish (-sfinish1/-sfinish2), LAMC (-lamc1
-- and the -lamc* settings) and RLAMC (-rlamc1 and the -rlamc* settings),
-- which `contribute` forced off until birdtest could state them. A simming
-- player now states all three, each search off or on with every setting it
-- reads; a static player none, like every simulation setting. And a games or
-- game-pairs job states -apstaticbag: until the bag holds that many tiles or
-- fewer, both players play the top static-equity play (0 is never).
--
-- Numbered 0005 because 0004 is claimed by PR #38
-- (`0004_drop_consensus_pct.sql`). sqlx applies any migration it has not
-- applied, in version order, so a database that takes this one before 0004
-- takes 0004 when it arrives; the two touch different tables.
--
-- Additive, so the image before it still runs on the schema it leaves, with
-- one thing it can no longer do: create a simming player config, which it
-- would insert without these three and the CHECK below refuses. Everything
-- it reads and every other write is as before.

-- The rollout finish, LAMC and RLAMC: NULL for a static player, set for a
-- simmer. LAMC and RLAMC are JSON objects in the form a task request carries
-- them -- `{"enabled": false}`, or `{"enabled": true, ...}` with every
-- setting -- so a setting MAGPIE adds is a key, not a column.
ALTER TABLE player_configs
    ADD COLUMN sim_finish BOOLEAN,
    ADD COLUMN lamc JSONB,
    ADD COLUMN rlamc JSONB;

-- What every simmer so far has played with: `contribute` forced all three
-- off.
UPDATE player_configs
SET sim_finish = false, lamc = '{"enabled": false}', rlamc = '{"enabled": false}'
WHERE num_plies > 0;

-- A simmer states all three and a static player none, as
-- `player_configs_simulation_settings` holds the other simulation settings.
-- Each search is an object with a boolean `enabled`, nothing else beside it
-- when off; RLAMC on states one level per depth, 1 to 4 (RLAMC_MAX_DEPTH).
-- The settings' own bounds are the server's to check (rollout_search.rs),
-- as the PEG schedule's are.
ALTER TABLE player_configs
    ADD CONSTRAINT player_configs_rollout_search_settings CHECK (
        (num_plies > 0 AND sim_finish IS NOT NULL AND lamc IS NOT NULL AND rlamc IS NOT NULL)
        OR
        (num_plies = 0 AND sim_finish IS NULL AND lamc IS NULL AND rlamc IS NULL)
    ),
    ADD CONSTRAINT player_configs_lamc_shape CHECK (
        lamc IS NULL
        OR lamc = '{"enabled": false}'
        OR (lamc->'enabled' = 'true' AND jsonb_typeof(lamc->'features') = 'array')
    ),
    ADD CONSTRAINT player_configs_rlamc_shape CHECK (
        rlamc IS NULL
        OR rlamc = '{"enabled": false}'
        OR (rlamc->'enabled' = 'true'
            AND jsonb_typeof(rlamc->'depth') = 'number'
            AND (rlamc->>'depth')::numeric BETWEEN 1 AND 4
            AND jsonb_typeof(rlamc->'levels') = 'array'
            AND jsonb_array_length(rlamc->'levels') = (rlamc->>'depth')::numeric)
    );

-- -apstaticbag, per games and game-pairs job: 0 (never) for every job so
-- far, which is what MAGPIE played. Up to 100, the most tiles any bag holds.
ALTER TABLE job_game_config
    ADD COLUMN autoplay_static_bag INT NOT NULL DEFAULT 0
        CONSTRAINT job_game_config_autoplay_static_bag_range
        CHECK (autoplay_static_bag BETWEEN 0 AND 100);
ALTER TABLE job_game_pair_config
    ADD COLUMN autoplay_static_bag INT NOT NULL DEFAULT 0
        CONSTRAINT job_game_pair_config_autoplay_static_bag_range
        CHECK (autoplay_static_bag BETWEEN 0 AND 100);
