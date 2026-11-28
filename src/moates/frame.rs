/// Eight-bit wrapping sum used by every Moates command that carries a checksum.
pub fn checksum(data: &[u8]) -> u8 {
    data.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte))
}

/// Append the checksum of `data` and return the frame.
pub fn with_checksum(mut data: Vec<u8>) -> Vec<u8> {
    let sum = checksum(&data);
    data.push(sum);
    data
}

pub(crate) const OK: u8 = b'O';

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sum_wraps_at_eight_bits() {
        assert_eq!(checksum(&[200, 200]), 144);
    }

    #[test]
    fn vendor_read_checksum_is_0xa1() {
        assert_eq!(checksum(b"NS"), 0xa1);
    }
}
