//! What the tests of whole runs share.

use std::io::Read;
use std::thread::JoinHandle;

/// Far more than any recorded run writes.
pub const OUTPUT_LIMIT: u64 = 1 << 20;

/// Reads the output of a program in the background. The setup wizard asks
/// forever once its input has ended, so a mistake that leads there must not
/// fill the memory: reading stops at the limit, and then the program stops too.
pub fn read(pipe: impl Read + Send + 'static) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut output = Vec::new();
        pipe.take(OUTPUT_LIMIT).read_to_end(&mut output).unwrap();
        output
    })
}
