//! A file that remembers, from one run to the next, what had to be prepared: a list of records that only grows.
//!
//! It holds descriptions of work and never its results, so a damaged or old file can cost time but not correctness.

use anyhow::{Context, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const MAGIC: [u8; 4] = *b"MCHR";
const HEADER: usize = 8;
/// Far more than one game needs; a file never gets longer than this.
const MOST: u64 = 96 << 20;

pub struct Log {
    /// `None` if another process has the file, or writing failed.
    file: Option<File>,
    size: u64,
}

fn check(d: &[u8]) -> u32 {
    d.iter().fold(0x811c_9dc5, |h, b| (h ^ *b as u32).wrapping_mul(0x0100_0193))
}
fn word(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().unwrap()))
}

impl Log {
    /// Opens or creates the file and gives what it holds. `kind` names the layout of the records: a file of another
    /// kind starts over.
    pub fn open(path: &Path, kind: u32) -> Result<(Log, Vec<Vec<u8>>)> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).with_context(|| format!("creating {}", folder.display()))?;
        }
        let options = File::options().read(true).write(true).create(true).truncate(false).open(path);
        let mut file = options.with_context(|| format!("opening {}", path.display()))?;
        if file.try_lock().is_err() {
            return Ok((Log { file: None, size: 0 }, Vec::new()));
        }
        let mut d = Vec::new();
        (&mut file).take(MOST).read_to_end(&mut d).with_context(|| format!("reading {}", path.display()))?;
        let mut records = Vec::new();
        let mut at = HEADER;
        if d.get(..4) != Some(&MAGIC) || word(&d, 4) != Some(kind) {
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&[MAGIC, kind.to_le_bytes()].concat())?;
        } else {
            while let (Some(len), Some(sum)) = (word(&d, at), word(&d, at + 4)) {
                let Some(r) = d.get(at + 8..at + 8 + len as usize).filter(|r| check(r) == sum) else { break };
                records.push(r.to_vec());
                at += 8 + r.len();
            }
            // Behind a record that was cut off, nothing could be found again.
            file.set_len(at as u64)?;
            file.seek(SeekFrom::Start(at as u64))?;
        }
        Ok((Log { file: Some(file), size: at as u64 }, records))
    }

    /// Takes all records away.
    pub fn restart(&mut self) {
        let Some(file) = &mut self.file else { return };
        let done = file.set_len(HEADER as u64).and_then(|()| file.seek(SeekFrom::Start(HEADER as u64)));
        match done {
            Ok(at) => self.size = at,
            Err(e) => {
                eprintln!("note: nothing more is remembered for the next start: {e}");
                self.file = None;
            }
        }
    }

    pub fn add(&mut self, record: &[u8]) {
        let Some(file) = &mut self.file else { return };
        let size = self.size + 8 + record.len() as u64;
        if size > MOST {
            return;
        }
        // In one piece, so that the end of the process cuts at most the last record.
        let whole = [&(record.len() as u32).to_le_bytes()[..], &check(record).to_le_bytes(), record].concat();
        match file.write_all(&whole) {
            Ok(()) => self.size = size,
            Err(e) => {
                eprintln!("note: nothing more is remembered for the next start: {e}");
                self.file = None;
            }
        }
    }
}

/// Numbers one after the other, for building and reading records.
pub struct Words<'a>(&'a [u8]);
impl<'a> Words<'a> {
    pub fn new(d: &'a [u8]) -> Words<'a> {
        Words(d)
    }
    pub fn word(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }
    pub fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    /// All that has not been read yet.
    pub fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_come_back_and_damage_is_cut_off() {
        let path = std::env::temp_dir().join(format!("mech-cache-test-{}", std::process::id()));
        let open = |kind| Log::open(&path, kind).unwrap();
        let (mut l, r) = open(1);
        assert!(r.is_empty());
        l.add(b"one");
        l.add(b"");
        l.add(b"three");
        // Whoever comes second neither reads nor writes.
        assert!(open(1).1.is_empty());
        drop(l);
        let all = [b"one".to_vec(), Vec::new(), b"three".to_vec()];
        assert_eq!(open(1).1, all);
        let mut d = std::fs::read(&path).unwrap();
        *d.last_mut().unwrap() ^= 1;
        std::fs::write(&path, &d).unwrap();
        let (mut l, r) = open(1);
        assert_eq!(r, all[..2]);
        l.add(b"four");
        drop(l);
        let (mut l, _) = open(1);
        l.restart();
        l.add(b"one");
        l.add(b"");
        l.add(b"four");
        drop(l);
        assert_eq!(open(1).1, [b"one".to_vec(), Vec::new(), b"four".to_vec()]);
        assert!(open(2).1.is_empty());
        assert!(open(1).1.is_empty());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn words_end_where_the_record_ends() {
        let mut w = Words::new(&[1, 0, 0, 0, 7, 8]);
        assert_eq!((w.word(), w.word()), (Some(1), None));
        assert_eq!((w.bytes(2), w.is_empty()), (Some(&[7u8, 8][..]), true));
    }
}
