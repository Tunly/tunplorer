//! Parsing of raw MFT file records, which hold every hard link of a file.

const TYPE_STANDARD_INFORMATION: u32 = 0x10;
const TYPE_ATTRIBUTE_LIST: u32 = 0x20;
const TYPE_FILE_NAME: u32 = 0x30;
const TYPE_DATA: u32 = 0x80;
const TYPE_END: u32 = u32::MAX;
const FLAG_DIRECTORY: u16 = 2;
/// Name space of 8.3 aliases such as `PROGRA~1`.
const NAMESPACE_DOS: u8 = 2;
/// Compressed or with gaps: takes less room than its length.
const SAVES_ROOM: u16 = 0x8001;
const ATTRIBUTE_HIDDEN: u32 = 2;
/// Seconds between 1601, where file times start, and 1970.
const EPOCH: u64 = 11_644_473_600;

#[derive(Debug, Default, PartialEq)]
pub struct FileRecord {
    /// Set if this record only continues another one.
    pub base: Option<u32>,
    pub is_dir: bool,
    /// Files with the same number have the same permissions. 0 if unknown.
    pub rights: u32,
    /// Last change in seconds since 1970, 0 if unknown.
    pub modified: u32,
    pub hidden: bool,
    /// `None` for folders, and if another record holds it.
    pub size: Option<u64>,
    /// Room taken on the drive by all contents that this record tells about,
    /// 0 for those that fit into the record itself.
    pub on_disk: u64,
    /// Other records tell about the rest.
    pub in_parts: bool,
}

fn field<const N: usize>(data: &[u8], at: usize) -> Option<[u8; N]> {
    data.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    field(data, at).map(u16::from_le_bytes)
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    field(data, at).map(u32::from_le_bytes)
}

fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    field(data, at).map(u64::from_le_bytes)
}

fn unix_seconds(file_time: u64) -> u32 {
    let seconds = (file_time / 10_000_000).saturating_sub(EPOCH);
    seconds.try_into().unwrap_or(u32::MAX)
}

/// The low 48 bits of a file reference are the MFT record number, the rest a
/// reuse counter. NTFS allows at most 2^32 - 1 files, so 32 bits are enough.
pub fn record_number(reference: u64) -> Option<u32> {
    u32::try_from(reference & 0xFFFF_FFFF_FFFF)
        .ok()
        .filter(|&r| r != u32::MAX)
}

pub fn decode_name(utf16: &[u8]) -> impl Iterator<Item = char> {
    let units = utf16.as_chunks().0.iter().map(|&b| u16::from_le_bytes(b));
    char::decode_utf16(units).map(|c| c.unwrap_or('\u{FFFD}'))
}

/// Reads one record and calls `f` with parent record and UTF-16 name bytes for
/// every link, leaving out 8.3 aliases. `None` if it is not a file record.
pub fn parse(data: &[u8], mut f: impl FnMut(u32, &[u8])) -> Option<FileRecord> {
    if !data.starts_with(b"FILE") {
        return None;
    }
    let base = u64_at(data, 32)?;
    let mut record = FileRecord {
        base: if base == 0 {
            None
        } else {
            Some(record_number(base)?)
        },
        is_dir: u16_at(data, 22)? & FLAG_DIRECTORY != 0,
        ..Default::default()
    };
    let _ = each_attribute(data, &mut record, &mut f);
    Some(record)
}

