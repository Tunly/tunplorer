//! Parsing of USN_RECORD_V2, the format of the change journal.

use crate::mft::{decode_name, record_number};

pub const REASON_DATA_OVERWRITE: u32 = 0x0000_0001;
pub const REASON_DATA_EXTEND: u32 = 0x0000_0002;
pub const REASON_DATA_TRUNCATION: u32 = 0x0000_0004;
pub const REASON_FILE_CREATE: u32 = 0x0000_0100;
pub const REASON_FILE_DELETE: u32 = 0x0000_0200;
pub const REASON_SECURITY_CHANGE: u32 = 0x0000_0800;
pub const REASON_RENAME_NEW_NAME: u32 = 0x0000_2000;
pub const REASON_BASIC_INFO_CHANGE: u32 = 0x0000_8000;
pub const REASON_HARD_LINK_CHANGE: u32 = 0x0001_0000;
pub const REASON_CLOSE: u32 = 0x8000_0000;

const ATTRIBUTE_DIRECTORY: u32 = 0x10;
const HEADER: usize = 60;

#[derive(Debug, PartialEq)]
pub struct Record {
    /// Full file reference: record number plus reuse counter.
    pub reference: u64,
    pub record: u32,
    pub parent: u32,
    pub reason: u32,
    pub is_dir: bool,
    pub name: String,
}

fn field<const N: usize>(data: &[u8], at: usize) -> [u8; N] {
    data[at..at + N]
        .try_into()
        .expect("length checked by caller")
}

/// Calls `f` for each record. Stops at the first malformed one.
pub fn parse(mut data: &[u8], mut f: impl FnMut(Record)) {
    while data.len() >= HEADER {
        let length = u32::from_le_bytes(field(data, 0)) as usize;
        if length < HEADER || length > data.len() {
            return;
        }
        let (current, rest) = data.split_at(length);
        data = rest;
        if u16::from_le_bytes(field(current, 4)) != 2 {
            continue;
        }
        let name_length = u16::from_le_bytes(field(current, 56)) as usize;
        let name_offset = u16::from_le_bytes(field(current, 58)) as usize;
        let Some(name) = current.get(name_offset..name_offset + name_length) else {
            return;
        };
        let name = decode_name(name).collect();
        let reference = u64::from_le_bytes(field(current, 8));
        let (Some(record), Some(parent)) = (
            record_number(reference),
            record_number(u64::from_le_bytes(field(current, 16))),
        ) else {
            continue;
        };
        f(Record {
            reference,
            record,
            parent,
            reason: u32::from_le_bytes(field(current, 40)),
            is_dir: u32::from_le_bytes(field(current, 52)) & ATTRIBUTE_DIRECTORY != 0,
            name,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(record: u64, parent: u64, reason: u32, attributes: u32, name: &str) -> Vec<u8> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let length = (HEADER + name.len()).next_multiple_of(8);
        let mut out = vec![0; length];
        out[0..4].copy_from_slice(&(length as u32).to_le_bytes());
        out[4..6].copy_from_slice(&2u16.to_le_bytes());
        out[8..16].copy_from_slice(&record.to_le_bytes());
        out[16..24].copy_from_slice(&parent.to_le_bytes());
        out[40..44].copy_from_slice(&reason.to_le_bytes());
        out[52..56].copy_from_slice(&attributes.to_le_bytes());
        out[56..58].copy_from_slice(&(name.len() as u16).to_le_bytes());
        out[58..60].copy_from_slice(&(HEADER as u16).to_le_bytes());
        out[HEADER..HEADER + name.len()].copy_from_slice(&name);
        out
    }

    fn all(data: &[u8]) -> Vec<Record> {
        let mut out = Vec::new();
        parse(data, |r| out.push(r));
        out
    }

    #[test]
    fn reads_consecutive_records_and_strips_the_sequence_number() {
        let mut data = encode(
            0x0007_0000_0000_0042,
            0x0005_0000_0000_0005,
            0x100,
            0x10,
            "Ordner ä",
        );
        data.extend(encode(0x43, 0x42, 0x200, 0x20, "🎮.txt"));
        let records = all(&data);
        assert_eq!(records.len(), 2);
        assert_eq!((records[0].record, records[0].parent), (0x42, 5));
        assert!(records[0].is_dir && !records[1].is_dir);
        assert_eq!(records[0].name, "Ordner ä");
        assert_eq!(
            (records[1].name.as_str(), records[1].reason),
            ("🎮.txt", 0x200)
        );
    }

    #[test]
    fn survives_broken_input() {
        let good = encode(1, 5, 0, 0, "abc");
        for cut in 0..good.len() {
            assert!(all(&good[..cut]).is_empty());
        }
        let mut zero_length = good.clone();
        zero_length[0..4].fill(0);
        assert!(all(&zero_length).is_empty());
        let mut long_name = good.clone();
        long_name[56..58].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(all(&long_name).is_empty());
    }
}
