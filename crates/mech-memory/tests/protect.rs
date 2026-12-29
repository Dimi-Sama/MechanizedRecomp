//! Written pages by protection. Alone in its process, because only the first reservation of one can be watched so.
#![cfg(unix)]

use mech_memory::{FAULTS, GuestMemory, Watch, hold, trial};
use std::io::Read;
use std::sync::atomic::{AtomicU32, Ordering::*};

const AT: u32 = 0x10_0000;
const CHUNK: u32 = 0x1_0000;
const CHUNKS: u32 = 64;

#[test]
fn no_write_is_missed() {
    // SAFETY: no other thread runs yet that reads the environment.
    unsafe { std::env::set_var("MECH_PROTECT", "1") };
    let file = std::env::temp_dir().join(format!("mech-protect-{}", std::process::id()));
    println!("{:?} for a fault", trial(&file, "1").unwrap());
    assert!(!file.exists());
    std::fs::write(&file, "1").unwrap();
    assert!(trial(&file, "1").is_err());
    assert!(trial(&file, "2").is_ok());

    let mut m = GuestMemory::new().unwrap();
    m.commit(AT, CHUNK * CHUNKS).unwrap();
    // The last one is not whole: it cannot be watched, and what is behind it stays out of reach.
    m.commit(AT + CHUNK * CHUNKS, 0x1000).unwrap();
    let mut w = Watch::new(m.base());
    let base = m.base() as usize;
    let word = |at: u32| -> &'static AtomicU32 {
        // SAFETY: aligned, committed, and the memory lives until the end of the test.
        unsafe { AtomicU32::from_ptr((base + at as usize) as *mut u32) }
    };

    let first = w.version(AT, CHUNK).expect("the system allows it");
    assert_eq!(w.version(AT + 0x100, 0x10), Some(first));
    assert_eq!(w.version(AT + CHUNK * CHUNKS, 0x1000), None);
    let faults = FAULTS.load(SeqCst);
    word(AT + 0x8000).store(1, SeqCst);
    word(AT + 0x8004).store(1, SeqCst);
    assert_eq!(FAULTS.load(SeqCst), faults + 1);
    // Written soon after it was closed, so it is left open for a while.
    assert_eq!(w.version(AT, CHUNK), None);
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert!(w.version(AT, CHUNK).unwrap() > first);

    // The system writes: refused without `hold`, noticed with it.
    let mut zeros = std::fs::File::open("/dev/zero").unwrap();
    let there = AT + 2 * CHUNK;
    word(there).store(7, SeqCst);
    let before = w.version(there, 4).unwrap();
    // SAFETY: committed memory that only this thread uses now.
    let to = unsafe { std::slice::from_raw_parts_mut((base + there as usize) as *mut u8, 64) };
    assert!(zeros.read(to).is_err());
    let held = hold(to.as_ptr(), to.len());
    assert_eq!(w.version(there, 4), None);
    zeros.read_exact(to).unwrap();
    drop(held);
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert!(w.version(there, 4).unwrap() > before);
    assert_eq!(word(there).load(SeqCst), 0);
    // Committing again must not open it unnoticed.
    let before = w.version(there, 4).unwrap();
    m.commit(there, 0x1000).unwrap();
    word(there).store(9, SeqCst);
    assert_ne!(w.version(there, 4), Some(before));

    w.impatient();
    // Threads write everywhere while this one asks. What has the same number has to have the same content.
    let content = |n: u32| -> Vec<u32> {
        (0..CHUNK / 4).step_by(16).map(|k| word(AT + n * CHUNK + k * 4).load(Acquire)).collect()
    };
    let mut known: Vec<Option<(u32, Vec<u32>)>> = vec![None; CHUNKS as usize];
    let (mut same, mut asked) = (0, 0);
    for round in 0..1500u32 {
        std::thread::scope(|s| {
            for t in 0..4u32 {
                s.spawn(move || {
                    let mut r = (round * 4 + t + 1).wrapping_mul(0x9e37_79b9);
                    // Few writes in some rounds, so that chunks stay closed.
                    for _ in 0..if round % 2 == 0 { 4 } else { 400 } {
                        r ^= r << 13;
                        r ^= r >> 17;
                        r ^= r << 5;
                        let at = AT + (r >> 8) % CHUNKS * CHUNK + (r % (CHUNK / 64)) * 64;
                        word(at).fetch_add(1, AcqRel);
                    }
                });
            }
            for n in (0..CHUNKS).cycle().take(CHUNKS as usize * 4) {
                known[n as usize] = w.version(AT + n * CHUNK, CHUNK).map(|v| (v, content(n)));
            }
        });
        for n in 0..CHUNKS {
            asked += 1;
            if let (Some((v, c)), now) = (&known[n as usize], w.version(AT + n * CHUNK, CHUNK))
                && now == Some(*v)
            {
                same += 1;
                assert!(*c == content(n), "a write to chunk {n} was missed in round {round}");
            }
        }
    }
    println!("{same} of {asked} unchanged, {} faults", FAULTS.load(SeqCst));
    assert!(same > 10_000, "only {same} of {asked} could be compared");
    assert!(FAULTS.load(SeqCst) > faults + 10_000);
}