fn each_attribute(
    data: &[u8],
    record: &mut FileRecord,
    f: &mut impl FnMut(u32, &[u8]),
) -> Option<()> {
    let mut at = u16_at(data, 20)? as usize;
    loop {
        let kind = u32_at(data, at)?;
        if kind == TYPE_END {
            return Some(());
        }
        let length = u32_at(data, at + 4)? as usize;
        if length < 16 {
            return None;
        }
        let attribute = data.get(at..at.checked_add(length)?)?;
        if kind == TYPE_STANDARD_INFORMATION && attribute[8] == 0 {
            let value = attribute.get(u16_at(attribute, 20)? as usize..)?;
            record.modified = unix_seconds(u64_at(value, 8)?);
            record.hidden = u32_at(value, 32)? & ATTRIBUTE_HIDDEN != 0;
            // Volumes from before Windows 2000 have a shorter value.
            if u32_at(attribute, 16)? >= 56 {
                record.rights = u32_at(value, 52)?;
            }
        }
        record.in_parts |= kind == TYPE_ATTRIBUTE_LIST;
        // Only the first part of any contents tells the room they take.
        if kind == TYPE_DATA && attribute[8] != 0 && u64_at(attribute, 16)? == 0 {
            // The second number is only there if they differ.
            let saves = u16_at(attribute, 12)? & SAVES_ROOM != 0 && u16_at(attribute, 32)? >= 72;
            let room = u64_at(attribute, if saves { 64 } else { 40 })?;
            record.on_disk = record.on_disk.saturating_add(room);
        }
        // The contents have no name; other streams of the file do.
        if kind == TYPE_DATA && attribute[9] == 0 {
            if attribute[8] == 0 {
                record.size = u32_at(attribute, 16).map(u64::from);
            } else if u64_at(attribute, 16)? == 0 {
                // Only the first part of the contents tells the size.
                record.size = u64_at(attribute, 48);
            }
        }
        // File names are always resident.
        if kind == TYPE_FILE_NAME && attribute[8] == 0 {
            let value = attribute.get(u16_at(attribute, 20)? as usize..)?;
            let characters = *value.get(64)? as usize;
            let name = value.get(66..66 + characters * 2)?;
            let parent = record_number(u64_at(value, 0)?)?;
            if value[65] != NAMESPACE_DOS {
                f(parent, name);
            }
        }
        at += length;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attribute(kind: u32, value: &[u8]) -> Vec<u8> {
        let length = (24 + value.len()).next_multiple_of(8);
        let mut out = vec![0; length];
        out[0..4].copy_from_slice(&kind.to_le_bytes());
        out[4..8].copy_from_slice(&(length as u32).to_le_bytes());
        out[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
        out[20..22].copy_from_slice(&24u16.to_le_bytes());
        out[24..24 + value.len()].copy_from_slice(value);
        out
    }

    fn name(parent: u64, namespace: u8, text: &str) -> Vec<u8> {
        let mut value = vec![0; 66];
        value[0..8].copy_from_slice(&parent.to_le_bytes());
        value[64] = text.encode_utf16().count() as u8;
        value[65] = namespace;
        value.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        attribute(TYPE_FILE_NAME, &value)
    }

    fn record(base: u64, flags: u16, attributes: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0; 56];
        out[0..4].copy_from_slice(b"FILE");
        out[20..22].copy_from_slice(&56u16.to_le_bytes());
        out[22..24].copy_from_slice(&flags.to_le_bytes());
        out[32..40].copy_from_slice(&base.to_le_bytes());
        attributes.iter().for_each(|a| out.extend(a));
        out.extend(TYPE_END.to_le_bytes());
        out
    }

    fn read(data: &[u8]) -> (Option<FileRecord>, Vec<(u32, String)>) {
        let mut names = Vec::new();
        let record = parse(data, |p, n| names.push((p, decode_name(n).collect())));
        (record, names)
    }

    #[test]
    fn reads_all_links_but_no_short_names() {
        let data = record(
            0,
            1,
            &[
                attribute(0x10, &[0; 48]),
                name(0x0003_0000_0000_0007, 2, "LONGNA~1.TXT"),
                name(0x0003_0000_0000_0007, 1, "long name ä.txt"),
                name(9, 3, "B.TXT"),
                attribute(0x80, &[1; 5]),
            ],
        );
        let (record, names) = read(&data);
        assert_eq!(
            record,
            Some(FileRecord {
                base: None,
                size: Some(5),
                ..Default::default()
            })
        );
        assert_eq!(
            names,
            [(7, "long name ä.txt".to_owned()), (9, "B.TXT".to_owned())]
        );
    }

    #[test]
    fn recognises_folders_and_continuations() {
        let mut standard = [0; 72];
        standard[52..56].copy_from_slice(&0x1234u32.to_le_bytes());
        let folder = record(0, 3, &[attribute(0x10, &standard), name(5, 3, "dir")]);
        let folder = read(&folder).0.unwrap();
        assert_eq!((folder.is_dir, folder.rights), (true, 0x1234));
        let (r, names) = read(&record(0x0002_0000_0000_0042, 1, &[name(5, 0, "x")]));
        assert_eq!((r.unwrap().base, names.len()), (Some(0x42), 1));
    }

    #[test]
    fn reads_date_size_and_hidden() {
        let mut standard = [0; 72];
        let time = (EPOCH + 1_700_000_000) * 10_000_000 + 9_999_999;
        standard[8..16].copy_from_slice(&time.to_le_bytes());
        standard[32] = 0x22;
        let contents = |first: u64, size: u64| {
            let mut out = vec![0; 72];
            out[0..4].copy_from_slice(&TYPE_DATA.to_le_bytes());
            out[4..8].copy_from_slice(&72u32.to_le_bytes());
            out[8] = 1;
            out[16..24].copy_from_slice(&first.to_le_bytes());
            out[40..48].copy_from_slice(&size.next_multiple_of(4096).to_le_bytes());
            out[48..56].copy_from_slice(&size.to_le_bytes());
            out
        };
        let mut stream = attribute(TYPE_DATA, &[1; 3]);
        stream[9] = 4;
        let standard = attribute(0x10, &standard);
        let read = |more: &[Vec<u8>]| {
            let all = [std::slice::from_ref(&standard), more].concat();
            read(&record(0, 1, &all)).0.unwrap()
        };
        let file = read(&[contents(0, 5 << 32), stream.clone()]);
        assert_eq!((file.modified, file.hidden), (1_700_000_000, true));
        assert_eq!(file.size, Some(5 << 32));
        assert_eq!((file.on_disk, file.in_parts), (5 << 32, false));
        // Compressed contents tell the room they really take, and streams with
        // a name take room as well.
        let mut compressed = contents(0, 9000);
        compressed[12] = 1;
        compressed[32] = 72;
        compressed[64..72].copy_from_slice(&4096u64.to_le_bytes());
        let mut named = contents(0, 1);
        named[9] = 4;
        let file = read(&[attribute(TYPE_ATTRIBUTE_LIST, &[0; 8]), compressed, named]);
        assert_eq!(file.size, Some(9000));
        assert_eq!((file.on_disk, file.in_parts), (2 * 4096, true));
        // Later parts of the contents and other streams say nothing.
        assert_eq!(read(&[contents(9, 1), stream]).size, None);
        assert_eq!(unix_seconds(0), 0);
        assert_eq!(unix_seconds(u64::MAX), u32::MAX);
    }

    #[test]
    fn survives_broken_input() {
        let good = record(0, 1, &[name(5, 1, "abc"), name(6, 1, "def")]);
        for cut in 0..good.len() {
            read(&good[..cut]);
        }
        for at in 0..good.len() {
            for value in [0, 0x7F, 0xFF] {
                let mut bad = good.clone();
                bad[at] = value;
                read(&bad);
            }
        }
        assert_eq!(read(&[0; 1024]).0, None);
    }
}
