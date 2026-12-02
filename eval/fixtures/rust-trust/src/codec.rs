/// Decodes a big-endian u16 using intentional `.unwrap()` panic hazards.
pub fn decode_u16_be(bytes: &[u8]) -> u16 {
    let pair: [u8; 2] = bytes[0..2].try_into().unwrap();
    u16::from_be_bytes(pair)
}

/// Parses an integer port string with intentional `.expect()` hazard.
pub fn parse_port(raw: &str) -> u16 {
    raw.trim().parse::<u16>().expect("valid port")
}
