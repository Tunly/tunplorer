//! What goes through the pipe: a length, then that many bytes. Numbers are
//! little-endian, text is UTF-8 with its length in front.
//!
//! There are only a few requests, and all of them only read.

use std::io::{self, Read, Write};

use search_core::engine::{DriveStatus, State};
use search_core::index::Details;
use search_core::query::Hit;

const VERSION: u8 = 2;
const STATUS: u8 = 1;
const SEARCH: u8 = 2;
/// Services from before this request hang up when they get it.
const SIZES: u8 = 3;
/// The same as for `SIZES`.
const MAP: u8 = 4;

pub const MAX_LIMIT: u16 = 1000;
/// Enough for the longest path.
const MAX_REQUEST: usize = 128 * 1024;
const MAX_ANSWER: usize = 128 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub enum Request {
    Status,
    Search {
        query: String,
        limit: u16,
    },
    /// Sizes of the folders lying directly in this one.
    Sizes {
        folder: String,
    },
    /// What takes the most room anywhere below this folder.
    Map {
        folder: String,
    },
}

#[derive(Debug, PartialEq)]
pub enum Answer {
    Status(Vec<DriveStatus>),
    Hits(Hits),
    Sizes(Sizes),
    Map(Map),
    /// For example a filter that does not exist.
    Rejected(String),
}

#[derive(Debug, Default, PartialEq)]
pub struct Hits {
    pub hits: Vec<Hit>,
    pub more: bool,
    /// Some drives are still being read, so hits may be missing.
    pub reading: bool,
}

#[derive(Debug, Default, PartialEq)]
pub struct Sizes {
    /// Names and sizes. Folders the user may not open are left out.
    pub folders: Vec<(String, u64)>,
    /// The drive is still being read, so ask again later.
    pub reading: bool,
}

/// A file or folder on the map.
#[derive(Clone, Debug, PartialEq)]
pub struct MapItem {
    /// Place in the list of the folder it lies in, always before its own.
    /// `None` if it lies directly in the mapped folder.
    pub parent: Option<u32>,
    pub name: String,
    pub is_dir: bool,
    /// Room taken on the drive, with everything in it.
    pub size: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Map {
    /// Room taken by everything, also by what is left out for being small or
    /// because the user may not open its folder.
    pub size: u64,
    /// The largest first.
    pub items: Vec<MapItem>,
    /// The drive is still being read, so ask again later.
    pub reading: bool,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unexpected data in the pipe")
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn bytes(&mut self, length: usize) -> io::Result<&[u8]> {
        let (start, rest) = self.0.split_at_checked(length).ok_or_else(invalid)?;
        self.0 = rest;
        Ok(start)
    }

    fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        self.bytes(N)?.try_into().map_err(|_| invalid())
    }

    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn u32(&mut self) -> io::Result<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> io::Result<u64> {
        self.array().map(u64::from_le_bytes)
    }

    fn bool(&mut self) -> io::Result<bool> {
        Ok(self.u8()? != 0)
    }

    fn text(&mut self) -> io::Result<String> {
        let length = self.u32()? as usize;
        let bytes = self.bytes(length)?.to_vec();
        String::from_utf8(bytes).map_err(|_| invalid())
    }

    fn end(&self) -> io::Result<()> {
        self.0.is_empty().then_some(()).ok_or_else(invalid)
    }
}

fn put_text(out: &mut Vec<u8>, text: &str) {
    out.extend((text.len() as u32).to_le_bytes());
    out.extend(text.as_bytes());
}

impl Request {
    fn encode(&self) -> Vec<u8> {
        let mut out = vec![VERSION];
        match self {
            Self::Status => out.push(STATUS),
            Self::Search { query, limit } => {
                out.push(SEARCH);
                out.extend(limit.to_le_bytes());
                put_text(&mut out, query);
            }
            Self::Sizes { folder } => {
                out.push(SIZES);
                put_text(&mut out, folder);
            }
            Self::Map { folder } => {
                out.push(MAP);
                put_text(&mut out, folder);
            }
        }
        out
    }

    fn decode(data: &[u8]) -> io::Result<Self> {
        let mut data = Reader(data);
        if data.u8()? != VERSION {
            return Err(invalid());
        }
        let request = match data.u8()? {
            STATUS => Self::Status,
            SEARCH => {
                let limit = u16::from_le_bytes(data.array()?);
                let query = data.text()?;
                if limit > MAX_LIMIT {
                    return Err(invalid());
                }
                Self::Search { query, limit }
            }
            SIZES => Self::Sizes {
                folder: data.text()?,
            },
            MAP => Self::Map {
                folder: data.text()?,
            },
            _ => return Err(invalid()),
        };
        data.end()?;
        Ok(request)
    }
}

