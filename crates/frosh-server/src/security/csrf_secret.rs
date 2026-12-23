use crate::security::{constant_time_eq, encode_hex, random_bytes};

const SECRET_BYTES: usize = 16;

/// What a visitor's CSRF cookie holds. A page gets it combined with a random
/// mask, so its text differs in every response: compression would otherwise let
/// a page that echoes input give the secret away by its length (BREACH).
#[derive(Clone, Copy)]
pub(crate) struct CsrfSecret([u8; SECRET_BYTES]);

impl CsrfSecret {
    pub(crate) fn random() -> Self {
        Self(random_bytes())
    }

    /// Reads the plain form. A cookie in any other was not issued here.
    pub(crate) fn from_cookie(value: &str) -> Option<Self> {
        decode_hex(value).map(Self)
    }

    /// Reads a token sent back by a page: a mask and the masked secret, or the
    /// plain form from a page rendered before tokens were masked.
    pub(crate) fn from_token(token: &str) -> Option<Self> {
        if let Some(plain) = Self::from_cookie(token) {
            return Some(plain);
        }
        let (mask, masked) = token.split_at_checked(SECRET_BYTES * 2)?;
        Some(Self(xor(decode_hex(mask)?, decode_hex(masked)?)))
    }

    pub(crate) fn cookie_value(self) -> String {
        encode_hex(&self.0)
    }

    pub(crate) fn masked_token(self) -> String {
        let mask = random_bytes();
        encode_hex(&mask) + &encode_hex(&xor(mask, self.0))
    }

    pub(crate) fn matches(self, other: Self) -> bool {
        constant_time_eq(&self.0, &other.0)
    }
}

fn xor(a: [u8; SECRET_BYTES], b: [u8; SECRET_BYTES]) -> [u8; SECRET_BYTES] {
    std::array::from_fn(|i| a[i] ^ b[i])
}

fn decode_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut bytes = [0; N];
    if text.len() != N * 2 {
        return None;
    }
    for (byte, pair) in bytes.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        *byte = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(bytes)
}
