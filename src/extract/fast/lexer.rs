//! Shared zero-allocation tokenizer for the fast extractors (TASK 227).
//!
//! The lexer turns source bytes into borrowed tokens: words, numbers, string, raw-string and
//! rune literals, comments, and single-byte punctuation. It never allocates and never visits
//! whitespace twice; line numbers are counted during the scan. Language modules skim these
//! tokens and `Bail` on anything they do not understand with certainty, so the lexer may be
//! lenient where a language module validates (non-ASCII word bytes, number shapes).

/// Token class. Punctuation is always one byte; multi-byte operators arrive as consecutive
/// punctuation tokens for the language skim to recombine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tok {
    Word,
    Number,
    Str,
    RawStr,
    Rune,
    LineComment,
    BlockComment,
    Punct,
}

/// One borrowed token: byte range `[start, end)` in the source and its 1-based start line.
/// `bad` marks an unterminated string, raw string, rune, or block comment; language modules
/// must bail on such a file.
#[derive(Clone, Copy, Debug)]
pub struct Token {
    pub kind: Tok,
    pub start: u32,
    pub end: u32,
    pub line: u32,
    pub bad: bool,
}

pub struct Lexer<'a> {
    src: &'a [u8],
    pos: usize,
    line: u32,
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a [u8]) -> Self {
        Lexer {
            src,
            pos: 0,
            line: 1,
        }
    }
}

