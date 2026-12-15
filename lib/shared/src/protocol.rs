//! BleRiot packet codec (protocol specification §4–§8).
//!
//! Every packet is [`PACKET_LEN`] bytes: a plaintext four-byte source address, a
//! plaintext version byte, and one XTEA-encrypted eight-byte block that carries
//! TYPE, FLAGS, REG, and VALUE. All operations are allocation-free.

use core::fmt;

/// Fixed on-wire packet size in bytes.
pub const PACKET_LEN: usize = 13;

/// Current plaintext packet format version.
pub const PACKET_VERSION: u8 = 0x01;

/// Packet TYPE (protocol §6.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PacketType {
    /// Hub to node: read the current register value.
    #[default]
    Get,
    /// Node to hub: current value in reply to GET.
    Value,
    /// Hub to node: idempotent absolute register assignment.
    Set,
    /// Node to hub: SET request received; no value.
    Ack,
    /// Any other TYPE byte. A packet decrypted with the wrong key, for
    /// example, has one.
    Unknown(u8),
}

impl From<u8> for PacketType {
    fn from(byte: u8) -> PacketType {
        match byte {
            0x00 => PacketType::Get,
            0x01 => PacketType::Value,
            0x02 => PacketType::Set,
            0x03 => PacketType::Ack,
            other => PacketType::Unknown(other),
        }
    }
}

impl From<PacketType> for u8 {
    fn from(kind: PacketType) -> u8 {
        match kind {
            PacketType::Get => 0x00,
            PacketType::Value => 0x01,
            PacketType::Set => 0x02,
            PacketType::Ack => 0x03,
            PacketType::Unknown(byte) => byte,
        }
    }
}

// FLAGS bit 0 is NULL; bits 1–7 carry GUARD.
const FLAG_NULL: u8 = 0x01;
const GUARD_SHIFT: u8 = 1;
const GUARD_MASK: u8 = 0x7F;

/// Largest reply turnaround guard that FLAGS can encode, in milliseconds.
pub const MAX_GUARD_MILLIS: u8 = GUARD_MASK;

/// Packet FLAGS (protocol §6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    /// VALUE is absent, or SET is a clear assignment.
    pub null: bool,
    /// GUARD: the milliseconds a node waits after it receives a request and
    /// before it transmits its reply. The hub sets it on every GET and SET;
    /// VALUE and ACK echo it as pacing metadata only. Encoding clamps it to
    /// [`MAX_GUARD_MILLIS`].
    pub guard_millis: u8,
}

impl From<u8> for Flags {
    fn from(byte: u8) -> Flags {
        Flags {
            null: byte & FLAG_NULL != 0,
            guard_millis: (byte >> GUARD_SHIFT) & GUARD_MASK,
        }
    }
}

impl From<Flags> for u8 {
    fn from(flags: Flags) -> u8 {
        let null = if flags.null { FLAG_NULL } else { 0 };
        null | (flags.guard_millis.min(MAX_GUARD_MILLIS) << GUARD_SHIFT)
    }
}

/// The decoded fields of one packet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Packet {
    /// Plaintext source address.
    pub src: [u8; 4],
    /// Packet TYPE.
    pub kind: PacketType,
    /// NULL and GUARD flags.
    pub flags: Flags,
    /// Permanent register tag.
    pub reg: u16,
    /// Raw register value.
    pub value: i32,
}

/// Decoding failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// The input is shorter than [`PACKET_LEN`].
    ShortPacket,
    /// The plaintext version byte is not [`PACKET_VERSION`].
    UnsupportedVersion,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DecodeError::ShortPacket => "short packet",
            DecodeError::UnsupportedVersion => "unsupported packet version",
        })
    }
}

impl core::error::Error for DecodeError {}

/// Encrypts and decrypts packets with XTEA and one node's shared key.
///
/// Create one codec per node key and reuse it for all packets.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Codec {
    key: [u32; 4],
}

impl fmt::Debug for Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The key is secret.
        f.write_str("Codec { .. }")
    }
}

impl Codec {
    /// Creates a codec for a 16-byte key, read as four little-endian words.
    pub const fn new(key: [u8; 16]) -> Codec {
        let mut words = [0u32; 4];
        let mut i = 0;
        while i < 4 {
            words[i] =
                u32::from_le_bytes([key[i * 4], key[i * 4 + 1], key[i * 4 + 2], key[i * 4 + 3]]);
            i += 1;
        }
        Codec { key: words }
    }

