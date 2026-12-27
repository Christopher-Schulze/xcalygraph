//! One posting as bytes: the distance to the previous node, then how often the token stands in
//! which fields. Few combinations make up nearly all postings (one field, two fields up to
//! twice each, three fields once), and each of them is one byte. The code is a fixed rule, so a
//! list copied from a previous image means the same in the next.

use super::FIELDS;
use crate::infra::store::codec::{DecodeResult, Decoder, Encoder};

/// Announces a combination without a byte of its own; its frequencies follow as a number.
const OTHER: u8 = u8::MAX;
/// Highest frequency with a byte: of a token in one field, and in each of two.
const ALONE: u32 = 7;
const PAIRED: u32 = 2;
/// Bytes of the longest posting: two numbers of up to five bytes and the announcement.
pub(super) const LONGEST: usize = 11;

struct Codes {
    /// Frequencies per code, 4 bits per field.
    packed: [u32; 256],
    /// First code of each set of fields; `OTHER` without one.
    first: [u8; 1 << FIELDS],
}

static CODES: Codes = codes();

const fn codes() -> Codes {
    let mut codes = Codes {
        packed: [0; 256],
        first: [OTHER; 1 << FIELDS],
    };
    let mut next = 0;
    let mut fields = 1_usize;
    while fields < 1 << FIELDS {
        let count = fields.count_ones();
        let highest = match count {
            1 => ALONE,
            2 => PAIRED,
            3 => 1,
            _ => 0,
        };
        if highest > 0 {
            codes.first[fields] = next as u8;
            let low = fields.trailing_zeros();
            let high = usize::BITS - 1 - fields.leading_zeros();
            let mut each = 0;
            let combinations = if count == 2 {
                highest * highest
            } else {
                highest
            };
            while each < combinations {
                codes.packed[next] = match count {
                    1 => (each + 1) << (4 * low),
                    2 => (each / highest + 1) << (4 * low) | (each % highest + 1) << (4 * high),
                    _ => {
                        let middle = (fields & !(1 << low) & !(1 << high)).trailing_zeros();
                        1 << (4 * low) | 1 << (4 * middle) | 1 << (4 * high)
                    }
                };
                next += 1;
                each += 1;
            }
        }
        fields += 1;
    }
    assert!(next <= OTHER as usize);
    codes
}

/// The fields that a token stands in, one bit each.
fn fields_of(packed: u32) -> usize {
    let mut bits = (packed | packed >> 1 | packed >> 2 | packed >> 3) & 0x1111_1111;
    bits = (bits | bits >> 3) & 0x0303_0303;
    bits = (bits | bits >> 6) & 0x000f_000f;
    ((bits | bits >> 12) & 0xff) as usize
}

fn code_of(packed: u32) -> Option<u8> {
    let fields = fields_of(packed);
    let first = CODES.first[fields];
    if first == OTHER {
        return None;
    }
    let at = |field: u32| (packed >> (4 * field)) & 0xf;
    let (low, high) = (
        fields.trailing_zeros(),
        usize::BITS - 1 - fields.leading_zeros(),
    );
    let offset = match fields.count_ones() {
        1 => at(low) - 1,
        2 => (at(low) - 1) * PAIRED + at(high) - 1,
        _ => 0,
    };
    let code = first.checked_add(u8::try_from(offset).ok()?)?;
    (CODES.packed[code as usize] == packed).then_some(code)
}

pub(super) fn encode(encoder: &mut Encoder, distance: u32, packed: u32) {
    encoder.var_u32(distance);
    match code_of(packed) {
        Some(code) => encoder.u8(code),
        None => {
            encoder.u8(OTHER);
            encoder.var_u32(packed);
        }
    }
}

pub(super) fn decode(decoder: &mut Decoder<'_>) -> DecodeResult<(u32, u32)> {
    let distance = decoder.var_u32()?;
    let packed = match decoder.u8()? {
        OTHER => decoder.var_u32()?,
        code => CODES.packed[code as usize],
    };
    Ok((distance, packed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_combination_of_frequencies_returns() -> DecodeResult<()> {
        let mut short = 0;
        // Each field absent, once, twice, seven or fifteen times.
        for combination in 1..5_u32.pow(FIELDS as u32) {
            let packed = (0..FIELDS as u32).fold(0, |packed, field| {
                let times = [0, 1, 2, 7, 15][(combination / 5_u32.pow(field) % 5) as usize];
                packed | times << (4 * field)
            });
            let mut encoder = Encoder::default();
            encode(&mut encoder, 1, packed);
            assert!(encoder.bytes.len() <= LONGEST);
            short += u32::from(encoder.bytes.len() == 2);
            assert_eq!(decode(&mut Decoder::new(&encoder.bytes))?, (1, packed));
        }
        // Of the listed: three of one field, four of two, one of three.
        assert_eq!(short, 8 * 3 + 28 * 4 + 56);
        Ok(())
    }
}
