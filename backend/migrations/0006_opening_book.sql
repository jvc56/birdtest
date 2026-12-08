-- 2026-12-08: a player that opens each game with an opening book's best play
-- (MAGPIE 0.2.0; contract in `opening_book.rs`).
--
-- MAGPIE main added opening books: the best play for every full rack, from
-- an opening-rack job here, which autoplay plays on a game's first turn for a
-- player with -book1/-book2. A player config pins its book the way it pins
-- every other file: by digest, here, at creation.
--
-- Numbered 0006 after #42's 0005; #38 claims 0004.
--
-- Additive, so the image before it still runs on the schema it leaves: it
-- never reads the column, and the configs it creates have no book.

-- The book a games or game-pairs player opens with, or NULL for none: the
-- published book's name, release, sha256 and size, and the lexicon, letter
-- distribution, board, bingo bonus and variant it was made for, as an object
-- (`OpeningBookPin`). Every config so far has none.
ALTER TABLE player_configs
    ADD COLUMN opening_book JSONB,
    ADD CONSTRAINT player_configs_opening_book_shape CHECK (
        opening_book IS NULL
        OR (jsonb_typeof(opening_book) = 'object'
            AND jsonb_typeof(opening_book->'name') = 'string'
            AND jsonb_typeof(opening_book->'sha256') = 'string'
            AND jsonb_typeof(opening_book->'bytes') = 'number')
    );