impl Answer {
    fn encode(&self) -> Vec<u8> {
        let mut out = vec![VERSION];
        match self {
            Self::Rejected(reason) => {
                out.push(0);
                put_text(&mut out, reason);
            }
            Self::Status(drives) => {
                out.push(STATUS);
                out.extend((drives.len() as u32).to_le_bytes());
                for drive in drives {
                    out.extend((drive.letter as u32).to_le_bytes());
                    let (state, reason) = match &drive.state {
                        State::Reading => (0, ""),
                        State::Ready => (1, ""),
                        State::Failed(reason) => (2, reason.as_str()),
                    };
                    out.push(state);
                    put_text(&mut out, reason);
                    out.extend(drive.entries.to_le_bytes());
                    out.extend(drive.index_bytes.to_le_bytes());
                    out.extend(drive.read_ms.to_le_bytes());
                }
            }
            Self::Hits(answer) => {
                out.push(SEARCH);
                out.push(answer.more.into());
                out.push(answer.reading.into());
                out.extend((answer.hits.len() as u32).to_le_bytes());
                for hit in &answer.hits {
                    out.push(hit.is_dir.into());
                    put_text(&mut out, &hit.path);
                    out.extend(hit.details.modified.to_le_bytes());
                    out.extend(hit.details.size.to_le_bytes());
                    out.push(hit.details.hidden.into());
                }
            }
            Self::Sizes(answer) => {
                out.push(SIZES);
                out.push(answer.reading.into());
                out.extend((answer.folders.len() as u32).to_le_bytes());
                for (name, size) in &answer.folders {
                    put_text(&mut out, name);
                    out.extend(size.to_le_bytes());
                }
            }
            Self::Map(map) => {
                out.push(MAP);
                out.push(map.reading.into());
                out.extend(map.size.to_le_bytes());
                out.extend((map.items.len() as u32).to_le_bytes());
                for item in &map.items {
                    out.extend(item.parent.unwrap_or(u32::MAX).to_le_bytes());
                    out.push(item.is_dir.into());
                    out.extend(item.size.to_le_bytes());
                    put_text(&mut out, &item.name);
                }
            }
        }
        out
    }

    fn decode(data: &[u8]) -> io::Result<Self> {
        let mut data = Reader(data);
        if data.u8()? != VERSION {
            return Err(invalid());
        }
        let answer = match data.u8()? {
            0 => Self::Rejected(data.text()?),
            STATUS => {
                let mut drives = Vec::new();
                for _ in 0..data.u32()? {
                    let letter = char::from_u32(data.u32()?).ok_or_else(invalid)?;
                    let (state, reason) = (data.u8()?, data.text()?);
                    drives.push(DriveStatus {
                        letter,
                        state: match state {
                            0 => State::Reading,
                            1 => State::Ready,
                            _ => State::Failed(reason),
                        },
                        entries: data.u64()?,
                        index_bytes: data.u64()?,
                        read_ms: data.u64()?,
                    });
                }
                Self::Status(drives)
            }
            SEARCH => {
                let (more, reading) = (data.bool()?, data.bool()?);
                let mut hits = Vec::new();
                for _ in 0..data.u32()? {
                    let is_dir = data.bool()?;
                    let path = data.text()?;
                    let details = Details {
                        modified: data.u32()?,
                        size: data.u64()?,
                        hidden: data.bool()?,
                    };
                    hits.push(Hit {
                        path,
                        is_dir,
                        details,
                        folder_rights: 0,
                    });
                }
                Self::Hits(Hits {
                    hits,
                    more,
                    reading,
                })
            }
            SIZES => {
                let reading = data.bool()?;
                let mut folders = Vec::new();
                for _ in 0..data.u32()? {
                    folders.push((data.text()?, data.u64()?));
                }
                Self::Sizes(Sizes { folders, reading })
            }
            MAP => {
                let (reading, size) = (data.bool()?, data.u64()?);
                let mut items: Vec<MapItem> = Vec::new();
                for own in 0..data.u32()? {
                    let parent = Some(data.u32()?).filter(|&parent| parent != u32::MAX);
                    let is_folder = |parent: u32| parent < own && items[parent as usize].is_dir;
                    if !parent.is_none_or(is_folder) {
                        return Err(invalid());
                    }
                    items.push(MapItem {
                        parent,
                        is_dir: data.bool()?,
                        size: data.u64()?,
                        name: data.text()?,
                    });
                }
                Self::Map(Map {
                    size,
                    items,
                    reading,
                })
            }
            _ => return Err(invalid()),
        };
        data.end()?;
        Ok(answer)
    }
}