    /// Encodes `packet` into its wire form.
    pub fn encode(&self, packet: &Packet) -> [u8; PACKET_LEN] {
        let mut wire = [0u8; PACKET_LEN];
        wire[0..4].copy_from_slice(&packet.src);
        wire[4] = PACKET_VERSION;
        let mut v0 = u32::from(u8::from(packet.kind))
            | (u32::from(u8::from(packet.flags)) << 8)
            | (u32::from(packet.reg) << 16);
        let mut v1 = packet.value as u32;
        xtea_encrypt(&mut v0, &mut v1, &self.key);
        wire[5..9].copy_from_slice(&v0.to_le_bytes());
        wire[9..13].copy_from_slice(&v1.to_le_bytes());
        wire
    }

    /// Decrypts and parses a packet. Bytes after [`PACKET_LEN`] are ignored.
    pub fn decode(&self, raw: &[u8]) -> Result<Packet, DecodeError> {
        if raw.len() < PACKET_LEN {
            return Err(DecodeError::ShortPacket);
        }
        if raw[4] != PACKET_VERSION {
            return Err(DecodeError::UnsupportedVersion);
        }
        let mut src = [0u8; 4];
        src.copy_from_slice(&raw[0..4]);
        let mut v0 = u32::from_le_bytes([raw[5], raw[6], raw[7], raw[8]]);
        let mut v1 = u32::from_le_bytes([raw[9], raw[10], raw[11], raw[12]]);
        xtea_decrypt(&mut v0, &mut v1, &self.key);
        Ok(Packet {
            src,
            kind: PacketType::from(v0 as u8),
            flags: Flags::from((v0 >> 8) as u8),
            reg: (v0 >> 16) as u16,
            value: v1 as i32,
        })
    }
}

const XTEA_DELTA: u32 = 0x9E37_79B9;

fn xtea_encrypt(v0: &mut u32, v1: &mut u32, key: &[u32; 4]) {
    let mut sum: u32 = 0;
    for _ in 0..32 {
        *v0 = v0.wrapping_add(
            ((*v1 << 4 ^ *v1 >> 5).wrapping_add(*v1)) ^ sum.wrapping_add(key[(sum & 3) as usize]),
        );
        sum = sum.wrapping_add(XTEA_DELTA);
        *v1 = v1.wrapping_add(
            ((*v0 << 4 ^ *v0 >> 5).wrapping_add(*v0))
                ^ sum.wrapping_add(key[((sum >> 11) & 3) as usize]),
        );
    }
}

