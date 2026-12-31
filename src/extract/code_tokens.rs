//! The tokens of the file in work without its comments. Several passes read them; they are made
//! once per file and way of reading.

use super::fast::lexer::{Lexer, Tok, Token};
use std::cell::RefCell;
use std::rc::Rc;

/// How the texts and marks of a language are read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Reading {
    /// Java, Groovy, Scala, PHP.
    Plain,
    /// With texts that go over several lines and the expressions in `$"{name}"` as code.
    #[cfg(feature = "lang-csharp")]
    CSharp,
    #[cfg(any(feature = "lang-c", feature = "lang-cpp"))]
    C,
    Dart,
    #[cfg(feature = "lang-kotlin")]
    Kotlin,
    #[cfg(feature = "lang-swift")]
    Swift,
}

type Tokens = Rc<Vec<Token>>;

thread_local! {
    /// Length and hash of the text, how it was read, and its tokens.
    static LAST: RefCell<Option<(usize, u64, Reading, Tokens)>> = const { RefCell::new(None) };
}

pub(super) fn code_tokens(source: &[u8], reading: Reading) -> Tokens {
    let text = (source.len(), xxhash_rust::xxh3::xxh3_64(source));
    let known = LAST.with_borrow(|last| {
        let (length, hash, read, tokens) = last.as_ref()?;
        ((*length, *hash) == text && *read == reading).then(|| Rc::clone(tokens))
    });
    if let Some(tokens) = known {
        return tokens;
    }
    let lexer = match reading {
        Reading::Plain => Lexer::new(source),
        #[cfg(feature = "lang-csharp")]
        Reading::CSharp => Lexer::new_cs(source),
        #[cfg(any(feature = "lang-c", feature = "lang-cpp"))]
        Reading::C => Lexer::new_c(source),
        Reading::Dart => Lexer::new_dart(source),
        #[cfg(feature = "lang-kotlin")]
        Reading::Kotlin => Lexer::new_kt(source),
        #[cfg(feature = "lang-swift")]
        Reading::Swift => Lexer::new_sw(source),
    };
    let tokens: Tokens = Rc::new(
        lexer
            .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
            .collect(),
    );
    LAST.set(Some((text.0, text.1, reading, Rc::clone(&tokens))));
    tokens
}

#[cfg(test)]
mod tests {
    use super::{Reading, code_tokens};
    use std::rc::Rc;

    #[test]
    fn tokens_belong_to_one_text_and_way_of_reading() {
        let mut text = b"a /* b */ c".to_vec();
        let first = code_tokens(&text, Reading::Plain);
        assert_eq!(first.len(), 2);
        assert!(Rc::ptr_eq(&first, &code_tokens(&text, Reading::Plain)));
        assert!(!Rc::ptr_eq(&first, &code_tokens(&text, Reading::Dart)));
        // Another text at the same address with the same length.
        text.copy_from_slice(b"a b c d e f");
        assert_eq!(code_tokens(&text, Reading::Dart).len(), 6);
    }
}