/// One write per message, so that small messages need one system call.
fn send(pipe: &mut impl Write, message: &[u8]) -> io::Result<()> {
    let mut out = Vec::with_capacity(4 + message.len());
    out.extend((message.len() as u32).to_le_bytes());
    out.extend(message);
    pipe.write_all(&out)
}

fn receive(pipe: &mut impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut length = [0; 4];
    pipe.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > limit {
        return Err(invalid());
    }
    let mut message = vec![0; length];
    pipe.read_exact(&mut message)?;
    Ok(message)
}

pub fn send_request(pipe: &mut impl Write, request: &Request) -> io::Result<()> {
    send(pipe, &request.encode())
}

pub fn receive_request(pipe: &mut impl Read) -> io::Result<Request> {
    Request::decode(&receive(pipe, MAX_REQUEST)?)
}

pub fn send_answer(pipe: &mut impl Write, answer: &Answer) -> io::Result<()> {
    send(pipe, &answer.encode())
}

pub fn receive_answer(pipe: &mut impl Read) -> io::Result<Answer> {
    Answer::decode(&receive(pipe, MAX_ANSWER)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requests() -> Vec<Request> {
        let query = "Übersicht in:\"C:\\x\"".to_owned();
        let folder = "C:\\Ä".to_owned();
        let search = Request::Search { query, limit: 200 };
        let map = Request::Map {
            folder: folder.clone(),
        };
        vec![Request::Status, search, Request::Sizes { folder }, map]
    }

    #[test]
    fn messages_survive_the_trip() {
        for request in requests() {
            let mut pipe = Vec::new();
            send_request(&mut pipe, &request).unwrap();
            assert_eq!(receive_request(&mut pipe.as_slice()).unwrap(), request);
        }
        let status = |state| DriveStatus {
            letter: 'C',
            state,
            entries: 7_000_000,
            index_bytes: 1 << 40,
            read_ms: 5000,
        };
        let hit = |path: &str, is_dir| Hit {
            path: path.into(),
            is_dir,
            details: Details {
                modified: 1_700_000_000,
                size: if is_dir { 0 } else { 5 << 32 },
                hidden: !is_dir,
            },
            folder_rights: 0,
        };
        let item = |parent, name: &str, is_dir| MapItem {
            parent,
            name: name.into(),
            is_dir,
            size: 5 << 32,
        };
        let answers = [
            Answer::Status(vec![
                status(State::Reading),
                status(State::Ready),
                status(State::Failed("no".into())),
            ]),
            Answer::Hits(Hits {
                hits: vec![hit("C:\\ä", true), hit("C:\\b.txt", false)],
                more: true,
                reading: false,
            }),
            Answer::Sizes(Sizes {
                folders: vec![("ä".into(), 5 << 32), ("b".into(), 0)],
                reading: true,
            }),
            Answer::Map(Map {
                size: 6 << 32,
                items: vec![item(None, "ä", true), item(Some(0), "b.txt", false)],
                reading: true,
            }),
            Answer::Rejected("bad".into()),
        ];
        for answer in answers {
            let mut pipe = Vec::new();
            send_answer(&mut pipe, &answer).unwrap();
            assert_eq!(receive_answer(&mut pipe.as_slice()).unwrap(), answer);
        }
    }

    #[test]
    fn items_must_lie_in_a_folder_before_them() {
        let read = |parent, is_dir| {
            let item = |parent, is_dir| MapItem {
                parent,
                name: "x".into(),
                is_dir,
                size: 1,
            };
            let map = Map {
                items: vec![item(None, is_dir), item(parent, false)],
                ..Default::default()
            };
            let mut pipe = Vec::new();
            send_answer(&mut pipe, &Answer::Map(map)).unwrap();
            receive_answer(&mut pipe.as_slice())
        };
        assert!(read(Some(0), true).is_ok());
        assert!(read(Some(0), false).is_err(), "in a file");
        assert!(read(Some(1), true).is_err(), "in itself");
        assert!(read(Some(7), true).is_err(), "nowhere");
    }

    #[test]
    fn broken_requests_are_refused_without_panic() {
        for request in requests() {
            let good = request.encode();
            for length in 0..good.len() {
                assert!(Request::decode(&good[..length]).is_err());
            }
            assert!(Request::decode(&[good.as_slice(), &[0]].concat()).is_err());
            // Any single changed byte may be refused or read as something else.
            for at in 0..good.len() {
                for value in 0..=255 {
                    let mut bad = good.clone();
                    bad[at] = value;
                    let _ = Request::decode(&bad);
                }
            }
        }
        // A length that is too large must not reserve memory.
        assert!(receive_request(&mut [0xFF; 8].as_slice()).is_err());
        let query = String::new();
        let limit = MAX_LIMIT + 1;
        assert!(Request::decode(&Request::Search { query, limit }.encode()).is_err());
    }
}
