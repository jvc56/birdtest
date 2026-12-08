//! Opening books (MAGPIE 0.1.6): a player that opens every game with the
//! best play an opening book holds for its rack.
//!
//! MAGPIE-DATA's opening book is what an opening-rack job here found for every
//! full rack, pooled over every analysis of it: `CSW24`'s comes from job
//! `fa99891d` ("CSW24 Opening Racks"). MAGPIE's autoplay plays the book's best
//! play on a game's first turn for a player with `-book1`/`-book2`, instead of
//! generating or simulating, and refuses to start with a book made for another
//! lexicon, letter distribution, board, bingo bonus or variant.
//!
//! A book is too big for the data tarball -- CSW24's is 1.3 GB -- so each is a
//! gzipped `.obk` attached to a MAGPIE-DATA release, which a contributor
//! installs with `./download_data.sh --book` into `data/books/<name>.obk`.
//! A release tag is never rebuilt, and the `.obk`'s digest is pinned beside it
//! in MAGPIE's `download_data.sh` (`OPENING_BOOKS`).
//!
//! A player config pins its book's bytes, like every other file a task loads:
//! [`OpeningBookPin`] is stored on the row at creation, a task's
//! `expected_data` lists it (role `book`, with no `sources`: the server holds
//! no copy and could not serve 1.3 GB per worker), and a worker without those
//! bytes declines the task. Each player of a games or game-pairs request
//! states `opening_book`: the book's name, or null.
//!
//! [`BOOKS`] mirrors MAGPIE's `OPENING_BOOKS`. A book released later is added
//! here; configs made before keep the book they pinned.

use serde::{Deserialize, Serialize};

/// The oldest MAGPIE that plays a book. An older build ignores `opening_book`
/// and refuses the `book` entry of `expected_data` as a file it cannot check,
/// so a job with a book player needs this as its floor.
pub const MIN_MAGPIE_VERSION: crate::version::Version = crate::rollout_search::MIN_MAGPIE_VERSION;

/// The role a book's entry in `expected_data` has.
pub const ROLE: &str = "book";

/// A published opening book, and what it was made for. MAGPIE checks the last
/// five against the game's own data when it loads the book; the server checks
/// them by name when a config or a job is made, so that a job every worker
/// would fail is refused in front of the admin instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Book {
    /// MAGPIE's name for it: `data/books/<name>.obk`, `-obook <name>`.
    pub name: &'static str,
    /// The MAGPIE-DATA release it is attached to.
    pub release: &'static str,
    /// The sha256 of the `.obk` (not of the `.obk.gz` it is downloaded as).
    pub sha256: &'static str,
    pub bytes: i64,
    /// The names, as this server's input data has them, of the lexicon,
    /// letter distribution and board it was made for, and the rules.
    pub lexicon: &'static str,
    pub letter_distribution: &'static str,
    pub layout: &'static str,
    pub bingo_bonus: i32,
    pub variant: &'static str,
}

/// Every published book. From MAGPIE's `download_data.sh`; what each was made
/// for is from the header's settings (the job export it was pooled from).
pub const BOOKS: &[Book] = &[Book {
    name: "CSW24",
    release: "book-CSW24-20261206",
    sha256: "009265ae35d60012bf4b49c956391112b1034dd9234d15044a8ee7cd8916f888",
    // 1,680 header bytes and 3,199,724 records of 408.
    bytes: 1_305_489_072,
    lexicon: "CSW24",
    letter_distribution: "english",
    layout: "standard15",
    bingo_bonus: 50,
    variant: "classic",
}];

/// The book a player config on `lexicon` (its kwg's name) gets.
pub fn for_lexicon(lexicon: &str) -> Option<&'static Book> {
    BOOKS.iter().find(|book| book.lexicon == lexicon)
}

/// A player config's book, as `player_configs.opening_book` stores it: the
/// published book's fields at the config's creation, so the pin needs nothing
/// else to be read, checked or sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpeningBookPin {
    pub name: String,
    pub release: String,
    pub sha256: String,
    pub bytes: i64,
    pub lexicon: String,
    pub letter_distribution: String,
    pub layout: String,
    pub bingo_bonus: i32,
    pub variant: String,
}

impl From<&Book> for OpeningBookPin {
    fn from(book: &Book) -> Self {
        Self {
            name: book.name.into(),
            release: book.release.into(),
            sha256: book.sha256.into(),
            bytes: book.bytes,
            lexicon: book.lexicon.into(),
            letter_distribution: book.letter_distribution.into(),
            layout: book.layout.into(),
            bingo_bonus: book.bingo_bonus,
            variant: book.variant.into(),
        }
    }
}

impl OpeningBookPin {
    /// Where a worker's data directory holds it, for the message a missing
    /// one prints.
    pub fn path(&self) -> String {
        format!("books/{}.obk", self.name)
    }

    /// What about a job does not match what the book was made for, in words,
    /// empty when it all does.
    pub fn mismatches(&self, letter_distribution: &str, layout: &str, bingo_bonus: i32, variant: &str) -> Vec<String> {
        let mut found = Vec::new();
        if letter_distribution != self.letter_distribution {
            found.push(format!("letter distribution {} (the book's is {})", letter_distribution, self.letter_distribution));
        }
        if layout != self.layout {
            found.push(format!("board {} (the book's is {})", layout, self.layout));
        }
        if bingo_bonus != self.bingo_bonus {
            found.push(format!("bingo bonus {} (the book's is {})", bingo_bonus, self.bingo_bonus));
        }
        if variant != self.variant {
            found.push(format!("variant {} (the book's is {})", variant, self.variant));
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// U-BOOK-1: every book is findable by its lexicon, once, with a digest
    /// and size that can be pinned.
    #[test]
    fn every_book_is_one_lexicons() {
        for book in BOOKS {
            assert_eq!(for_lexicon(book.lexicon), Some(book));
            assert_eq!(BOOKS.iter().filter(|b| b.lexicon == book.lexicon).count(), 1);
            assert_eq!(book.sha256.len(), 64);
            assert!(book.sha256.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
            assert!(book.bytes > 0);
        }
        assert_eq!(for_lexicon("NWL23"), None);
    }

    /// U-BOOK-2: a pin names what a job differs in, and nothing when it does
    /// not.
    #[test]
    fn a_pin_names_what_a_job_differs_in() {
        let pin = OpeningBookPin::from(&BOOKS[0]);
        assert_eq!(pin.path(), "books/CSW24.obk");
        assert!(pin.mismatches("english", "standard15", 50, "classic").is_empty());
        let found = pin.mismatches("english", "super21", 35, "wordsmog");
        assert_eq!(found.len(), 3, "{found:?}");
        assert!(found[0].starts_with("board super21"));
    }
}
