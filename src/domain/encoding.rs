//! Text in UTF-16 with a byte order mark, as Windows tools write it, becomes UTF-8 where a file is
//! read. Every later stage sees one encoding, so lines, hashes and source excerpts agree.

use std::borrow::Cow;

/// The bytes of a file as every reader of the product sees them: UTF-16 text in UTF-8 without its
/// mark, anything else unchanged.
pub fn text_bytes(bytes: Vec<u8>) -> Vec<u8> {
    decode(&bytes, true).map_or(bytes, String::into_bytes)
}

/// [`text_bytes`] of the first bytes of a file; the cut may split a character.
pub fn text_head(head: &[u8]) -> Cow<'_, [u8]> {
    decode(head, false).map_or(Cow::Borrowed(head), |text| Cow::Owned(text.into_bytes()))
}

/// `None` unless the mark is followed by valid UTF-16 without control characters: a binary file
/// that starts with these two bytes, UTF-32 included, stays binary.
fn decode(bytes: &[u8], complete: bool) -> Option<String> {
    let unit: fn([u8; 2]) -> u16 = match bytes {
        [0xFF, 0xFE, _, ..] => u16::from_le_bytes,
        [0xFE, 0xFF, _, ..] => u16::from_be_bytes,
        _ => return None,
    };
    let (pairs, rest) = bytes[2..].as_chunks::<2>();
    if complete && !rest.is_empty() {
        return None;
    }
    let mut text = String::with_capacity(bytes.len() / 2 + bytes.len() / 8);
    let mut units = pairs.iter().map(|&pair| unit(pair)).peekable();
    while let Some(first) = units.next() {
        let ch = match char::from_u32(u32::from(first)) {
            Some(ch) => ch,
            None => match units.peek() {
                Some(&second) => {
                    units.next();
                    char::decode_utf16([first, second]).next()?.ok()?
                }
                None if !complete && first < 0xDC00 => break,
                None => return None,
            },
        };
        if ch.is_control() && !matches!(ch, '\t' | '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}') {
            return None;
        }
        text.push(ch);
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str, unit: fn(u16) -> [u8; 2]) -> Vec<u8> {
        "\u{feff}"
            .encode_utf16()
            .chain(text.encode_utf16())
            .flat_map(unit)
            .collect()
    }

    #[test]
    fn both_byte_orders_become_utf8() {
        let text = "Größe 𝄞\r\n\tend\n";
        for unit in [u16::to_le_bytes, u16::to_be_bytes] {
            let bytes = utf16(text, unit);
            assert_eq!(text_bytes(bytes.clone()), text.as_bytes());
            // Every cut of the head gives the characters that are complete.
            for end in 3..bytes.len() {
                let head = text_head(&bytes[..end]);
                assert!(text.as_bytes().starts_with(&head), "cut at {end}");
            }
        }
    }

    #[test]
    fn other_bytes_stay_as_they_are() {
        let mut odd = utf16("ab", u16::to_le_bytes);
        odd.push(b'c');
        let lone = [&[0xFF, 0xFE][..], &0xD800_u16.to_le_bytes()].concat();
        let swapped = [&[0xFF, 0xFE][..], &[0x00, 0xDC, 0x00, 0xD8]].concat();
        for bytes in [
            b"\xEF\xBB\xBFplain".to_vec(),
            b"\xFF\xFE".to_vec(),
            b"\xFF\xFE\x00\x00a\x00\x00\x00".to_vec(),
            b"\xFF\xFE\x01\x00\x02\x00".to_vec(),
            odd,
            lone,
            swapped,
        ] {
            assert_eq!(text_bytes(bytes.clone()), bytes);
        }
    }
}
