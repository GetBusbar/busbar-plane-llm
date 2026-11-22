//! Bounded text held inline: an identity kept past the call that lent it, without an allocation.

use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// Text of at most `N` bytes, held in place.
#[derive(Clone, Copy)]
pub struct Inline<const N: usize> {
    len: usize,
    bytes: [u8; N],
}

impl<const N: usize> Inline<N> {
    /// The text, when it fits.
    pub fn new(text: &str) -> Option<Self> {
        let mut bytes = [0; N];
        bytes
            .get_mut(..text.len())?
            .copy_from_slice(text.as_bytes());
        Some(Self {
            len: text.len(),
            bytes,
        })
    }

    /// The text `fill` writes into the held bytes, answering how many it wrote: refused with
    /// `not_text` when those bytes are not one whole `str`, or with the refusal `fill` answers.
    pub fn filled(
        fill: impl FnOnce(&mut [u8; N]) -> Result<usize, &'static str>,
        not_text: &'static str,
    ) -> Result<Self, &'static str> {
        let mut bytes = [0; N];
        let len = fill(&mut bytes)?;
        std::str::from_utf8(bytes.get(..len).ok_or(not_text)?).map_err(|_| not_text)?;
        Ok(Self { len, bytes })
    }

    /// The text.
    pub fn as_str(&self) -> &str {
        // Only whole `str`s are written in, so the bytes always read back as one.
        std::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }
}

impl<const N: usize> std::ops::Deref for Inline<N> {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl<const N: usize> PartialEq for Inline<N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl<const N: usize> Eq for Inline<N> {}

impl<const N: usize> PartialOrd for Inline<N> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<const N: usize> Ord for Inline<N> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl<const N: usize> PartialEq<str> for Inline<N> {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl<const N: usize> PartialEq<&str> for Inline<N> {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl<const N: usize> fmt::Debug for Inline<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl<const N: usize> Serialize for Inline<N> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de, const N: usize> Deserialize<'de> for Inline<N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Text<const N: usize>;
        impl<const N: usize> de::Visitor<'_> for Text<N> {
            type Value = Inline<N>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "a string of at most {N} bytes")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Inline<N>, E> {
                Inline::new(text).ok_or_else(|| E::invalid_length(text.len(), &self))
            }
        }
        deserializer.deserialize_str(Text::<N>)
    }
}

/// Test fixtures name their text inline.
#[cfg(test)]
impl<const N: usize> From<&str> for Inline<N> {
    fn from(text: &str) -> Self {
        Self::new(text).expect("fixture text fits")
    }
}