fn xtea_decrypt(v0: &mut u32, v1: &mut u32, key: &[u32; 4]) {
    let mut sum: u32 = XTEA_DELTA.wrapping_mul(32);
    for _ in 0..32 {
        *v1 = v1.wrapping_sub(
            ((*v0 << 4 ^ *v0 >> 5).wrapping_add(*v0))
                ^ sum.wrapping_add(key[((sum >> 11) & 3) as usize]),
        );
        sum = sum.wrapping_sub(XTEA_DELTA);
        *v0 = v0.wrapping_sub(
            ((*v1 << 4 ^ *v1 >> 5).wrapping_add(*v1)) ^ sum.wrapping_add(key[(sum & 3) as usize]),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KEY: [u8; 16] = [
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
        0x10,
    ];
    const TEST_SRC: [u8; 4] = [0xaa, 0xbb, 0xcc, 0xdd];

    fn packet(kind: PacketType, flags: u8, reg: u16, value: i32) -> Packet {
        Packet {
            src: TEST_SRC,
            kind,
            flags: Flags::from(flags),
            reg,
            value,
        }
    }

    #[test]
    fn wire_constants() {
        assert_eq!((PACKET_LEN, PACKET_VERSION, FLAG_NULL), (13, 0x01, 0x01));
        let kinds = [
            PacketType::Get,
            PacketType::Value,
            PacketType::Set,
            PacketType::Ack,
        ];
        assert_eq!(kinds.map(u8::from), [0, 1, 2, 3]);
        assert_eq!(XTEA_DELTA.wrapping_mul(32), 0xC6EF_3720);
    }

    #[test]
    fn golden_packets() {
        let cases: [(&str, [u8; PACKET_LEN], Packet); 4] = [
            (
                "GET",
                [
                    0xaa, 0xbb, 0xcc, 0xdd, 0x01, 0x12, 0x41, 0x12, 0x3f, 0x43, 0xdc, 0xb4, 0xdf,
                ],
                packet(PacketType::Get, 0x28, 0x1234, 0),
            ),
            (
                "VALUE",
                [
                    0xaa, 0xbb, 0xcc, 0xdd, 0x01, 0xfc, 0x73, 0xd5, 0x36, 0xbe, 0x07, 0x86, 0x11,
                ],
                packet(PacketType::Value, 0x29, 0x1234, -123_456_789),
            ),
            (
                "SET",
                [
                    0xaa, 0xbb, 0xcc, 0xdd, 0x01, 0x09, 0x8e, 0xe7, 0xff, 0xff, 0x75, 0x1c, 0xbd,
                ],
                packet(PacketType::Set, 0x28, 0xbeef, 0x1020_3040),
            ),
            (
                "ACK",
                [
                    0xaa, 0xbb, 0xcc, 0xdd, 0x01, 0x75, 0x98, 0x1d, 0xd6, 0x39, 0x35, 0xcf, 0x91,
                ],
                packet(PacketType::Ack, 0x29, 0xbeef, 0),
            ),
        ];
        let codec = Codec::new(TEST_KEY);
        for (name, wire, decoded) in cases {
            assert_eq!(codec.encode(&decoded), wire, "{name}: encode");
            assert_eq!(codec.decode(&wire), Ok(decoded), "{name}: decode");
        }
    }

    #[test]
    fn round_trip() {
        let cases = [
            packet(PacketType::Get, 0, 0x0001, 0),
            packet(PacketType::Value, 0, 0x0001, 1234),
            packet(PacketType::Value, FLAG_NULL, 0x0005, 0),
            packet(PacketType::Set, 0, 0x0002, 1234),
            packet(PacketType::Set, 0, 0x0003, -5678),
            packet(PacketType::Set, 0, 0xffff, i32::MAX),
            packet(PacketType::Set, 0, 0x0000, i32::MIN),
            packet(PacketType::Ack, 0, 0x0002, 0),
        ];
        let codec = Codec::new(TEST_KEY);
        for case in cases {
            assert_eq!(codec.decode(&codec.encode(&case)), Ok(case));
        }
    }

    #[test]
    fn packet_type_byte() {
        for byte in 0..=u8::MAX {
            assert_eq!(u8::from(PacketType::from(byte)), byte);
        }
        assert_eq!(PacketType::from(4), PacketType::Unknown(4));
    }

    #[test]
    fn flags_byte() {
        for guard_millis in [0, 1, 20, 127] {
            let flags = Flags {
                null: true,
                guard_millis,
            };
            assert_eq!(Flags::from(u8::from(flags)), flags, "guard {guard_millis}");
        }
        let flags = |null, guard_millis| u8::from(Flags { null, guard_millis });
        assert_eq!(flags(false, 200), MAX_GUARD_MILLIS << 1, "clamped guard");
        assert_eq!(flags(true, 0), 0x01);
        assert_eq!(flags(false, 5), 0x0a);
        assert_eq!(flags(true, 255), 0xff);
        assert_eq!(
            Flags::from(0xff),
            Flags {
                null: true,
                guard_millis: MAX_GUARD_MILLIS
            }
        );

        let codec = Codec::new(TEST_KEY);
        let sent = packet(PacketType::Set, flags(true, 20), 0x0007, 42);
        assert_eq!(
            codec.decode(&codec.encode(&sent)).unwrap().flags,
            sent.flags
        );
    }

    #[test]
    fn version_byte_and_plaintext_source() {
        let wire = Codec::new(TEST_KEY).encode(&packet(PacketType::Get, 0, 1, 0));
        assert_eq!(wire[4], PACKET_VERSION);
        assert_eq!(wire[0..4], TEST_SRC);
    }

    #[test]
    fn decode_short_packet() {
        let codec = Codec::new(TEST_KEY);
        for n in 0..PACKET_LEN {
            assert_eq!(
                codec.decode(&[0u8; PACKET_LEN][..n]),
                Err(DecodeError::ShortPacket)
            );
        }
    }

    #[test]
    fn decode_unsupported_version() {
        let codec = Codec::new(TEST_KEY);
        let mut wire = codec.encode(&packet(PacketType::Get, 0, 1, 0));
        wire[4] = 0xff;
        assert_eq!(codec.decode(&wire), Err(DecodeError::UnsupportedVersion));
    }

    #[test]
    fn wrong_key_garbles_block() {
        let mut wrong = [0u8; 16];
        wrong[0] = 0xff;
        let wire = Codec::new(TEST_KEY).encode(&packet(PacketType::Set, 0, 0x0042, 999));
        let decoded = Codec::new(wrong).decode(&wire).unwrap();
        assert!(decoded.kind != PacketType::Set || decoded.reg != 0x0042 || decoded.value != 999);
    }

    #[test]
    fn ciphertext_changes_with_content() {
        let codec = Codec::new(TEST_KEY);
        let first = codec.encode(&packet(PacketType::Set, 0, 1, 100));
        let second = codec.encode(&packet(PacketType::Set, 0, 1, 101));
        assert_ne!(first[5..], second[5..]);
    }

    #[test]
    fn key_words_are_little_endian() {
        let key = [1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0];
        assert_eq!(Codec::new(key).key, [1, 2, 3, 4]);
    }
}