fn is_word_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_word_part(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

impl<'a> Iterator for Lexer<'a> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        loop {
            let byte = *self.src.get(self.pos)?;
            match byte {
                b' ' | b'\t' | b'\r' => {
                    self.pos += 1;
                }
                b'\n' => {
                    self.pos += 1;
                    self.line += 1;
                }
                b'/' if self.src.get(self.pos + 1) == Some(&b'/') => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 2;
                    while let Some(&b) = self.src.get(self.pos) {
                        if b == b'\n' {
                            break;
                        }
                        self.pos += 1;
                    }
                    return Some(Token {
                        kind: Tok::LineComment,
                        start: start as u32,
                        end: self.pos as u32,
                        line,
                        bad: false,
                    });
                }
                b'/' if self.src.get(self.pos + 1) == Some(&b'*') => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 2;
                    let mut bad = true;
                    while let Some(&b) = self.src.get(self.pos) {
                        if b == b'\n' {
                            self.line += 1;
                            self.pos += 1;
                        } else if b == b'*' && self.src.get(self.pos + 1) == Some(&b'/') {
                            self.pos += 2;
                            bad = false;
                            break;
                        } else {
                            self.pos += 1;
                        }
                    }
                    return Some(Token {
                        kind: Tok::BlockComment,
                        start: start as u32,
                        end: self.pos as u32,
                        line,
                        bad,
                    });
                }
                b'"' | b'\'' | b'`' => {
                    let (kind, quote) = match byte {
                        b'"' => (Tok::Str, b'"'),
                        b'\'' => (Tok::Rune, b'\''),
                        _ => (Tok::RawStr, b'`'),
                    };
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    let mut bad = true;
                    while let Some(&b) = self.src.get(self.pos) {
                        if kind != Tok::RawStr && b == b'\\' {
                            self.pos += 2;
                        } else if b == quote {
                            self.pos += 1;
                            bad = false;
                            break;
                        } else if b == b'\n' {
                            if kind == Tok::RawStr {
                                self.line += 1;
                                self.pos += 1;
                            } else {
                                break;
                            }
                        } else {
                            self.pos += 1;
                        }
                    }
                    return Some(Token {
                        kind,
                        start: start as u32,
                        end: self.pos as u32,
                        line,
                        bad,
                    });
                }
                _ if is_word_start(byte) => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    while let Some(&b) = self.src.get(self.pos) {
                        if is_word_part(b) {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    return Some(Token {
                        kind: Tok::Word,
                        start: start as u32,
                        end: self.pos as u32,
                        line,
                        bad: false,
                    });
                }
                _ if byte.is_ascii_digit() => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    while let Some(&b) = self.src.get(self.pos) {
                        if b.is_ascii_alphanumeric() || b == b'_' || b == b'.' {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    return Some(Token {
                        kind: Tok::Number,
                        start: start as u32,
                        end: self.pos as u32,
                        line,
                        bad: false,
                    });
                }
                _ => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    return Some(Token {
                        kind: Tok::Punct,
                        start: start as u32,
                        end: self.pos as u32,
                        line,
                        bad: false,
                    });
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn kinds(src: &[u8]) -> Vec<(Tok, u32, bool)> {
        Lexer::new(src)
            .map(|token| (token.kind, token.line, token.bad))
            .collect()
    }

    #[test]
    fn words_strings_comments_and_lines() {
        let src = b"package p // doc\nvar s = \"a\\n\" + `raw`\n/* multi\nline */ x := 'a'\n";
        assert_eq!(
            kinds(src),
            [
                (Tok::Word, 1, false),
                (Tok::Word, 1, false),
                (Tok::LineComment, 1, false),
                (Tok::Word, 2, false),
                (Tok::Word, 2, false),
                (Tok::Punct, 2, false),
                (Tok::Str, 2, false),
                (Tok::Punct, 2, false),
                (Tok::RawStr, 2, false),
                (Tok::BlockComment, 3, false),
                (Tok::Word, 4, false),
                (Tok::Punct, 4, false),
                (Tok::Punct, 4, false),
                (Tok::Rune, 4, false),
            ]
        );
    }

    #[test]
    fn unterminated_literals_are_bad() {
        assert!(Lexer::new(b"\"open").next().is_some_and(|t| t.bad));
        assert!(Lexer::new(b"`open").next().is_some_and(|t| t.bad));
        assert!(Lexer::new(b"/* open").next().is_some_and(|t| t.bad));
        assert!(Lexer::new(b"'a").next().is_some_and(|t| t.bad));
        // A newline ends an interpreted string as bad, not as a longer token.
        let mut lexer = Lexer::new(b"\"a\nb\"");
        assert!(lexer.next().is_some_and(|t| t.bad && t.kind == Tok::Str));
    }

    #[test]
    fn escaped_quote_stays_inside_string() {
        let tokens: Vec<Token> = Lexer::new(b"\"a\\\"b\" c").collect();
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0].kind, Tok::Str);
        assert!(!tokens[0].bad);
    }

    /// Lexer throughput over the real Go corpus (sqlc): run with
    /// `scripts/benchmarks/measure-lexer.sh` or `cargo test --release -- --ignored lexer_throughput`.
    #[test]
    #[ignore = "throughput probe; run through scripts/benchmarks/measure-lexer.sh"]
    fn lexer_throughput() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("research/corpora/sqlc");
        let mut files: Vec<std::path::PathBuf> = Vec::new();
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if entry.file_name() != ".git" {
                        walk(&path, out);
                    }
                } else if path.extension().is_some_and(|ext| ext == "go") {
                    out.push(path);
                }
            }
        }
        walk(&root, &mut files);
        assert!(!files.is_empty(), "no Go files under {}", root.display());
        let mut corpus: Vec<Vec<u8>> = Vec::new();
        let mut bytes = 0usize;
        for path in &files {
            let content = std::fs::read(path).expect("readable corpus file");
            bytes += content.len();
            corpus.push(content);
        }
        let started = std::time::Instant::now();
        let mut tokens = 0usize;
        for _ in 0..3 {
            for content in &corpus {
                tokens += Lexer::new(content).count();
            }
        }
        let elapsed = started.elapsed();
        let mbps = bytes as f64 * 3.0 / elapsed.as_secs_f64() / 1e6;
        eprintln!(
            "lexer: {} files, {} bytes, {} tokens, {:.1} MB/s",
            files.len(),
            bytes,
            tokens,
            mbps
        );
    }
}
