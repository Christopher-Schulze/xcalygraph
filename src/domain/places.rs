//! Where a word stands in a text, with the vectors of `memchr`: the search of the standard library
//! prepares longer for a name in a signature than it then looks.

/// The places of `word` with the text there, like `str::match_indices`.
pub fn places<'t>(text: &'t str, word: &'t str) -> impl Iterator<Item = (usize, &'t str)> {
    memchr::memmem::find_iter(text.as_bytes(), word.as_bytes())
        // Nothing stands everywhere, also inside of a character.
        .filter(|&at| !word.is_empty() || text.is_char_boundary(at))
        .map(|at| (at, &text[at..at + word.len()]))
}

#[cfg(test)]
mod tests {
    use super::places;

    #[test]
    fn places_are_those_of_the_standard_library() {
        for (text, word) in [
            ("load(int load) loader", "load"),
            ("größe(größe a)", "größe"),
            ("aaaa", "aa"),
            ("", "a"),
            ("abc", "d"),
            ("ä", ""),
        ] {
            let found: Vec<_> = places(text, word).collect();
            let known: Vec<_> = text.match_indices(word).collect();
            assert_eq!(found, known, "{text} {word}");
        }
    }
}
