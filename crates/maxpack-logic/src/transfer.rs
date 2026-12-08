//! Transfer a save to another console (DESIGN.md "Transfer to another console"). The host-testable parts of the
//! Data Transfer protocol MaxPack speaks to pose as the source console. Step 1 is the hex coding of the /dev/ncdt
//! key derivation's values; the console-side ioctl itself is ps5/transfer.c.

/// The /dev/ncdt key derivation takes 32 bytes in (two 16-byte handshake values, client then server) and gives 40
/// bytes out (key1 16, key2 16, nonce1 4, nonce2 4).
pub const DERIVE_INPUT: usize = 32;
pub const DERIVE_OUTPUT: usize = 40;

/// `n` bytes from a hex string of exactly `2*n` digits (either case), or None.
pub fn hex_to_bytes(s: &str, n: usize) -> Option<Vec<u8>> {
    if s.len() != n * 2 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..n).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()).collect()
}

/// Lowercase hex of `b`.
pub fn to_hex(b: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        let _ = write!(s, "{x:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        let bytes: Vec<u8> = (0..DERIVE_INPUT as u8).collect();
        let hex = to_hex(&bytes);
        assert_eq!(hex.len(), DERIVE_INPUT * 2);
        assert_eq!(hex_to_bytes(&hex, DERIVE_INPUT), Some(bytes));
    }

    #[test]
    fn hex_rejects_wrong_length() {
        assert_eq!(hex_to_bytes("00", DERIVE_INPUT), None);
        assert_eq!(hex_to_bytes("", 0), Some(vec![]));
    }

    #[test]
    fn hex_rejects_non_hex() {
        let bad = "zz".to_string() + &"00".repeat(DERIVE_INPUT - 1);
        assert_eq!(hex_to_bytes(&bad, DERIVE_INPUT), None);
    }

    #[test]
    fn to_hex_is_lowercase_and_padded() {
        assert_eq!(to_hex(&[0x0a, 0xff, 0x00]), "0aff00");
    }
}
