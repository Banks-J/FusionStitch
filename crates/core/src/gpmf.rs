// SPDX-License-Identifier: GPL-3.0-only
//! GPMF key-length-value parsing, following GoPro's published format:
//! <https://github.com/gopro/gpmf-parser>

use crate::{Error, Result};

const MAX_DEPTH: usize = 8;

#[derive(Debug, Clone)]
pub struct Item<'a> {
    pub key: [u8; 4],
    /// GPMF type character; 0 marks a nested container.
    pub kind: u8,
    pub data: &'a [u8],
    pub children: Vec<Item<'a>>,
}

pub fn parse(data: &[u8]) -> Result<Vec<Item<'_>>> {
    parse_at(data, 0)
}

fn parse_at(data: &[u8], depth: usize) -> Result<Vec<Item<'_>>> {
    if depth > MAX_DEPTH {
        return Err(Error::Gpmf("nested too deeply".into()));
    }
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= data.len() {
        let key: [u8; 4] = data[at..at + 4].try_into().unwrap();
        if key == [0; 4] {
            break; // padding
        }
        let kind = data[at + 4];
        let len = data[at + 5] as usize * u16::from_be_bytes([data[at + 6], data[at + 7]]) as usize;
        let body = at + 8;
        let payload = data.get(body..body + len).ok_or_else(|| {
            Error::Gpmf(format!("{} runs past the end", String::from_utf8_lossy(&key)))
        })?;
        let children = if kind == 0 { parse_at(payload, depth + 1)? } else { Vec::new() };
        out.push(Item { key, kind, data: payload, children });
        at = body + len.next_multiple_of(4);
    }
    Ok(out)
}

impl Item<'_> {
    /// All numbers in the item, widened to `f64`. Empty for non-numeric types.
    pub fn numbers(&self) -> Vec<f64> {
        macro_rules! read {
            ($t:ty) => {
                self.data
                    .chunks_exact(size_of::<$t>())
                    .map(|c| <$t>::from_be_bytes(c.try_into().unwrap()) as f64)
                    .collect()
            };
        }
        match self.kind {
            b'd' => read!(f64),
            b'f' => read!(f32),
            b'l' => read!(i32),
            b'L' => read!(u32),
            b's' => read!(i16),
            b'S' => read!(u16),
            b'b' => read!(i8),
            b'B' => read!(u8),
            b'j' => read!(i64),
            b'J' => read!(u64),
            _ => Vec::new(),
        }
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(self.data).trim_end_matches('\0').to_string()
    }

    pub fn child(&self, key: &[u8; 4]) -> Option<&Self> {
        self.children.iter().find(|c| &c.key == key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_item_is_an_error() {
        assert!(parse(b"POLYd\x08\x00\x04\x00\x00").is_err());
    }

    #[test]
    fn reads_padded_values() {
        let items =
            parse(b"AAAAS\x02\x00\x01\x00\x07\x00\x00BBBBb\x01\x00\x01\xff\x00\x00\x00").unwrap();
        assert_eq!(items[0].numbers(), [7.0]);
        assert_eq!(items[1].numbers(), [-1.0]);
    }
}
